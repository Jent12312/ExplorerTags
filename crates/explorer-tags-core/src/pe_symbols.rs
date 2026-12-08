use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use msvc_demangler::{demangle, DemangleFlags};
use pdb::{FallibleIterator, PDB, SymbolData};
use serde::{Deserialize, Serialize};
use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

use crate::storage_lock::{atomic_write_bytes, NamedMutexGuard};
use crate::tags_store::TagsStore;

const SYMBOLS_MUTEX_NAME: &str = "Local\\ExplorerTagsSymbolsMutex";
pub const CURRENT_SYMBOL_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeDebugInfo {
    pub pdb_name: String,
    pub pdb_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageSymbolOffsets {
    #[serde(default)]
    pub schema_version: u32,
    pub pdb_id: String,
    pub cfs_get_size_rva: u32,
    pub recursive_prepare_rva: Option<u32>,
    pub recursive_do_rva: Option<u32>,
    pub cdef_item_get_value_rva: Option<u32>,
    pub cdef_get_item_property_rva: Option<u32>,
    pub cfs_map_column_to_scid_rva: Option<u32>,
    pub cfs_get_details_ex_rva: Option<u32>,
    pub cfs_compare_ids_rva: Option<u32>,
    #[serde(default)]
    pub cfs_bind_to_object_rva: Option<u32>,
}

pub fn system_windows_storage_path() -> PathBuf {
    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    PathBuf::from(sys_root).join("System32").join("windows.storage.dll")
}

pub fn offsets_cache_path() -> PathBuf {
    TagsStore::app_data_dir().join("symbol_offsets.json")
}

pub fn load_cached_storage_offsets(expected_pdb_id: Option<&str>) -> Option<StorageSymbolOffsets> {
    let path = offsets_cache_path();
    let _guard = NamedMutexGuard::acquire(SYMBOLS_MUTEX_NAME, 3000);
    let content = fs::read_to_string(path).ok()?;
    let parsed: StorageSymbolOffsets = serde_json::from_str(&content).ok()?;
    if parsed.cfs_get_size_rva == 0 || parsed.schema_version < CURRENT_SYMBOL_SCHEMA_VERSION {
        return None;
    }
    if let Some(expected) = expected_pdb_id {
        if !parsed.pdb_id.eq_ignore_ascii_case(expected) {
            return None;
        }
    }
    Some(parsed)
}

pub fn save_cached_storage_offsets(offsets: &StorageSymbolOffsets) -> Result<(), String> {
    let _guard = NamedMutexGuard::acquire(SYMBOLS_MUTEX_NAME, 5000);
    let json = serde_json::to_string_pretty(offsets).map_err(|e| e.to_string())?;
    atomic_write_bytes(&offsets_cache_path(), json.as_bytes())
}

fn read_u16(bytes: &[u8], off: usize) -> Option<u16> {
    let slice = bytes.get(off..off + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

struct SectionRange {
    virt_addr: u32,
    virt_size: u32,
    raw_ptr: u32,
    raw_size: u32,
}

fn rva_to_file_offset(rva: u32, sections: &[SectionRange]) -> Option<usize> {
    for s in sections {
        let span = s.virt_size.max(s.raw_size);
        if rva >= s.virt_addr && rva < s.virt_addr.saturating_add(span) {
            let delta = rva - s.virt_addr;
            if delta < s.raw_size {
                return Some((s.raw_ptr + delta) as usize);
            }
        }
    }
    None
}

/// Извлекает имя PDB и строку идентификатора GUID+Age из PE Debug Directory (`RSDS`).
pub fn extract_pe_rsds(pe_path: &Path) -> Result<PeDebugInfo, String> {
    let data = fs::read(pe_path).map_err(|e| format!("Failed to read {}: {e}", pe_path.display()))?;
    if data.len() < 0x40 || &data[0..2] != b"MZ" {
        return Err("Not a valid MZ PE file".to_string());
    }

    let e_lfanew = read_u32(&data, 0x3C).ok_or("Missing e_lfanew")? as usize;
    if data.get(e_lfanew..e_lfanew + 4) != Some(b"PE\0\0") {
        return Err("Missing PE signature".to_string());
    }

    let coff = e_lfanew + 4;
    let num_sections = read_u16(&data, coff + 2).ok_or("Missing NumberOfSections")? as usize;
    let size_opt_hdr = read_u16(&data, coff + 16).ok_or("Missing SizeOfOptionalHeader")? as usize;
    let opt = coff + 20;

    let magic = read_u16(&data, opt).ok_or("Missing OptionalHeader Magic")?;
    let debug_dir_entry_off = match magic {
        0x020B => opt + 112 + 6 * 8, // PE32+
        0x010B => opt + 96 + 6 * 8,  // PE32
        _ => return Err(format!("Unsupported PE magic: {magic:#x}")),
    };

    let debug_rva = read_u32(&data, debug_dir_entry_off).ok_or("Missing Debug Dir RVA")?;
    let debug_size = read_u32(&data, debug_dir_entry_off + 4).ok_or("Missing Debug Dir Size")?;
    if debug_rva == 0 || debug_size < 28 {
        return Err("No debug directory present".to_string());
    }

    let sec_table = opt + size_opt_hdr;
    let mut sections = Vec::with_capacity(num_sections);
    for i in 0..num_sections {
        let off = sec_table + i * 40;
        let virt_size = read_u32(&data, off + 8).ok_or("Truncated section header")?;
        let virt_addr = read_u32(&data, off + 12).ok_or("Truncated section header")?;
        let raw_size = read_u32(&data, off + 16).ok_or("Truncated section header")?;
        let raw_ptr = read_u32(&data, off + 20).ok_or("Truncated section header")?;
        sections.push(SectionRange {
            virt_addr,
            virt_size,
            raw_ptr,
            raw_size,
        });
    }

    let debug_off = rva_to_file_offset(debug_rva, &sections)
        .ok_or("Could not map Debug Directory RVA to file offset")?;
    let count = (debug_size as usize) / 28;

    for i in 0..count {
        let entry = debug_off + i * 28;
        let dbg_type = read_u32(&data, entry + 12).unwrap_or(0);
        if dbg_type != 2 {
            // IMAGE_DEBUG_TYPE_CODEVIEW
            continue;
        }
        let size_of_data = read_u32(&data, entry + 16).unwrap_or(0) as usize;
        let ptr_raw = read_u32(&data, entry + 24).unwrap_or(0) as usize;
        let Some(cv) = data.get(ptr_raw..ptr_raw.saturating_add(size_of_data)) else {
            continue;
        };
        if cv.len() < 25 || &cv[0..4] != b"RSDS" {
            continue;
        }

        let d1 = read_u32(cv, 4).unwrap_or(0);
        let d2 = read_u16(cv, 8).unwrap_or(0);
        let d3 = read_u16(cv, 10).unwrap_or(0);
        let d4 = &cv[12..20];
        let age = read_u32(cv, 20).unwrap_or(1);

        let raw_name = &cv[24..];
        let nul_pos = raw_name.iter().position(|&b| b == 0).unwrap_or(raw_name.len());
        let full_pdb = String::from_utf8_lossy(&raw_name[..nul_pos]).to_string();
        let pdb_name = full_pdb
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("windows.storage.pdb")
            .to_string();

        let pdb_id = format!(
            "{d1:08X}{d2:04X}{d3:04X}{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}{age:x}",
            d4[0], d4[1], d4[2], d4[3], d4[4], d4[5], d4[6], d4[7]
        );

        return Ok(PeDebugInfo { pdb_name, pdb_id });
    }

    Err("RSDS CodeView debug record not found".to_string())
}

struct WinHttpHandle(*mut core::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` — открытый WinHTTP handle, закрываем однократно.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Скачивает `.pdb` с Microsoft Symbol Server (`msdl.microsoft.com`) через системный WinHTTP.
pub fn download_pdb_from_msdl(info: &PeDebugInfo, dest_path: &Path) -> Result<(), String> {
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let part_path = dest_path.with_extension("pdb.part");
    let path_str = format!(
        "/download/symbols/{}/{}/{}",
        info.pdb_name, info.pdb_id, info.pdb_name
    );
    let path_w: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

    // SAFETY: Передаём корректные строковые литералы UTF-16 и валидные параметры WinHTTP.
    let session = unsafe {
        WinHttpOpen(
            w!("ExplorerTags-SymbolClient/2.0"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session.is_null() {
        return Err("WinHttpOpen failed".to_string());
    }
    let _session_guard = WinHttpHandle(session);

    // SAFETY: `session` открыт и валиден.
    unsafe {
        let _ = WinHttpSetTimeouts(session, 10_000, 15_000, 30_000, 60_000);
    }

    // SAFETY: `session` валиден, host — UTF-16 литерал `msdl.microsoft.com`.
    let connect = unsafe { WinHttpConnect(session, w!("msdl.microsoft.com"), 443, 0) };
    if connect.is_null() {
        return Err("WinHttpConnect failed".to_string());
    }
    let _connect_guard = WinHttpHandle(connect);

    // SAFETY: `connect` и `path_w` валидны, используем HTTPS (`WINHTTP_FLAG_SECURE`).
    let request = unsafe {
        WinHttpOpenRequest(
            connect,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if request.is_null() {
        return Err("WinHttpOpenRequest failed".to_string());
    }
    let _req_guard = WinHttpHandle(request);

    // SAFETY: `request` валиден; ждём заголовки ответа HTTP.
    unsafe {
        WinHttpSendRequest(request, None, None, 0, 0, 0).map_err(|e| format!("SendRequest: {e}"))?;
        WinHttpReceiveResponse(request, std::ptr::null_mut())
            .map_err(|e| format!("ReceiveResponse: {e}"))?;
    }

    let mut status_code: u32 = 0;
    let mut status_size: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: Буфер `status_code` размером 4 байта соответствует `WINHTTP_QUERY_FLAG_NUMBER`.
    unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut core::ffi::c_void),
            &mut status_size,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("QueryHeaders: {e}"))?;
    }

    if status_code != 200 {
        return Err(format!("MSDL returned HTTP {status_code} for {}", path_str));
    }

    let file = File::create(&part_path).map_err(|e| e.to_string())?;
    let mut writer = BufWriter::new(file);
    let mut buf = vec![0u8; 64 * 1024];

    loop {
        let mut avail: u32 = 0;
        // SAFETY: `request` валиден и открыт для потокового чтения ответа.
        unsafe {
            WinHttpQueryDataAvailable(request, &mut avail)
                .map_err(|e| format!("QueryDataAvailable: {e}"))?;
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(buf.len()) as u32;
        let mut read: u32 = 0;
        // SAFETY: `buf` имеет емкость не менее `to_read`.
        unsafe {
            WinHttpReadData(
                request,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                to_read,
                &mut read,
            )
            .map_err(|e| format!("ReadData: {e}"))?;
        }
        if read == 0 {
            break;
        }
        writer
            .write_all(&buf[..read as usize])
            .map_err(|e| e.to_string())?;
    }

    writer.flush().map_err(|e| e.to_string())?;
    drop(writer);
    fs::rename(&part_path, dest_path).map_err(|e| e.to_string())?;
    Ok(())
}

/// Извлекает точные RVA-смещения методов `windows.storage.dll` из локального `.pdb`.
pub fn parse_storage_pdb_offsets(
    pdb_path: &Path,
    pdb_id: &str,
) -> Result<StorageSymbolOffsets, String> {
    let file = File::open(pdb_path).map_err(|e| format!("Open PDB: {e}"))?;
    let mut pdb = PDB::open(file).map_err(|e| format!("Parse PDB: {e}"))?;
    let address_map = pdb.address_map().map_err(|e| e.to_string())?;
    let symbol_table = pdb.global_symbols().map_err(|e| e.to_string())?;

    let mut cfs_get_size = None;
    let mut rec_prepare = None;
    let mut rec_do = None;
    let mut item_get_value = None;
    let mut get_item_prop = None;
    let mut map_col_scid = None;
    let mut get_details_ex = None;
    let mut compare_ids = None;
    let mut bind_to_object = None;

    let mut syms = symbol_table.iter();
    while let Some(sym) = syms.next().map_err(|e| e.to_string())? {
        let (name_raw, offset) = match sym.parse() {
            Ok(SymbolData::Public(data)) => (data.name.to_string(), data.offset),
            Ok(SymbolData::Procedure(data)) => (data.name.to_string(), data.offset),
            _ => continue,
        };

        if !name_raw.contains("CFSFolder@@")
            && !name_raw.contains("CRecursiveFolderOperation@@")
            && !name_raw.contains("CDefCollection@@")
        {
            continue;
        }

        let Some(rva) = offset.to_rva(&address_map) else {
            continue;
        };
        let rva_u32 = rva.0;
        let demangled = demangle(&name_raw, DemangleFlags::COMPLETE).unwrap_or_else(|_| name_raw.to_string());
        if demangled.contains('`') {
            continue;
        }

        if name_raw.starts_with("?_GetSize@CFSFolder@@") && demangled.contains("CFSFolder::_GetSize(") {
            cfs_get_size.get_or_insert(rva_u32);
        } else if name_raw.starts_with("?Prepare@CRecursiveFolderOperation@@")
            && demangled.contains("CRecursiveFolderOperation::Prepare(void)")
        {
            rec_prepare.get_or_insert(rva_u32);
        } else if name_raw.starts_with("?Do@CRecursiveFolderOperation@@")
            && demangled.contains("CRecursiveFolderOperation::Do(void)")
        {
            rec_do.get_or_insert(rva_u32);
        } else if name_raw.starts_with("?Item_GetValue@CDefCollection@@")
            && demangled.contains("CDefCollection::Item_GetValue(")
        {
            item_get_value.get_or_insert(rva_u32);
        } else if name_raw.starts_with("?_GetItemProperty@CDefCollection@@")
            && demangled.contains("CDefCollection::_GetItemProperty(")
        {
            get_item_prop.get_or_insert(rva_u32);
        } else if name_raw.starts_with("?MapColumnToSCID@CFSFolder@@")
            && demangled.contains("CFSFolder::MapColumnToSCID(")
        {
            map_col_scid.get_or_insert(rva_u32);
        } else if name_raw.starts_with("?GetDetailsEx@CFSFolder@@")
            && demangled.contains("CFSFolder::GetDetailsEx(")
        {
            get_details_ex.get_or_insert(rva_u32);
        } else if name_raw.starts_with("?BindToObject@CFSFolder@@")
            && demangled.contains("CFSFolder::BindToObject(")
        {
            bind_to_object.get_or_insert(rva_u32);
        } else if name_raw.starts_with("?CompareIDs@CFSFolder@@")
            && demangled.contains("CFSFolder::CompareIDs(")
            && !name_raw.contains("G")
            && compare_ids.is_none()
        {
            compare_ids = Some(rva_u32);
        }
        // На всякий случай: предпочтительная основная перегрузка CompareIDs (3 параметра)
        if name_raw.starts_with("?CompareIDs@CFSFolder@@")
            && demangled.contains("_ITEMIDLIST_RELATIVE")
        {
            compare_ids = Some(rva_u32);
        }
    }

    let Some(cfs_get_size_rva) = cfs_get_size else {
        return Err("CFSFolder::_GetSize symbol was not found in PDB".to_string());
    };

    Ok(StorageSymbolOffsets {
        schema_version: CURRENT_SYMBOL_SCHEMA_VERSION,
        pdb_id: pdb_id.to_string(),
        cfs_get_size_rva,
        recursive_prepare_rva: rec_prepare,
        recursive_do_rva: rec_do,
        cdef_item_get_value_rva: item_get_value,
        cdef_get_item_property_rva: get_item_prop,
        cfs_map_column_to_scid_rva: map_col_scid,
        cfs_get_details_ex_rva: get_details_ex,
        cfs_compare_ids_rva: compare_ids,
        cfs_bind_to_object_rva: bind_to_object,
    })
}

/// Проверяет кэш смещений для текущей `windows.storage.dll` и при необходимости скачивает PDB.
pub fn ensure_storage_symbols_resolved() -> Result<StorageSymbolOffsets, String> {
    let storage_path = system_windows_storage_path();
    let info = extract_pe_rsds(&storage_path)?;

    if let Some(cached) = load_cached_storage_offsets(Some(&info.pdb_id)) {
        return Ok(cached);
    }

    let symbols_dir = TagsStore::app_data_dir().join("Symbols");
    let pdb_file = symbols_dir.join(format!("{}.{}", info.pdb_name, info.pdb_id));
    if !pdb_file.is_file() {
        download_pdb_from_msdl(&info, &pdb_file)?;
    }

    let offsets = parse_storage_pdb_offsets(&pdb_file, &info.pdb_id)?;
    save_cached_storage_offsets(&offsets)?;

    // Очищаем тяжёлый .pdb после сохранения компактного symbol_offsets.json
    let _ = fs::remove_file(&pdb_file);
    Ok(offsets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_rsds_from_system_windows_storage() {
        let path = system_windows_storage_path();
        assert!(path.is_file(), "windows.storage.dll should exist");
        let info = extract_pe_rsds(&path).expect("extract RSDS from windows.storage.dll");
        assert!(info.pdb_name.to_ascii_lowercase().ends_with(".pdb"));
        assert!(info.pdb_id.len() >= 33);
    }

    #[test]
    #[ignore = "Downloads public PDB from msdl.microsoft.com to verify live resolution"]
    fn test_live_msdl_resolve_storage_symbols() {
        let offsets = ensure_storage_symbols_resolved().expect("resolve windows.storage.dll offsets");
        println!("Resolved offsets: {offsets:#x?}");
        assert!(offsets.cfs_get_size_rva > 0);
        assert!(offsets.recursive_prepare_rva.is_some());
        assert!(offsets.recursive_do_rva.is_some());
        assert!(offsets.cdef_item_get_value_rva.is_some());
        assert!(offsets.cdef_get_item_property_rva.is_some());
        assert!(offsets.cfs_map_column_to_scid_rva.is_some());
        assert!(offsets.cfs_get_details_ex_rva.is_some());
        assert!(offsets.cfs_compare_ids_rva.is_some());
        assert!(offsets.cfs_bind_to_object_rva.is_some());
    }

    #[test]
    fn test_cached_storage_offsets_rejects_old_schema_version() {
        let legacy_json = r#"{
            "pdb_id": "ABC123",
            "cfs_get_size_rva": 100,
            "cfs_get_details_ex_rva": 200
        }"#;
        let legacy: StorageSymbolOffsets = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy.schema_version, 0);
        assert!(legacy.schema_version < CURRENT_SYMBOL_SCHEMA_VERSION);
        assert!(legacy.cfs_bind_to_object_rva.is_none());

        let v2_json = r#"{
            "schema_version": 2,
            "pdb_id": "ABC123",
            "cfs_get_size_rva": 100,
            "cfs_bind_to_object_rva": 300
        }"#;
        let v2: StorageSymbolOffsets = serde_json::from_str(v2_json).unwrap();
        assert_eq!(v2.schema_version, CURRENT_SYMBOL_SCHEMA_VERSION);
        assert_eq!(v2.cfs_bind_to_object_rva, Some(300));
    }
}
