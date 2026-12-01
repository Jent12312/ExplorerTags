use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, DeleteFileW, ReadFile, WriteFile, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

use crate::desktop_ini::{
    apply_folder_settings_multi, get_folder_state, remove_folder_tag, reset_folder, FolderState,
};
use crate::file_id::get_folder_file_id;
use crate::registry::{current_timestamp, parse_tag_list, FolderRegistry, TaggedFolderRecord};
use crate::shell_notify::notify_shell_item_updated;

const ADS_STREAM_SUFFIX: &str = ":ExplorerTags";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct FileAdsTagsPayload {
    #[serde(default)]
    tags: Vec<String>,
}

fn ads_stream_wide(path: &Path) -> Vec<u16> {
    let raw = format!("{}{ADS_STREAM_SUFFIX}", path.to_string_lossy());
    raw.encode_utf16().chain(std::iter::once(0)).collect()
}

fn clean_tags(tags: &[String]) -> Vec<String> {
    tags.iter()
        .flat_map(|t| parse_tag_list(t))
        .fold(Vec::new(), |mut acc, t| {
            if !acc.contains(&t) {
                acc.push(t);
            }
            acc
        })
}

/// Читает теги файла из NTFS Alternate Data Stream (`<file>:ExplorerTags`).
pub fn read_file_tags_ads(path: &Path) -> Vec<String> {
    let stream_w = ads_stream_wide(path);
    // SAFETY: `stream_w` — NUL-терминированная UTF-16 строка пути потока ADS.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(stream_w.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    let Ok(handle) = handle else {
        return Vec::new();
    };
    if handle == INVALID_HANDLE_VALUE || handle.0.is_null() {
        return Vec::new();
    }

    let mut buf = vec![0u8; 32 * 1024];
    let mut read_bytes = 0u32;
    // SAFETY: `handle` валиден и `buf` достаточной длины для чтения метаданных тегов.
    let ok = unsafe { ReadFile(handle, Some(&mut buf), Some(&mut read_bytes), None) };
    // SAFETY: Закрываем валидный дескриптор файла.
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok.is_err() || read_bytes == 0 {
        return Vec::new();
    }

    let text = String::from_utf8_lossy(&buf[..read_bytes as usize]);
    if let Ok(parsed) = serde_json::from_str::<FileAdsTagsPayload>(&text) {
        return clean_tags(&parsed.tags);
    }
    parse_tag_list(&text)
}

/// Записывает (или удаляет при пустом списке) теги файла в NTFS ADS `<file>:ExplorerTags`.
pub fn write_file_tags_ads(path: &Path, tags: &[String]) -> Result<(), String> {
    let cleaned = clean_tags(tags);
    let stream_w = ads_stream_wide(path);

    if cleaned.is_empty() {
        // SAFETY: `stream_w` — валидная NUL-терминированная строка потока ADS.
        unsafe {
            let _ = DeleteFileW(PCWSTR(stream_w.as_ptr()));
        }
        return Ok(());
    }

    let payload = FileAdsTagsPayload { tags: cleaned };
    let data = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;

    // SAFETY: `stream_w` — NUL-терминированная UTF-16 строка потока ADS на NTFS.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(stream_w.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|e| format!("ADS open failed: {e}"))?;

    if handle == INVALID_HANDLE_VALUE || handle.0.is_null() {
        return Err("Invalid ADS handle".to_string());
    }

    let mut written = 0u32;
    // SAFETY: `handle` валиден, `data` живёт на время вызова `WriteFile`.
    let write_res = unsafe { WriteFile(handle, Some(&data), Some(&mut written), None) };
    // SAFETY: Закрываем дескриптор.
    unsafe {
        let _ = CloseHandle(handle);
    }
    write_res.map_err(|e| format!("ADS write failed: {e}"))?;
    Ok(())
}

/// Универсально получает состояние элемента (папки или файла): теги и иконку (для папок).
pub fn get_item_state<P: AsRef<Path>>(path: P) -> FolderState {
    let p = path.as_ref();
    if p.is_dir() {
        return get_folder_state(p);
    }

    let mut tags = read_file_tags_ads(p);
    if tags.is_empty() {
        let reg = FolderRegistry::load();
        if let Some(rec) = reg.find_by_normalized_path(p) {
            tags = rec.effective_tags();
        }
    }

    FolderState {
        folder_path: p.to_path_buf(),
        tag: if tags.is_empty() {
            None
        } else {
            Some(tags.join("; "))
        },
        tags,
        icon_path: None,
    }
}

/// Читает список тегов папки или файла максимально быстро (без полного перебора, для IPC и колонок).
pub fn read_item_tags<P: AsRef<Path>>(path: P) -> Vec<String> {
    let p = path.as_ref();
    if p.is_dir() {
        return get_folder_state(p).tags;
    }
    let ads = read_file_tags_ads(p);
    if !ads.is_empty() {
        return ads;
    }
    let reg = FolderRegistry::load();
    reg.find_by_normalized_path(p)
        .map(|r| r.effective_tags())
        .unwrap_or_default()
}

/// Универсально применяет теги (и иконку, если это папка) к папке или файлу.
pub fn apply_item_settings<P: AsRef<Path>>(
    path: P,
    icon_path: Option<&str>,
    tags: Option<&[String]>,
) -> Result<(), String> {
    let p = path.as_ref();
    if p.is_dir() {
        return apply_folder_settings_multi(p, icon_path, tags);
    }

    let Some(tag_slice) = tags else {
        return Ok(());
    };

    let cleaned = clean_tags(tag_slice);
    // На не-NTFS (FAT32/exFAT) ADS вернёт ошибку — не прерываем, т.к. сохраним в FolderRegistry.
    let _ = write_file_tags_ads(p, &cleaned);
    sync_file_registry(p, &cleaned)?;
    notify_shell_item_updated(p);
    Ok(())
}

/// Снимает все теги с папки или файла.
pub fn remove_item_tags<P: AsRef<Path>>(path: P) -> Result<(), String> {
    let p = path.as_ref();
    if p.is_dir() {
        return remove_folder_tag(p);
    }

    let _ = write_file_tags_ads(p, &[]);
    sync_file_registry(p, &[])?;
    notify_shell_item_updated(p);
    Ok(())
}

/// Полный сброс оформления элемента (для папки — иконка + теги, для файла — теги).
pub fn reset_item<P: AsRef<Path>>(path: P) -> Result<(), String> {
    let p = path.as_ref();
    if p.is_dir() {
        return reset_folder(p);
    }
    remove_item_tags(p)
}

fn sync_file_registry(file_path: &Path, tags: &[String]) -> Result<(), String> {
    sync_file_registry_with(file_path, tags, &mut FolderRegistry::load())
}

fn sync_file_registry_with(
    file_path: &Path,
    tags: &[String],
    reg: &mut FolderRegistry,
) -> Result<(), String> {
    if tags.is_empty() {
        reg.remove(file_path);
    } else {
        let (vol, fid) = match get_folder_file_id(file_path) {
            Some((v, id)) => (Some(v), Some(id)),
            None => (None, None),
        };
        let size_bytes = fs::metadata(file_path).ok().map(|m| m.len());
        reg.upsert(TaggedFolderRecord {
            path: file_path.to_path_buf(),
            tag: Some(tags.join("; ")),
            tags: tags.to_vec(),
            icon_path: None,
            color_hex: None,
            volume_serial: vol,
            file_id: fid,
            cached_size_bytes: size_bytes,
            is_dir: Some(false),
            updated_at: current_timestamp(),
        });
    }
    reg.save()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_file_tags_ads_and_registry_preserve_content() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("README.md");
        let reg_path = dir.path().join("registry.json");
        let original_body = b"# ExplorerTags\nKeep my bytes untouched!\n";
        fs::write(&file, original_body).unwrap();

        let tags = vec!["Документация".to_string(), "Важно".to_string()];
        let _ = write_file_tags_ads(&file, &tags);
        let mut reg = FolderRegistry::load_from_path(reg_path.clone());
        sync_file_registry_with(&file, &tags, &mut reg).unwrap();

        // Основное содержимое файла не должно измениться
        assert_eq!(fs::read(&file).unwrap(), original_body);

        // На NTFS поток ADS возвращает теги сразу; на не-NTFS проверяем реестр
        let ads_tags = read_file_tags_ads(&file);
        if !ads_tags.is_empty() {
            assert_eq!(ads_tags, tags);
        }
        let reloaded = FolderRegistry::load_from_path(reg_path);
        let rec = reloaded.find_by_normalized_path(&file).unwrap();
        assert_eq!(rec.effective_tags(), tags);
        assert_eq!(rec.is_dir, Some(false));
        assert_eq!(rec.cached_size_bytes, Some(original_body.len() as u64));

        // Очистка
        let _ = write_file_tags_ads(&file, &[]);
        let mut reg_clean = FolderRegistry::load_from_path(reloaded.all()[0].path.with_file_name("registry.json"));
        sync_file_registry_with(&file, &[], &mut reg_clean).unwrap();
        assert!(read_file_tags_ads(&file).is_empty());
        assert_eq!(fs::read(&file).unwrap(), original_body);
    }
}
