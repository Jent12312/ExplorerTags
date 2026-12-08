use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Shell::{
    AssocQueryStringW, IShellItemImageFactory, SHCreateItemFromParsingName, SHGetFileInfoW,
    ASSOCF_NONE, ASSOCSTR_EXECUTABLE, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

use super::RawImageData;

const MAX_ICON_CACHE_ENTRIES: usize = 128;

#[derive(Clone, Debug)]
pub struct ResolvedIcons {
    pub file_icon: Option<RawImageData>,
    pub open_app_icon: Option<RawImageData>,
}

struct IconCache {
    file_icons: HashMap<String, Option<RawImageData>>,
    app_icons: HashMap<String, Option<RawImageData>>,
    order: Vec<String>,
}

impl IconCache {
    fn new() -> Self {
        Self {
            file_icons: HashMap::new(),
            app_icons: HashMap::new(),
            order: Vec::new(),
        }
    }

    fn insert_file(&mut self, key: String, val: Option<RawImageData>) {
        if !self.file_icons.contains_key(&key) {
            if self.order.len() >= MAX_ICON_CACHE_ENTRIES {
                if let Some(oldest) = self.order.first().cloned() {
                    self.order.remove(0);
                    self.file_icons.remove(&oldest);
                }
            }
            self.order.push(key.clone());
        }
        self.file_icons.insert(key, val);
    }
}

static ICON_CACHE: OnceLock<Mutex<IconCache>> = OnceLock::new();

fn cache() -> &'static Mutex<IconCache> {
    ICON_CACHE.get_or_init(|| Mutex::new(IconCache::new()))
}

pub fn resolve_icons_for_path(path: &Path) -> ResolvedIcons {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let is_dir = path.is_dir();
    let per_path = is_dir
        || matches!(
            ext.as_str(),
            "exe" | "lnk" | "ico" | "msi" | "cur" | "scr" | "cpl"
        );

    let file_key = if per_path {
        format!("p:{}", path.to_string_lossy().to_lowercase())
    } else if ext.is_empty() {
        "e:<none>".to_string()
    } else {
        format!("e:{ext}")
    };

    let cached_file = cache()
        .lock()
        .ok()
        .and_then(|c| c.file_icons.get(&file_key).cloned());

    let file_icon = match cached_file {
        Some(v) => v,
        None => {
            let extracted = extract_shell_icon(path, 128);
            if let Ok(mut c) = cache().lock() {
                c.insert_file(file_key, extracted.clone());
            }
            extracted
        }
    };

    let open_app_icon = if is_dir {
        file_icon.clone()
    } else if matches!(ext.as_str(), "exe" | "lnk" | "msi") {
        file_icon.clone()
    } else if ext.is_empty() {
        None
    } else {
        let app_key = format!("app:{ext}");
        let cached_app = cache()
            .lock()
            .ok()
            .and_then(|c| c.app_icons.get(&app_key).cloned());
        match cached_app {
            Some(v) => v,
            None => {
                let extracted = resolve_associated_exe(&format!(".{ext}"))
                    .and_then(|exe_path| extract_shell_icon(&exe_path, 32));
                if let Ok(mut c) = cache().lock() {
                    if c.app_icons.len() >= MAX_ICON_CACHE_ENTRIES {
                        c.app_icons.clear();
                    }
                    c.app_icons.insert(app_key, extracted.clone());
                }
                extracted
            }
        }
    };

    ResolvedIcons {
        file_icon,
        open_app_icon,
    }
}

pub fn extract_shell_icon(path: &Path, dim: i32) -> Option<RawImageData> {
    if let Some(img) = extract_via_image_factory(path, dim) {
        return Some(img);
    }
    extract_via_shgetfileinfo(path, dim <= 24)
}

fn extract_via_image_factory(path: &Path, dim: i32) -> Option<RawImageData> {
    let path_str = path.to_str()?;
    let clean = path_str.strip_prefix(r"\\?\").unwrap_or(path_str);
    let path_hstring = HSTRING::from(clean);

    // SAFETY: COM-вызов IShellItemImageFactory с валидной строкой пути; полученный HBITMAP
    // немедленно копируется в буфер и освобождается через DeleteObject.
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&path_hstring, None).ok()?;
        let size = SIZE { cx: dim, cy: dim };
        let hbitmap = factory
            .GetImage(size, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)
            .ok()?;
        if hbitmap.0.is_null() {
            return None;
        }
        let res = hbitmap_to_raw_image(hbitmap);
        let _ = DeleteObject(hbitmap);
        res
    }
}

fn extract_via_shgetfileinfo(path: &Path, small: bool) -> Option<RawImageData> {
    let path_str = path.to_str()?;
    let clean = path_str.strip_prefix(r"\\?\").unwrap_or(path_str);
    let wide: Vec<u16> = clean.encode_utf16().chain(std::iter::once(0)).collect();

    let flags = SHGFI_ICON | if small { SHGFI_SMALLICON } else { SHGFI_LARGEICON };
    let mut sfi = SHFILEINFOW::default();

    // SAFETY: `wide` — NUL-терминированная UTF-16 строка; полученный HICON освобождается
    // через `DestroyIcon` после извлечения пикселей.
    unsafe {
        let ok = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        );
        if ok == 0 || sfi.hIcon.0.is_null() {
            return None;
        }
        let img = hicon_to_raw_image(sfi.hIcon);
        let _ = DestroyIcon(sfi.hIcon);
        img
    }
}

fn resolve_associated_exe(ext_with_dot: &str) -> Option<PathBuf> {
    let assoc_w: Vec<u16> = ext_with_dot
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let verb_w: Vec<u16> = "open\0".encode_utf16().collect();
    let mut buf = vec![0u16; 520];
    let mut len = buf.len() as u32;

    // SAFETY: `assoc_w` и `verb_w` — валидные NUL-терминированные UTF-16 строки; `buf` вмещает `len` символов.
    let hr = unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_EXECUTABLE,
            PCWSTR(assoc_w.as_ptr()),
            PCWSTR(verb_w.as_ptr()),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    if hr.is_err() || len == 0 {
        return None;
    }
    let actual_len = (len as usize).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..actual_len]);
    let trimmed = s.trim_end_matches('\0').trim();
    if trimmed.is_empty() {
        return None;
    }
    let pb = PathBuf::from(trimmed);
    if pb.exists() {
        Some(pb)
    } else {
        None
    }
}

/// Конвертирует `HBITMAP` в `RawImageData` (RGBA).
pub fn hbitmap_to_raw_image(hbitmap: HBITMAP) -> Option<RawImageData> {
    // SAFETY: Вызов GDI API для валидного `HBITMAP`; DC создаётся и удаляется в той же функции.
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(
            hbitmap,
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        ) == 0
        {
            return None;
        }

        let width = bm.bmWidth.abs() as u32;
        let height = bm.bmHeight.abs() as u32;
        if width == 0 || height == 0 {
            return None;
        }

        let hdc = CreateCompatibleDC(None);
        if hdc.0.is_null() {
            return None;
        }

        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut rgba = vec![0u8; (width * height * 4) as usize];
        let lines_read = GetDIBits(
            hdc,
            hbitmap,
            0,
            height,
            Some(rgba.as_mut_ptr() as *mut _),
            &mut bi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(hdc);

        if lines_read == 0 {
            return None;
        }

        for chunk in rgba.chunks_exact_mut(4) {
            chunk.swap(0, 2);
        }

        Some(RawImageData {
            rgba,
            width,
            height,
            premultiplied: false,
        })
    }
}

unsafe fn hicon_to_raw_image(hicon: HICON) -> Option<RawImageData> {
    let mut icon_info = ICONINFO::default();
    if GetIconInfo(hicon, &mut icon_info).is_err() {
        return None;
    }

    let color_bmp = icon_info.hbmColor;
    let mask_bmp = icon_info.hbmMask;

    let result = if !color_bmp.0.is_null() {
        let mut raw = hbitmap_to_raw_image(color_bmp);
        if let Some(ref mut img) = raw {
            let all_alpha_zero = img.rgba.chunks_exact(4).all(|px| px[3] == 0);
            if all_alpha_zero && !mask_bmp.0.is_null() {
                if let Some(mask_img) = hbitmap_to_raw_image(mask_bmp) {
                    if mask_img.rgba.len() >= img.rgba.len() {
                        for (px, mpx) in img
                            .rgba
                            .chunks_exact_mut(4)
                            .zip(mask_img.rgba.chunks_exact(4))
                        {
                            px[3] = if mpx[0] > 128 { 0 } else { 255 };
                        }
                    }
                } else {
                    for px in img.rgba.chunks_exact_mut(4) {
                        px[3] = 255;
                    }
                }
            }
        }
        raw
    } else if !mask_bmp.0.is_null() {
        hbitmap_to_raw_image(mask_bmp)
    } else {
        None
    };

    if !color_bmp.0.is_null() {
        let _ = DeleteObject(color_bmp);
    }
    if !mask_bmp.0.is_null() {
        let _ = DeleteObject(mask_bmp);
    }

    result
}
