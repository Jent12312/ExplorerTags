use crate::storage_lock::{atomic_write_bytes, NamedMutexGuard};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const REGISTRY_MUTEX_NAME: &str = "Local\\ExplorerTagsRegistryMutex";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaggedFolderRecord {
    pub path: PathBuf,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub icon_path: Option<String>,
    pub color_hex: Option<String>,
    pub volume_serial: Option<u64>,
    pub file_id: Option<String>,
    #[serde(default)]
    pub cached_size_bytes: Option<u64>,
    #[serde(default)]
    pub is_dir: Option<bool>,
    pub updated_at: u64,
}

impl TaggedFolderRecord {
    /// Возвращает актуальный список тегов с обратной совместимостью со старым полем `tag`.
    pub fn effective_tags(&self) -> Vec<String> {
        if !self.tags.is_empty() {
            return self.tags.clone();
        }
        if let Some(single) = &self.tag {
            return parse_tag_list(single);
        }
        Vec::new()
    }

    /// Форматирует теги для отображения в одной строке.
    pub fn display_tags(&self) -> String {
        self.effective_tags().join("; ")
    }
}

/// Разбирает строку тегов (поддерживает разделитель `;`) в очищенный список без дублей.
pub fn parse_tag_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(';') {
        let trimmed = part.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RegistryData {
    pub folders: Vec<TaggedFolderRecord>,
}

pub struct FolderRegistry {
    storage_path: PathBuf,
    data: RegistryData,
}

impl FolderRegistry {
    pub fn default_storage_path() -> PathBuf {
        let app_dir = if let Ok(app_data) = std::env::var("APPDATA") {
            PathBuf::from(app_data).join("ExplorerTags")
        } else {
            PathBuf::from(".").join("ExplorerTags")
        };
        app_dir.join("registry.json")
    }

    pub fn load() -> Self {
        Self::load_from_path(Self::default_storage_path())
    }

    pub fn load_from_path(storage_path: PathBuf) -> Self {
        let _guard = NamedMutexGuard::acquire(REGISTRY_MUTEX_NAME, 3000);
        if storage_path.is_file() {
            if let Ok(content) = fs::read_to_string(&storage_path) {
                let clean = content.trim_start_matches('\u{FEFF}');
                if let Ok(mut data) = serde_json::from_str::<RegistryData>(clean) {
                    for rec in &mut data.folders {
                        if rec.tags.is_empty() {
                            if let Some(single) = &rec.tag {
                                rec.tags = parse_tag_list(single);
                            }
                        }
                    }
                    return Self { storage_path, data };
                }
            }
        }

        Self {
            storage_path,
            data: RegistryData::default(),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let _guard = NamedMutexGuard::acquire(REGISTRY_MUTEX_NAME, 5000);
        let json = serde_json::to_string_pretty(&self.data).map_err(|e| e.to_string())?;
        atomic_write_bytes(&self.storage_path, json.as_bytes())
    }

    pub fn all(&self) -> &[TaggedFolderRecord] {
        &self.data.folders
    }

    pub fn all_mut(&mut self) -> &mut Vec<TaggedFolderRecord> {
        &mut self.data.folders
    }

    pub fn upsert(&mut self, mut record: TaggedFolderRecord) {
        if record.tags.is_empty() {
            if let Some(single) = &record.tag {
                record.tags = parse_tag_list(single);
            }
        }
        if record.tag.is_none() && !record.tags.is_empty() {
            record.tag = Some(record.tags.join("; "));
        }
        if let Some(existing) = self.data.folders.iter_mut().find(|r| r.path == record.path) {
            if record.cached_size_bytes.is_none() {
                record.cached_size_bytes = existing.cached_size_bytes;
            }
            *existing = record;
        } else {
            self.data.folders.push(record);
        }
    }

    pub fn remove(&mut self, path: &Path) -> bool {
        let prev_len = self.data.folders.len();
        self.data.folders.retain(|r| r.path != path);
        self.data.folders.len() != prev_len
    }

    pub fn find_by_path(&self, path: &Path) -> Option<&TaggedFolderRecord> {
        self.data.folders.iter().find(|r| r.path == path)
    }

    pub fn find_by_normalized_path(&self, path: &Path) -> Option<&TaggedFolderRecord> {
        let needle = crate::folder_size::normalize_folder_key(path);
        self.data
            .folders
            .iter()
            .find(|r| r.path == path || crate::folder_size::normalize_folder_key(&r.path) == needle)
    }

    pub fn find_by_file_id(&self, volume: u64, file_id: &str) -> Option<&TaggedFolderRecord> {
        self.data.folders.iter().find(|r| {
            r.volume_serial == Some(volume)
                && r.file_id
                    .as_deref()
                    .map(|id| id.eq_ignore_ascii_case(file_id))
                    .unwrap_or(false)
        })
    }

    pub fn update_path_by_file_id(&mut self, volume: u64, file_id: &str, new_path: PathBuf) -> bool {
        if let Some(record) = self.data.folders.iter_mut().find(|r| {
            r.volume_serial == Some(volume)
                && r.file_id
                    .as_deref()
                    .map(|id| id.eq_ignore_ascii_case(file_id))
                    .unwrap_or(false)
        }) {
            record.path = new_path;
            record.updated_at = current_timestamp();
            true
        } else {
            false
        }
    }
}

pub fn current_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_registry_loads_json_with_utf8_bom() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("registry.json");
        let payload = "\u{FEFF}{\"folders\":[{\"path\":\"B:\\\\Demo\",\"tags\":[\"Проекты\"],\"icon_path\":null,\"color_hex\":null,\"volume_serial\":null,\"file_id\":null,\"is_dir\":true,\"updated_at\":1}]}";
        fs::write(&path, payload.as_bytes()).unwrap();
        let reg = FolderRegistry::load_from_path(path);
        assert_eq!(reg.all().len(), 1);
        assert_eq!(reg.all()[0].effective_tags(), vec!["Проекты".to_string()]);
    }
}
