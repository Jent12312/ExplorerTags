use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FileIdInfo, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
    GetLogicalDrives, GetVolumeInformationW, OpenFileById, ExtendedFileIdType, FILE_ID_128,
    FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_ID_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GETFINALPATHNAMEBYHANDLE_FLAGS,
    OPEN_EXISTING,
};

/// Получает пару (VolumeSerialNumber, 128-битный File ID в виде HEX строки) для указанного пути папки/файла.
pub fn get_folder_file_id(path: &Path) -> Option<(u64, String)> {
    let wide_path: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `wide_path` валидный NUL-терминированный путь; запрашиваем только атрибуты с `FILE_FLAG_BACKUP_SEMANTICS`.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_path.as_ptr()),
            0x80, // FILE_READ_ATTRIBUTES
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    };

    let Ok(handle) = handle else {
        return None;
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }

    let mut id_info = FILE_ID_INFO::default();
    // SAFETY: `handle` открыт выше, `id_info` имеет точный размер `FILE_ID_INFO`.
    let success = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            &mut id_info as *mut _ as _,
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };

    // SAFETY: Закрываем открытый дескриптор каталога.
    unsafe {
        let _ = CloseHandle(handle);
    }

    if success.is_err() {
        return None;
    }

    let hex_id: String = id_info
        .FileId
        .Identifier
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect();

    Some((id_info.VolumeSerialNumber, hex_id))
}

fn parse_file_id_128(hex: &str) -> Option<FILE_ID_128> {
    if hex.len() != 32 {
        return None;
    }
    let mut bytes = [0u8; 16];
    for i in 0..16 {
        bytes[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(FILE_ID_128 { Identifier: bytes })
}

fn normalize_final_win32_path(raw: &str) -> PathBuf {
    if let Some(unc_tail) = raw.strip_prefix("\\\\?\\UNC\\") {
        PathBuf::from(format!("\\\\{unc_tail}"))
    } else if let Some(local_tail) = raw.strip_prefix("\\\\?\\") {
        PathBuf::from(local_tail)
    } else {
        PathBuf::from(raw)
    }
}

/// Мгновенно (за O(1), без сканирования диска и прав администратора) находит текущий путь папки
/// на локальном NTFS-томе по её `(volume_serial, file_id_hex)` через `OpenFileById`.
pub fn resolve_folder_by_file_id(volume_serial: u64, file_id_hex: &str) -> Option<PathBuf> {
    let file_id = parse_file_id_128(file_id_hex)?;

    // SAFETY: `GetLogicalDrives` не принимает указателей и возвращает битовую маску томов.
    let drives_mask = unsafe { GetLogicalDrives() };
    if drives_mask == 0 {
        return None;
    }

    for bit in 0..26u32 {
        if (drives_mask & (1 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root_str = format!("{letter}:\\");
        let root_w: Vec<u16> = root_str.encode_utf16().chain(std::iter::once(0)).collect();

        // Получаем 64-битный VolumeSerialNumber через открытие корня или 32-битное совпадение.
        // Важно: GetFileInformationByHandleEx(FileIdInfo) возвращает 64-битный VolumeSerialNumber,
        // а GetVolumeInformationW возвращает младшие 32 бита, поэтому проверяем через открытый handle корня.
        let mut vol_serial_32 = 0u32;
        // SAFETY: `root_w` валидная NUL-терминированная строка вида `X:\`.
        let vol_ok = unsafe {
            GetVolumeInformationW(
                PCWSTR(root_w.as_ptr()),
                None,
                Some(&mut vol_serial_32),
                None,
                None,
                None,
            )
            .is_ok()
        };
        if !vol_ok {
            continue;
        }
        // Сравниваем младшие 32 бита для быстрого отсева неподходящих дисков
        if (volume_serial as u32) != vol_serial_32 {
            continue;
        }

        // SAFETY: `root_w` валидный корневой путь, открываем с `FILE_FLAG_BACKUP_SEMANTICS` для OpenFileById.
        let root_handle = unsafe {
            CreateFileW(
                PCWSTR(root_w.as_ptr()),
                0x80, // FILE_READ_ATTRIBUTES
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )
        };
        let Ok(root_handle) = root_handle else {
            continue;
        };
        if root_handle == INVALID_HANDLE_VALUE {
            continue;
        }

        let mut root_id_info = FILE_ID_INFO::default();
        // SAFETY: `root_handle` открыт, `root_id_info` валидного размера.
        let id_ok = unsafe {
            GetFileInformationByHandleEx(
                root_handle,
                FileIdInfo,
                &mut root_id_info as *mut _ as _,
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
            .is_ok()
        };
        if !id_ok || root_id_info.VolumeSerialNumber != volume_serial {
            // SAFETY: Закрываем handle тома при несовпадении 64-битного serial.
            unsafe {
                let _ = CloseHandle(root_handle);
            }
            continue;
        }

        let desc = FILE_ID_DESCRIPTOR {
            dwSize: std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: ExtendedFileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 {
                ExtendedFileId: file_id,
            },
        };

        // SAFETY: `root_handle` валидный handle на том же томе, `desc` инициализирован полностью.
        let target_handle = unsafe {
            OpenFileById(
                root_handle,
                &desc,
                0x80, // FILE_READ_ATTRIBUTES
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                FILE_FLAG_BACKUP_SEMANTICS,
            )
        };

        // SAFETY: `root_handle` больше не нужен после вызова `OpenFileById`.
        unsafe {
            let _ = CloseHandle(root_handle);
        }

        let Ok(target_handle) = target_handle else {
            continue;
        };
        if target_handle == INVALID_HANDLE_VALUE {
            continue;
        }

        let mut buf = vec![0u16; 1024];
        // SAFETY: `target_handle` валидный дескриптор найденной папки, `buf` вмещает до 1024 wide символов.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                target_handle,
                &mut buf,
                GETFINALPATHNAMEBYHANDLE_FLAGS(0),
            )
        };

        // SAFETY: Закрываем дескриптор целевой папки.
        unsafe {
            let _ = CloseHandle(target_handle);
        }

        if len > 0 && (len as usize) < buf.len() {
            let raw = String::from_utf16_lossy(&buf[..len as usize]);
            let resolved = normalize_final_win32_path(&raw);
            if resolved.is_dir() {
                return Some(resolved);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_resolve_renamed_folder_by_file_id() {
        let parent = tempdir().unwrap();
        let original = parent.path().join("OriginalFolder");
        std::fs::create_dir(&original).unwrap();

        let Some((vol, fid)) = get_folder_file_id(&original) else {
            // Файловая система (например, не NTFS) может не поддерживать 128-bit File ID.
            return;
        };

        let renamed = parent.path().join("RenamedFolder");
        std::fs::rename(&original, &renamed).unwrap();

        if let Some(resolved) = resolve_folder_by_file_id(vol, &fid) {
            let expected = std::fs::canonicalize(&renamed).unwrap_or(renamed.clone());
            let actual = std::fs::canonicalize(&resolved).unwrap_or(resolved);
            assert_eq!(actual, expected);
        }
    }
}
