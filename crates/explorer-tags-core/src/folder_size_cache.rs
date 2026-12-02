use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::folder_size::{normalize_folder_key, FolderSizeResult, FolderSizeSource};
use crate::storage_lock::atomic_write_bytes;
use crate::tags_store::TagsStore;

const CACHE_FILE_NAME: &str = "folder_sizes.json";
const MAX_PERSISTED_ENTRIES: usize = 16_384;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CachedFolderSizeEntry {
    pub path: String,
    pub bytes: u64,
    pub files_count: u64,
    pub dirs_count: u64,
    #[serde(default)]
    pub partial: bool,
    #[serde(default)]
    pub dir_mtime_100ns: u64,
    #[serde(default)]
    pub updated_unix_secs: u64,
    #[serde(default)]
    pub last_accessed_unix_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct FolderSizeCacheFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    entries: HashMap<String, CachedFolderSizeEntry>,
}

fn default_version() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheLookup {
    Hit(FolderSizeResult),
    /// Устаревшая запись: содержит последний известный размер (для показа без мерцания),
    /// но требует фонового пересчёта при просмотре.
    Stale(FolderSizeResult),
    Miss,
}

/// Постоянный дисковый кэш размеров папок (`%APPDATA%\ExplorerTags\folder_sizes.json`).
/// Не сбрасывает записи по TTL: запись остаётся актуальной между перезапусками
/// до изменения `mtime` папки или точечной инвалидации от наблюдателя ФС.
pub struct FolderSizeCacheStore {
    file_path: PathBuf,
    entries: HashMap<String, CachedFolderSizeEntry>,
    dirty_keys: HashSet<String>,
    dirty_disk: bool,
}

impl FolderSizeCacheStore {
    pub fn default_file_path() -> PathBuf {
        TagsStore::app_data_dir().join(CACHE_FILE_NAME)
    }

    pub fn load_default() -> Self {
        Self::load_from_path(Self::default_file_path())
    }

    pub fn load_from_path(file_path: PathBuf) -> Self {
        let mut entries = HashMap::new();
        if let Ok(raw) = fs::read_to_string(&file_path) {
            if let Ok(parsed) = serde_json::from_str::<FolderSizeCacheFile>(&raw) {
                for (k, v) in parsed.entries {
                    if !v.partial && !k.is_empty() {
                        entries.insert(k, v);
                    }
                }
            }
        }
        Self {
            file_path,
            entries,
            dirty_keys: HashSet::new(),
            dirty_disk: false,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.dirty_keys.clear();
        self.dirty_disk = true;
    }

    pub fn is_dirty_disk(&self) -> bool {
        self.dirty_disk
    }

    pub fn cached_drive_roots(&self) -> Vec<PathBuf> {
        let mut roots = HashSet::new();
        for key in self.entries.keys() {
            if let Some(root) = extract_local_drive_root(Path::new(key)) {
                roots.insert(root);
            }
        }
        roots.into_iter().collect()
    }

    /// Проверяет наличие актуального кэша для `path`.
    /// Выполняет быструю проверку `mtime` каталога без обхода вложенных файлов.
    pub fn lookup(&mut self, path: &Path) -> CacheLookup {
        let key = normalize_folder_key(path);
        let is_dirty = self.dirty_keys.contains(&key);

        let Some(entry) = self.entries.get_mut(&key) else {
            return CacheLookup::Miss;
        };

        let cached_res = FolderSizeResult {
            bytes: entry.bytes,
            files_count: entry.files_count,
            dirs_count: entry.dirs_count,
            partial: false,
            source: FolderSizeSource::Cache,
        };

        if entry.partial || is_dirty {
            entry.last_accessed_unix_secs = now_unix_secs();
            return CacheLookup::Stale(cached_res);
        }

        let Some(current_mtime) = read_dir_mtime_100ns(path) else {
            self.entries.remove(&key);
            self.dirty_disk = true;
            return CacheLookup::Miss;
        };

        if entry.dir_mtime_100ns != 0 && current_mtime != entry.dir_mtime_100ns {
            self.dirty_keys.insert(key);
            entry.last_accessed_unix_secs = now_unix_secs();
            return CacheLookup::Stale(cached_res);
        }

        entry.last_accessed_unix_secs = now_unix_secs();
        CacheLookup::Hit(cached_res)
    }

    pub fn entry_files_count(&self, path: &Path) -> u64 {
        let key = normalize_folder_key(path);
        self.entries.get(&key).map(|e| e.files_count).unwrap_or(0)
    }

    /// Пакетное сохранение посчитанных папок (root + подпапки из одного прохода).
    pub fn upsert_batch(&mut self, items: &[(PathBuf, FolderSizeResult)]) {
        for (p, r) in items {
            self.upsert(p, r);
        }
    }

    /// Сохраняет посчитанный размер папки в кэш. Частичные результаты (`partial`) не закрепляются.
    pub fn upsert(&mut self, path: &Path, result: &FolderSizeResult) {
        let key = normalize_folder_key(path);
        if key.is_empty() {
            return;
        }
        self.dirty_keys.remove(&key);
        if result.partial {
            return;
        }

        if !self.entries.contains_key(&key) && self.entries.len() >= MAX_PERSISTED_ENTRIES {
            self.evict_lru();
        }

        let now = now_unix_secs();
        let mtime = read_dir_mtime_100ns(path).unwrap_or(0);
        let clean_display = path
            .to_string_lossy()
            .strip_prefix("\\\\?\\")
            .unwrap_or(&path.to_string_lossy())
            .trim_end_matches('\\')
            .to_string();

        self.entries.insert(
            key,
            CachedFolderSizeEntry {
                path: if clean_display.is_empty() {
                    path.to_string_lossy().to_string()
                } else {
                    clean_display
                },
                bytes: result.bytes,
                files_count: result.files_count,
                dirs_count: result.dirs_count,
                partial: false,
                dir_mtime_100ns: mtime,
                updated_unix_secs: now,
                last_accessed_unix_secs: now,
            },
        );
        self.dirty_disk = true;
    }

    /// Точечно помечает как устаревшие только ту закэшированную папку, где изменился файл,
    /// и её закэшированных предков. Возвращает список путей к пересчёту (от ближайшего к корню).
    pub fn mark_changed_path(&mut self, changed_path: &Path) -> Vec<PathBuf> {
        let mut affected = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor: Option<&Path> = Some(changed_path);

        while let Some(cur) = cursor {
            let key = normalize_folder_key(cur);
            if !key.is_empty() && seen.insert(key.clone()) {
                if let Some(entry) = self.entries.get(&key) {
                    self.dirty_keys.insert(key);
                    affected.push(PathBuf::from(&entry.path));
                }
            }
            cursor = cur.parent();
        }

        affected
    }

    /// Помечает все закэшированные папки указанного диска (например, `C:\`) к проверке `mtime`,
    /// если буфер `ReadDirectoryChangesW` переполнился.
    pub fn mark_drive_dirty(&mut self, drive_root: &Path) -> Vec<PathBuf> {
        let prefix = normalize_folder_key(drive_root);
        let mut affected = Vec::new();
        for (key, entry) in &self.entries {
            if key == &prefix
                || key
                    .strip_prefix(&prefix)
                    .is_some_and(|rest| rest.starts_with('\\'))
            {
                let needs_recheck = read_dir_mtime_100ns(Path::new(&entry.path))
                    .map(|m| entry.dir_mtime_100ns != 0 && m != entry.dir_mtime_100ns)
                    .unwrap_or(true);
                if needs_recheck {
                    self.dirty_keys.insert(key.clone());
                    affected.push(PathBuf::from(&entry.path));
                }
            }
        }
        affected
    }

    pub fn save_if_dirty(&mut self) -> std::io::Result<bool> {
        if !self.dirty_disk {
            return Ok(false);
        }
        self.save_to_disk()?;
        Ok(true)
    }

    pub fn save_to_disk(&mut self) -> std::io::Result<()> {
        let payload = FolderSizeCacheFile {
            version: default_version(),
            entries: self.entries.clone(),
        };
        let bytes = serde_json::to_vec(&payload).map_err(std::io::Error::other)?;
        atomic_write_bytes(&self.file_path, &bytes).map_err(std::io::Error::other)?;
        self.dirty_disk = false;
        Ok(())
    }

    fn evict_lru(&mut self) {
        if let Some(oldest_key) = self
            .entries
            .iter()
            .min_by_key(|(_, v)| v.last_accessed_unix_secs)
            .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest_key);
            self.dirty_keys.remove(&oldest_key);
        }
    }
}

pub fn extract_local_drive_root(path: &Path) -> Option<PathBuf> {
    let s = path.to_string_lossy();
    let clean = s.strip_prefix("\\\\?\\").unwrap_or(&s);
    let b = clean.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let letter = (b[0] as char).to_ascii_uppercase();
        return Some(PathBuf::from(format!("{letter}:\\")));
    }
    None
}

fn read_dir_mtime_100ns(path: &Path) -> Option<u64> {
    fs::symlink_metadata(path)
        .ok()
        .map(|meta| meta.last_write_time())
}

fn now_unix_secs() -> u64 {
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
    fn test_persistent_cache_survives_reload_without_ttl() {
        let dir = tempdir().unwrap();
        let cache_file = dir.path().join("folder_sizes.json");
        let target = dir.path().join("project");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("a.bin"), vec![1u8; 2048]).unwrap();

        {
            let mut store = FolderSizeCacheStore::load_from_path(cache_file.clone());
            store.upsert(
                &target,
                &FolderSizeResult {
                    bytes: 2048,
                    files_count: 1,
                    dirs_count: 0,
                    partial: false,
                    source: FolderSizeSource::Walk,
                },
            );
            store.save_to_disk().unwrap();
        }

        let mut reloaded = FolderSizeCacheStore::load_from_path(cache_file);
        assert_eq!(reloaded.len(), 1);
        match reloaded.lookup(&target) {
            CacheLookup::Hit(res) => {
                assert_eq!(res.bytes, 2048);
                assert_eq!(res.source, FolderSizeSource::Cache);
            }
            other => panic!("expected Hit after reload, got {other:?}"),
        }
    }

    #[test]
    fn test_mark_changed_path_only_invalidates_folder_and_ancestors() {
        let dir = tempdir().unwrap();
        let cache_file = dir.path().join("folder_sizes.json");
        let root_a = dir.path().join("alpha");
        let sub_a = root_a.join("sub");
        let root_b = dir.path().join("beta");
        fs::create_dir_all(&sub_a).unwrap();
        fs::create_dir_all(&root_b).unwrap();

        let mut store = FolderSizeCacheStore::load_from_path(cache_file);
        let dummy = FolderSizeResult {
            bytes: 100,
            files_count: 1,
            dirs_count: 0,
            partial: false,
            source: FolderSizeSource::Walk,
        };
        store.upsert(&root_a, &dummy);
        store.upsert(&sub_a, &dummy);
        store.upsert(&root_b, &dummy);

        let changed_file = sub_a.join("new.txt");
        let affected = store.mark_changed_path(&changed_file);
        let norm_affected: HashSet<String> = affected
            .iter()
            .map(|p| normalize_folder_key(p))
            .collect();

        assert!(norm_affected.contains(&normalize_folder_key(&sub_a)));
        assert!(norm_affected.contains(&normalize_folder_key(&root_a)));
        assert!(!norm_affected.contains(&normalize_folder_key(&root_b)));

        assert!(matches!(store.lookup(&sub_a), CacheLookup::Stale(r) if r.bytes == 100));
        assert!(matches!(store.lookup(&root_a), CacheLookup::Stale(r) if r.bytes == 100));
        assert!(matches!(store.lookup(&root_b), CacheLookup::Hit(_)));
    }

    #[test]
    fn test_partial_result_is_not_persisted_as_final() {
        let dir = tempdir().unwrap();
        let cache_file = dir.path().join("folder_sizes.json");
        let target = dir.path().join("huge");
        fs::create_dir_all(&target).unwrap();

        let mut store = FolderSizeCacheStore::load_from_path(cache_file);
        store.upsert(
            &target,
            &FolderSizeResult {
                bytes: 500,
                files_count: 2,
                dirs_count: 1,
                partial: true,
                source: FolderSizeSource::Walk,
            },
        );
        assert_eq!(store.len(), 0);
        assert_eq!(store.lookup(&target), CacheLookup::Miss);
    }
}
