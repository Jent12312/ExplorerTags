use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use minhook::MinHook;
use windows::core::{w, HRESULT, PCSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, S_OK};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, RedrawWindow, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, RDW_ALLCHILDREN,
    RDW_INVALIDATE,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
};
use windows::Win32::UI::Controls::{DTBGOPTS, HTHEME};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetDesktopWindow, GetWindowThreadProcessId,
    IsWindow, GA_PARENT,
};

use crate::explorer_hooks::live_fx_snapshot;

const ROLE_SYSTEM_LISTITEM: i32 = 34;
const ROLE_SYSTEM_OUTLINEITEM: i32 = 35;

#[repr(C)]
#[derive(Clone, Copy)]
struct BlendFunction {
    blend_op: u8,
    blend_flags: u8,
    source_constant_alpha: u8,
    alpha_format: u8,
}

type GetThemeClassFn = unsafe extern "system" fn(HTHEME, *mut u16, i32) -> HRESULT;
type AlphaBlendFn = unsafe extern "system" fn(
    HDC,
    i32,
    i32,
    i32,
    i32,
    HDC,
    i32,
    i32,
    i32,
    i32,
    BlendFunction,
) -> BOOL;

type DrawThemeBgFn =
    unsafe extern "system" fn(HTHEME, HDC, i32, i32, *const RECT, *const RECT) -> HRESULT;
type DrawThemeBgExFn =
    unsafe extern "system" fn(HTHEME, HDC, i32, i32, *const RECT, *const DTBGOPTS) -> HRESULT;

type DuiPaintBgFn = unsafe extern "C" fn(
    *mut c_void,
    HDC,
    *mut c_void,
    *const RECT,
    *const RECT,
    *const RECT,
    *const RECT,
);
type DuiIntFn = unsafe extern "C" fn(*mut c_void) -> i32;
type DuiParentFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;

static ORIG_DRAW_THEME_BG: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAW_THEME_BG_EX: AtomicUsize = AtomicUsize::new(0);
static ORIG_DUI_PAINT_BG: AtomicUsize = AtomicUsize::new(0);

static FN_GET_THEME_CLASS: AtomicUsize = AtomicUsize::new(0);
static FN_ALPHA_BLEND: AtomicUsize = AtomicUsize::new(0);
static FN_DUI_ROLE: AtomicUsize = AtomicUsize::new(0);
static FN_DUI_INDEX: AtomicUsize = AtomicUsize::new(0);
static FN_DUI_DPI: AtomicUsize = AtomicUsize::new(0);
static FN_DUI_PARENT: AtomicUsize = AtomicUsize::new(0);

static DARK_CACHE_TS_MS: AtomicU64 = AtomicU64::new(0);
static DARK_CACHE_VAL: AtomicUsize = AtomicUsize::new(1);

struct ZebraBrushSurface {
    mem_dc: HDC,
    bmp: HBITMAP,
    pixel_ptr: *mut u32,
    last_premul_argb: u32,
}

impl ZebraBrushSurface {
    unsafe fn ensure(&mut self, premul_bgra: u32) -> Option<HDC> {
        if self.mem_dc.0.is_null() {
            let dc = CreateCompatibleDC(HDC::default());
            if dc.0.is_null() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 1,
                    biHeight: -1,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            if bmp.0.is_null() || bits.is_null() {
                return None;
            }
            let _ = SelectObject(dc, HGDIOBJ(bmp.0));
            self.mem_dc = dc;
            self.bmp = bmp;
            self.pixel_ptr = bits as *mut u32;
        }
        if self.last_premul_argb != premul_bgra && !self.pixel_ptr.is_null() {
            *self.pixel_ptr = premul_bgra;
            self.last_premul_argb = premul_bgra;
        }
        Some(self.mem_dc)
    }
}

thread_local! {
    static ZEBRA_SURFACE: RefCell<ZebraBrushSurface> = RefCell::new(ZebraBrushSurface {
        mem_dc: HDC::default(),
        bmp: HBITMAP::default(),
        pixel_ptr: std::ptr::null_mut(),
        last_premul_argb: 0,
    });
}

pub unsafe fn install_visual_hooks() {
    if let Ok(h_ux) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
        if let Some(p) = GetProcAddress(h_ux, PCSTR(74usize as *const u8)) {
            FN_GET_THEME_CLASS.store(p as usize, Ordering::SeqCst);
        }
    }
    if let Ok(h_msimg) = LoadLibraryExW(w!("msimg32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
        if let Some(p) = GetProcAddress(h_msimg, PCSTR(c"AlphaBlend".as_ptr() as _)) {
            FN_ALPHA_BLEND.store(p as usize, Ordering::SeqCst);
        }
    }

    if let Ok(orig) = MinHook::create_hook_api(
        "uxtheme.dll",
        "DrawThemeBackground",
        draw_theme_bg_hook as _,
    ) {
        ORIG_DRAW_THEME_BG.store(orig as usize, Ordering::SeqCst);
    }
    if let Ok(orig) = MinHook::create_hook_api(
        "uxtheme.dll",
        "DrawThemeBackgroundEx",
        draw_theme_bg_ex_hook as _,
    ) {
        ORIG_DRAW_THEME_BG_EX.store(orig as usize, Ordering::SeqCst);
    }

    install_zebra_hooks();
}

unsafe fn install_zebra_hooks() {
    let Ok(h_dui) = LoadLibraryExW(w!("dui70.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
        return;
    };
    let Some(paint_bg) = GetProcAddress(
        h_dui,
        PCSTR(
            c"?PaintBackground@Element@DirectUI@@QEAAXPEAUHDC__@@PEAVValue@2@AEBUtagRECT@@222@Z"
                .as_ptr() as _,
        ),
    ) else {
        return;
    };
    let Some(role_fn) = GetProcAddress(h_dui, PCSTR(c"?GetAccRole@Element@DirectUI@@QEAAHXZ".as_ptr() as _)) else {
        return;
    };
    let Some(idx_fn) = GetProcAddress(h_dui, PCSTR(c"?GetIndex@Element@DirectUI@@QEAAHXZ".as_ptr() as _)) else {
        return;
    };
    let Some(dpi_fn) = GetProcAddress(h_dui, PCSTR(c"?GetDPI@Element@DirectUI@@QEAAHXZ".as_ptr() as _)) else {
        return;
    };
    let Some(parent_fn) = GetProcAddress(
        h_dui,
        PCSTR(c"?GetParent@Element@DirectUI@@QEAAPEAV12@XZ".as_ptr() as _),
    ) else {
        return;
    };

    FN_DUI_ROLE.store(role_fn as usize, Ordering::SeqCst);
    FN_DUI_INDEX.store(idx_fn as usize, Ordering::SeqCst);
    FN_DUI_DPI.store(dpi_fn as usize, Ordering::SeqCst);
    FN_DUI_PARENT.store(parent_fn as usize, Ordering::SeqCst);

    if let Ok(orig) = MinHook::create_hook(paint_bg as _, dui_paint_background_hook as _) {
        ORIG_DUI_PAINT_BG.store(orig as usize, Ordering::SeqCst);
    }
}

fn is_windows_apps_dark() -> bool {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let prev = DARK_CACHE_TS_MS.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < 2000 {
        return DARK_CACHE_VAL.load(Ordering::Relaxed) != 0;
    }

    let mut is_dark = true;
    unsafe {
        let mut hkey = HKEY::default();
        let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, 0, KEY_READ, &mut hkey).is_ok() {
            let mut val = 0u32;
            let mut size = std::mem::size_of::<u32>() as u32;
            if RegQueryValueExW(
                hkey,
                w!("AppsUseLightTheme"),
                None,
                None,
                Some(&mut val as *mut u32 as *mut u8),
                Some(&mut size),
            )
            .is_ok()
            {
                is_dark = val == 0;
            }
            let _ = RegCloseKey(hkey);
        }
    }

    DARK_CACHE_VAL.store(if is_dark { 1 } else { 0 }, Ordering::Relaxed);
    DARK_CACHE_TS_MS.store(now_ms, Ordering::Relaxed);
    is_dark
}

unsafe fn is_explorer_top_frame(hwnd: HWND) -> bool {
    if hwnd.0.is_null() || !IsWindow(hwnd).as_bool() {
        return false;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != std::process::id() {
        return false;
    }
    let parent = GetAncestor(hwnd, GA_PARENT);
    let desktop = GetDesktopWindow();
    if !parent.0.is_null() && parent != desktop {
        return false;
    }
    let mut cls = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut cls);
    if len <= 0 {
        return false;
    }
    let name = String::from_utf16_lossy(&cls[..len as usize]);
    name == "CabinetWClass" || name == "ExploreWClass"
}

unsafe extern "system" fn enum_refresh_explorer_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    if is_explorer_top_frame(hwnd) {
        let _ = RedrawWindow(hwnd, None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
    }
    BOOL(1)
}

pub fn refresh_all_explorer_windows() {
    unsafe {
        let _ = EnumWindows(Some(enum_refresh_explorer_proc), LPARAM(0));
    }
}

unsafe fn should_suppress_focus_border(h_theme: HTHEME, i_part_id: i32, i_state_id: i32) -> bool {
    if i_part_id != 3 || i_state_id != 1 || !live_fx_snapshot().hide_focus_rect {
        return false;
    }
    let get_cls_addr = FN_GET_THEME_CLASS.load(Ordering::Relaxed);
    if get_cls_addr == 0 {
        return false;
    }
    let get_cls: GetThemeClassFn = std::mem::transmute(get_cls_addr);
    let mut buf = [0u16; 128];
    if get_cls(h_theme, buf.as_mut_ptr(), buf.len() as i32).is_err() {
        return false;
    }
    let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..nul]).eq_ignore_ascii_case("ItemsView")
}

unsafe extern "system" fn draw_theme_bg_hook(
    h_theme: HTHEME,
    hdc: HDC,
    i_part_id: i32,
    i_state_id: i32,
    p_rect: *const RECT,
    p_clip: *const RECT,
) -> HRESULT {
    if should_suppress_focus_border(h_theme, i_part_id, i_state_id) {
        return S_OK;
    }
    let orig: DrawThemeBgFn = std::mem::transmute(ORIG_DRAW_THEME_BG.load(Ordering::Relaxed));
    orig(h_theme, hdc, i_part_id, i_state_id, p_rect, p_clip)
}

unsafe extern "system" fn draw_theme_bg_ex_hook(
    h_theme: HTHEME,
    hdc: HDC,
    i_part_id: i32,
    i_state_id: i32,
    p_rect: *const RECT,
    p_opts: *const DTBGOPTS,
) -> HRESULT {
    if should_suppress_focus_border(h_theme, i_part_id, i_state_id) {
        return S_OK;
    }
    let orig: DrawThemeBgExFn = std::mem::transmute(ORIG_DRAW_THEME_BG_EX.load(Ordering::Relaxed));
    orig(h_theme, hdc, i_part_id, i_state_id, p_rect, p_opts)
}

unsafe extern "C" fn dui_paint_background_hook(
    element: *mut c_void,
    dc: HDC,
    value: *mut c_void,
    rc: *const RECT,
    b: *const RECT,
    c: *const RECT,
    d: *const RECT,
) {
    let orig_addr = ORIG_DUI_PAINT_BG.load(Ordering::Relaxed);
    if orig_addr != 0 {
        let orig: DuiPaintBgFn = std::mem::transmute(orig_addr);
        orig(element, dc, value, rc, b, c, d);
    }

    let snap = live_fx_snapshot();
    if !snap.zebra_stripes || element.is_null() || dc.0.is_null() || rc.is_null() {
        return;
    }

    let role_addr = FN_DUI_ROLE.load(Ordering::Relaxed);
    let idx_addr = FN_DUI_INDEX.load(Ordering::Relaxed);
    let dpi_addr = FN_DUI_DPI.load(Ordering::Relaxed);
    let parent_addr = FN_DUI_PARENT.load(Ordering::Relaxed);
    let ab_addr = FN_ALPHA_BLEND.load(Ordering::Relaxed);
    if role_addr == 0 || idx_addr == 0 || dpi_addr == 0 || parent_addr == 0 || ab_addr == 0 {
        return;
    }

    let role_fn: DuiIntFn = std::mem::transmute(role_addr);
    let idx_fn: DuiIntFn = std::mem::transmute(idx_addr);
    let dpi_fn: DuiIntFn = std::mem::transmute(dpi_addr);
    let parent_fn: DuiParentFn = std::mem::transmute(parent_addr);
    let alpha_blend: AlphaBlendFn = std::mem::transmute(ab_addr);

    if role_fn(element) != ROLE_SYSTEM_LISTITEM {
        return;
    }

    let rect = *rc;
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    let dpi = dpi_fn(element).max(96);
    let max_compact_h = (56 * dpi + 95) / 96;
    if w <= 0 || h <= 10 || h > max_compact_h {
        return;
    }

    let mut cur = parent_fn(element);
    for _ in 0..3 {
        if cur.is_null() {
            break;
        }
        if role_fn(cur) == ROLE_SYSTEM_OUTLINEITEM {
            return;
        }
        cur = parent_fn(cur);
    }

    let index = idx_fn(element);
    if index < 0 || (index & 1) == 0 {
        return;
    }

    let alpha_pct = snap.zebra_opacity.clamp(2, 40) as u32;
    let alpha = ((alpha_pct * 255) / 100).clamp(4, 110);
    let channel = if is_windows_apps_dark() { alpha } else { 0u32 };
    let premul_bgra = (alpha << 24) | (channel << 16) | (channel << 8) | channel;

    let blend_w = w.min(16384);
    ZEBRA_SURFACE.with(|cell| {
        if let Some(src_dc) = cell.borrow_mut().ensure(premul_bgra) {
            let bf = BlendFunction {
                blend_op: 0,
                blend_flags: 0,
                source_constant_alpha: 255,
                alpha_format: 1,
            };
            let _ = alpha_blend(
                dc,
                rect.left,
                rect.top,
                blend_w,
                h,
                src_dc,
                0,
                0,
                1,
                1,
                bf,
            );
        }
    });
}
