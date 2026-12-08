use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::FilePreviewData;

const MAX_PREVIEW_CACHE_ITEMS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub path: PathBuf,
    pub mtime_secs: u64,
    pub file_len: u64,
    pub page_index: u32,
}

impl CacheKey {
    pub fn from_path(path: &Path, page_index: u32) -> Option<Self> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        let mtime_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Some(Self {
            path: path.to_path_buf(),
            mtime_secs,
            file_len: meta.len(),
            page_index,
        })
    }
}

pub struct PreviewCache {
    items: VecDeque<(CacheKey, FilePreviewData)>,
}

impl PreviewCache {
    pub fn new() -> Self {
        Self {
            items: VecDeque::with_capacity(MAX_PREVIEW_CACHE_ITEMS),
        }
    }

    pub fn get_cloned(&mut self, key: &CacheKey) -> Option<FilePreviewData> {
        let pos = self.items.iter().position(|(k, _)| k == key)?;
        let entry = self.items.remove(pos)?;
        let cloned = entry.1.clone();
        self.items.push_back(entry);
        Some(cloned)
    }

    pub fn insert(&mut self, key: CacheKey, val: FilePreviewData) {
        if let Some(pos) = self.items.iter().position(|(k, _)| k == &key) {
            self.items.remove(pos);
        }
        while self.items.len() >= MAX_PREVIEW_CACHE_ITEMS {
            self.items.pop_front();
        }
        self.items.push_back((key, val));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quick_look::make_generic_preview;

    fn dummy_preview(name: &str) -> FilePreviewData {
        make_generic_preview(
            name.to_string(),
            name.to_string(),
            "1 КБ".to_string(),
            "TEST".to_string(),
            "📄".to_string(),
            String::new(),
            "Открыть".to_string(),
        )
    }

    #[test]
    fn test_lru_eviction_and_mtime_invalidation() {
        let mut cache = PreviewCache::new();
        for i in 0..10 {
            let key = CacheKey {
                path: PathBuf::from(format!("file_{i}.txt")),
                mtime_secs: 100,
                file_len: 10,
                page_index: 0,
            };
            cache.insert(key, dummy_preview(&format!("f{i}")));
        }

        // Первые 2 должны быть вытеснены
        assert!(cache
            .get_cloned(&CacheKey {
                path: PathBuf::from("file_0.txt"),
                mtime_secs: 100,
                file_len: 10,
                page_index: 0,
            })
            .is_none());

        // Изменение mtime приводит к промаху
        assert!(cache
            .get_cloned(&CacheKey {
                path: PathBuf::from("file_9.txt"),
                mtime_secs: 101,
                file_len: 10,
                page_index: 0,
            })
            .is_none());

        // Актуальный ключ находится
        assert!(cache
            .get_cloned(&CacheKey {
                path: PathBuf::from("file_9.txt"),
                mtime_secs: 100,
                file_len: 10,
                page_index: 0,
            })
            .is_some());
    }
}
