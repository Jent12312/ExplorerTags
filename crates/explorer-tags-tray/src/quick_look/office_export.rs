use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{BSTR, GUID, HSTRING, PCWSTR, VARIANT};
use windows::Win32::System::Com::{
    CLSIDFromProgID, CoCreateInstance, CoInitializeEx, CoUninitialize, IDispatch,
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, DISPATCH_METHOD, DISPATCH_PROPERTYGET,
    DISPATCH_PROPERTYPUT, DISPPARAMS, EXCEPINFO,
};
use windows::Win32::System::Ole::DISPID_PROPERTYPUT;
use windows::Win32::System::Variant::VariantClear;

const MAX_CACHE_BYTES: u64 = 150 * 1024 * 1024;
const MAX_CACHE_AGE_SECS: u64 = 7 * 24 * 3600;
const COM_EXPORT_TIMEOUT_MS: u64 = 12_000;

pub fn cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    let dir = PathBuf::from(base).join("ExplorerTags").join("PreviewCache");
    let _ = std::fs::create_dir_all(&dir);
    Some(dir)
}

pub fn compute_file_cache_hash(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let size = meta.len();
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let norm = path.to_string_lossy().to_lowercase();
    let clean = norm.strip_prefix(r"\\?\").unwrap_or(&norm);

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in clean.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    for b in size.to_le_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    for b in mtime_secs.to_le_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    Some(format!("{hash:016x}_{size}_{mtime_secs}"))
}

/// Проверяет наличие NTFS-потока `:Zone.Identifier` (Mark of the Web).
/// Если он есть, копирует файл в чистый локальный кэш без изменения оригинала.
pub fn prepare_clean_preview_path(path: &Path) -> PathBuf {
    let clean_str = path.to_string_lossy();
    let clean = clean_str.strip_prefix(r"\\?\").unwrap_or(&clean_str);
    let ads_path = format!("{clean}:Zone.Identifier");
    if std::fs::metadata(&ads_path).is_err() {
        return path.to_path_buf();
    }

    let Some(dir) = cache_dir() else {
        return path.to_path_buf();
    };
    let Some(key) = compute_file_cache_hash(path) else {
        return path.to_path_buf();
    };
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin")
        .to_lowercase();
    let cached = dir.join(format!("clean_{key}.{ext}"));
    if cached.is_file() {
        return cached;
    }

    let tmp = dir.join(format!("clean_{key}.{ext}.tmp"));
    if std::fs::copy(path, &tmp).is_ok() {
        let _ = std::fs::rename(&tmp, &cached);
        if cached.is_file() {
            return cached;
        }
    }
    let _ = std::fs::remove_file(&tmp);
    path.to_path_buf()
}

pub fn prune_preview_cache_async() {
    std::thread::Builder::new()
        .name("ExplorerTags-CachePrune".to_string())
        .spawn(|| {
            let Some(dir) = cache_dir() else {
                return;
            };
            prune_cache_dir(&dir, MAX_CACHE_BYTES, MAX_CACHE_AGE_SECS);
        })
        .ok();
}

pub fn prune_cache_dir(dir: &Path, max_bytes: u64, max_age_secs: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut kept: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let age = now
            .duration_since(modified)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        if age > max_age_secs {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let len = meta.len();
        total_bytes = total_bytes.saturating_add(len);
        kept.push((path, len, modified));
    }

    if total_bytes > max_bytes {
        kept.sort_by_key(|(_, _, modified)| *modified);
        for (path, len, _) in kept {
            if total_bytes <= max_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total_bytes = total_bytes.saturating_sub(len);
            }
        }
    }
}

/// Экспортирует `.ppt`/`.pptx` или `.doc`/`.docx` в кэшированный PDF через установленный MS Office COM.
pub fn export_office_to_cached_pdf(path: &Path, ext: &str) -> Option<PathBuf> {
    if !matches!(ext, "ppt" | "pptx" | "doc" | "docx" | "rtf") {
        return None;
    }
    let dir = cache_dir()?;
    let key = compute_file_cache_hash(path)?;
    let final_pdf = dir.join(format!("pdf_{key}.pdf"));
    if let Ok(meta) = std::fs::metadata(&final_pdf) {
        if meta.len() > 100 {
            return Some(final_pdf);
        }
    }

    let clean_input = prepare_clean_preview_path(path);
    let tmp_pdf = dir.join(format!("pdf_{key}.tmp.pdf"));
    let _ = std::fs::remove_file(&tmp_pdf);

    let ext_owned = ext.to_string();
    let tmp_clone = tmp_pdf.clone();
    let (tx, rx) = mpsc::channel::<bool>();

    std::thread::Builder::new()
        .name("ExplorerTags-OfficeExport".to_string())
        .spawn(move || {
            // SAFETY: Dedicated STA thread for late-bound Office COM export.
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let ok = match ext_owned.as_str() {
                "ppt" | "pptx" => export_ppt_via_com(&clean_input, &tmp_clone),
                "doc" | "docx" | "rtf" => export_word_via_com(&clean_input, &tmp_clone),
                _ => false,
            };
            // SAFETY: Paired with `CoInitializeEx` on this thread.
            unsafe {
                CoUninitialize();
            }
            let _ = tx.send(ok);
        })
        .ok()?;

    let ok = rx
        .recv_timeout(Duration::from_millis(COM_EXPORT_TIMEOUT_MS))
        .unwrap_or(false);
    if ok {
        if let Ok(meta) = std::fs::metadata(&tmp_pdf) {
            if meta.len() > 100 {
                let _ = std::fs::rename(&tmp_pdf, &final_pdf);
                if final_pdf.is_file() {
                    return Some(final_pdf);
                }
            }
        }
    }
    let _ = std::fs::remove_file(&tmp_pdf);
    None
}

unsafe fn create_dispatch_by_progid(prog_id: &str) -> Option<IDispatch> {
    let h = HSTRING::from(prog_id);
    let clsid: GUID = CLSIDFromProgID(&h).ok()?;
    CoCreateInstance(&clsid, None, CLSCTX_LOCAL_SERVER).ok()
}

unsafe fn get_dispid(disp: &IDispatch, name: &str) -> Option<i32> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let ptr = PCWSTR(wide.as_ptr());
    let mut dispid = 0i32;
    let hr = disp.GetIDsOfNames(&GUID::zeroed(), &ptr, 1, 0x0409, &mut dispid);
    if hr.is_ok() {
        Some(dispid)
    } else {
        None
    }
}

unsafe fn invoke_dispatch(
    disp: &IDispatch,
    name: &str,
    flags: windows::Win32::System::Com::DISPATCH_FLAGS,
    args_in_order: Vec<VARIANT>,
) -> Option<VARIANT> {
    let dispid = get_dispid(disp, name)?;
    // IDispatch expects rgvarg in reverse order.
    let mut rev_args: Vec<VARIANT> = args_in_order.into_iter().rev().collect();
    let mut named_put = [DISPID_PROPERTYPUT];
    let mut params = DISPPARAMS {
        rgvarg: if rev_args.is_empty() {
            std::ptr::null_mut()
        } else {
            rev_args.as_mut_ptr()
        },
        cArgs: rev_args.len() as u32,
        rgdispidNamedArgs: if flags == DISPATCH_PROPERTYPUT {
            named_put.as_mut_ptr()
        } else {
            std::ptr::null_mut()
        },
        cNamedArgs: if flags == DISPATCH_PROPERTYPUT { 1 } else { 0 },
    };

    let mut result = VARIANT::default();
    let mut excep = EXCEPINFO::default();
    let mut arg_err = 0u32;
    let ok = disp
        .Invoke(
            dispid,
            &GUID::zeroed(),
            0x0409,
            flags,
            &mut params,
            Some(&mut result),
            Some(&mut excep),
            Some(&mut arg_err),
        )
        .is_ok();
    for mut v in rev_args {
        let _ = VariantClear(&mut v);
    }
    if ok {
        Some(result)
    } else {
        let _ = VariantClear(&mut result);
        None
    }
}

fn variant_bstr(s: &Path) -> VARIANT {
    let raw = s.to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    VARIANT::from(BSTR::from(clean))
}

fn variant_to_dispatch(v: &VARIANT) -> Option<IDispatch> {
    IDispatch::try_from(v).ok()
}

fn variant_to_i32(v: &VARIANT) -> Option<i32> {
    i32::try_from(v).ok()
}

fn export_ppt_via_com(input: &Path, out_pdf: &Path) -> bool {
    // SAFETY: Late-bound COM automation of PowerPoint on STA thread.
    unsafe {
        let Some(app) = create_dispatch_by_progid("PowerPoint.Application") else {
            return false;
        };
        // DisplayAlerts = 1 (ppAlertsNone)
        let _ = invoke_dispatch(
            &app,
            "DisplayAlerts",
            DISPATCH_PROPERTYPUT,
            vec![VARIANT::from(1i32)],
        );

        let Some(mut pres_var) =
            invoke_dispatch(&app, "Presentations", DISPATCH_PROPERTYGET, Vec::new())
        else {
            return false;
        };
        let Some(presentations) = variant_to_dispatch(&pres_var) else {
            let _ = VariantClear(&mut pres_var);
            return false;
        };

        let existing_count = invoke_dispatch(&presentations, "Count", DISPATCH_PROPERTYGET, Vec::new())
            .and_then(|mut v| {
                let c = variant_to_i32(&v);
                let _ = VariantClear(&mut v);
                c
            })
            .unwrap_or(0);

        // Open(FileName, ReadOnly=-1, Untitled=0, WithWindow=0)
        let Some(mut doc_var) = invoke_dispatch(
            &presentations,
            "Open",
            DISPATCH_METHOD,
            vec![
                variant_bstr(input),
                VARIANT::from(-1i32),
                VARIANT::from(0i32),
                VARIANT::from(0i32),
            ],
        ) else {
            let _ = VariantClear(&mut pres_var);
            return false;
        };
        let Some(pres) = variant_to_dispatch(&doc_var) else {
            let _ = VariantClear(&mut doc_var);
            let _ = VariantClear(&mut pres_var);
            return false;
        };

        // ExportAsFixedFormat(Path, FixedFormatType=2 (ppFixedFormatTypePDF))
        let exported = invoke_dispatch(
            &pres,
            "ExportAsFixedFormat",
            DISPATCH_METHOD,
            vec![variant_bstr(out_pdf), VARIANT::from(2i32)],
        )
        .is_some();

        let _ = invoke_dispatch(&pres, "Close", DISPATCH_METHOD, Vec::new());
        drop(pres);
        let _ = VariantClear(&mut doc_var);

        if existing_count == 0 {
            let _ = invoke_dispatch(&app, "Quit", DISPATCH_METHOD, Vec::new());
        }
        drop(presentations);
        let _ = VariantClear(&mut pres_var);
        exported
    }
}

fn export_word_via_com(input: &Path, out_pdf: &Path) -> bool {
    // SAFETY: Late-bound COM automation of Word on STA thread.
    unsafe {
        let Some(app) = create_dispatch_by_progid("Word.Application") else {
            return false;
        };
        let _ = invoke_dispatch(&app, "Visible", DISPATCH_PROPERTYPUT, vec![VARIANT::from(false)]);
        let _ = invoke_dispatch(
            &app,
            "DisplayAlerts",
            DISPATCH_PROPERTYPUT,
            vec![VARIANT::from(0i32)],
        );

        let Some(mut docs_var) =
            invoke_dispatch(&app, "Documents", DISPATCH_PROPERTYGET, Vec::new())
        else {
            let _ = invoke_dispatch(&app, "Quit", DISPATCH_METHOD, vec![VARIANT::from(0i32)]);
            return false;
        };
        let Some(docs) = variant_to_dispatch(&docs_var) else {
            let _ = VariantClear(&mut docs_var);
            let _ = invoke_dispatch(&app, "Quit", DISPATCH_METHOD, vec![VARIANT::from(0i32)]);
            return false;
        };

        // Open(FileName, ConfirmConversions=false, ReadOnly=true)
        let Some(mut doc_var) = invoke_dispatch(
            &docs,
            "Open",
            DISPATCH_METHOD,
            vec![
                variant_bstr(input),
                VARIANT::from(false),
                VARIANT::from(true),
            ],
        ) else {
            let _ = VariantClear(&mut docs_var);
            let _ = invoke_dispatch(&app, "Quit", DISPATCH_METHOD, vec![VARIANT::from(0i32)]);
            return false;
        };
        let Some(doc) = variant_to_dispatch(&doc_var) else {
            let _ = VariantClear(&mut doc_var);
            let _ = VariantClear(&mut docs_var);
            let _ = invoke_dispatch(&app, "Quit", DISPATCH_METHOD, vec![VARIANT::from(0i32)]);
            return false;
        };

        // ExportAsFixedFormat(OutputFileName, ExportFormat=17 (wdExportFormatPDF))
        let exported = invoke_dispatch(
            &doc,
            "ExportAsFixedFormat",
            DISPATCH_METHOD,
            vec![variant_bstr(out_pdf), VARIANT::from(17i32)],
        )
        .is_some();

        let _ = invoke_dispatch(&doc, "Close", DISPATCH_METHOD, vec![VARIANT::from(0i32)]);
        drop(doc);
        let _ = VariantClear(&mut doc_var);
        drop(docs);
        let _ = VariantClear(&mut docs_var);
        let _ = invoke_dispatch(&app, "Quit", DISPATCH_METHOD, vec![VARIANT::from(0i32)]);
        exported
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_file_cache_hash_stable() {
        let dir = std::env::temp_dir().join("explorertags_cache_hash_test");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("sample.pptx");
        std::fs::write(&file, b"hello office").unwrap();

        let h1 = compute_file_cache_hash(&file);
        let h2 = compute_file_cache_hash(&file);
        assert!(h1.is_some());
        assert_eq!(h1, h2);

        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn test_prepare_clean_preview_path_returns_original_when_no_ads() {
        let dir = std::env::temp_dir().join("explorertags_clean_copy_test");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("plain.docx");
        std::fs::write(&file, b"docx").unwrap();

        let res = prepare_clean_preview_path(&file);
        assert_eq!(res, file);

        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir(&dir);
    }
}
