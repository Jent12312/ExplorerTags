use crate::storage_lock::{atomic_write_bytes, NamedMutexGuard};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_TAGS: &[&str] = &["🔥 Срочно", "⭐ Важно", "📦 Архив"];
const TAGS_MUTEX_NAME: &str = "Local\\ExplorerTagsTagsMutex";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TagItem {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_hex: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum RawTagEntry {
    Plain(String),
    Rich(TagItem),
}

#[derive(Debug, Clone, Deserialize)]
struct RawTagsConfig {
    tags: Vec<RawTagEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TagsConfig {
    pub tags: Vec<TagItem>,
}

impl Default for TagsConfig {
    fn default() -> Self {
        Self {
            tags: DEFAULT_TAGS
                .iter()
                .map(|&s| TagItem {
                    name: s.to_string(),
                    color_hex: None,
                })
                .collect(),
        }
    }
}

pub struct TagsStore {
    config_path: PathBuf,
    pub config: TagsConfig,
    cached_names: Vec<String>,
}

impl TagsStore {
    /// Получить стандартный путь к директории конфигурации (`%APPDATA%\ExplorerTags`).
    pub fn app_data_dir() -> PathBuf {
        if let Ok(app_data) = std::env::var("APPDATA") {
            PathBuf::from(app_data).join("ExplorerTags")
        } else {
            PathBuf::from(".").join("ExplorerTags")
        }
    }

    fn sync_cache(&mut self) {
        self.cached_names = self.config.tags.iter().map(|t| t.name.clone()).collect();
    }

    fn parse_config(content: &str) -> Option<TagsConfig> {
        let raw: RawTagsConfig = serde_json::from_str(content).ok()?;
        let mut items = Vec::new();
        for entry in raw.tags {
            let item = match entry {
                RawTagEntry::Plain(s) => TagItem {
                    name: s.trim().to_string(),
                    color_hex: None,
                },
                RawTagEntry::Rich(mut r) => {
                    r.name = r.name.trim().to_string();
                    r
                }
            };
            if !item.name.is_empty() && !items.iter().any(|x: &TagItem| x.name == item.name) {
                items.push(item);
            }
        }
        Some(TagsConfig { tags: items })
    }

    /// Загружает хранилище тегов с поддержкой миграции из legacy-строк и `database.db`.
    pub fn load() -> Self {
        let app_dir = Self::app_data_dir();
        fs::create_dir_all(&app_dir).ok();
        let config_path = app_dir.join("tags.json");

        {
            let _guard = NamedMutexGuard::acquire(TAGS_MUTEX_NAME, 3000);
            if config_path.is_file() {
                if let Ok(content) = fs::read_to_string(&config_path) {
                    if let Some(config) = Self::parse_config(&content) {
                        let cached_names = config.tags.iter().map(|t| t.name.clone()).collect();
                        return Self {
                            config_path,
                            config,
                            cached_names,
                        };
                    }
                }
            }
        }

        let db_path = app_dir.join("database.db");
        let migrated_tags = if db_path.is_file() {
            Self::try_migrate_from_sqlite(&db_path)
        } else {
            None
        };

        let config = if let Some(names) = migrated_tags {
            TagsConfig {
                tags: names
                    .into_iter()
                    .map(|name| TagItem {
                        name,
                        color_hex: None,
                    })
                    .collect(),
            }
        } else {
            TagsConfig::default()
        };

        let cached_names = config.tags.iter().map(|t| t.name.clone()).collect();
        let store = Self {
            config_path,
            config,
            cached_names,
        };
        store.save().ok();
        store
    }

    pub fn load_from_path(config_path: PathBuf) -> Self {
        let _guard = NamedMutexGuard::acquire(TAGS_MUTEX_NAME, 3000);
        if config_path.is_file() {
            if let Ok(content) = fs::read_to_string(&config_path) {
                if let Some(config) = Self::parse_config(&content) {
                    let cached_names = config.tags.iter().map(|t| t.name.clone()).collect();
                    return Self {
                        config_path,
                        config,
                        cached_names,
                    };
                }
            }
        }

        let config = TagsConfig::default();
        let cached_names = config.tags.iter().map(|t| t.name.clone()).collect();
        Self {
            config_path,
            config,
            cached_names,
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let _guard = NamedMutexGuard::acquire(TAGS_MUTEX_NAME, 5000);
        let json = serde_json::to_string_pretty(&self.config).map_err(|e| e.to_string())?;
        atomic_write_bytes(&self.config_path, json.as_bytes())
    }

    pub fn add_tag(&mut self, tag: &str) -> bool {
        self.add_tag_with_color(tag, None)
    }

    pub fn add_tag_with_color(&mut self, tag: &str, color_hex: Option<String>) -> bool {
        let trimmed = tag.trim();
        if trimmed.is_empty() || self.config.tags.iter().any(|t| t.name == trimmed) {
            return false;
        }
        self.config.tags.push(TagItem {
            name: trimmed.to_string(),
            color_hex,
        });
        self.sync_cache();
        self.save().ok();
        true
    }

    pub fn set_tag_color(&mut self, tag: &str, color_hex: Option<String>) -> bool {
        if let Some(item) = self.config.tags.iter_mut().find(|t| t.name == tag) {
            item.color_hex = color_hex;
            self.save().ok();
            true
        } else {
            false
        }
    }

    pub fn remove_tag(&mut self, tag: &str) -> bool {
        let initial_len = self.config.tags.len();
        self.config.tags.retain(|t| t.name != tag);
        if self.config.tags.len() != initial_len {
            self.sync_cache();
            self.save().ok();
            true
        } else {
            false
        }
    }

    pub fn tags(&self) -> &[String] {
        &self.cached_names
    }

    pub fn items(&self) -> &[TagItem] {
        &self.config.tags
    }

    pub fn color_for(&self, tag_name: &str) -> Option<&str> {
        self.config
            .tags
            .iter()
            .find(|t| t.name == tag_name)
            .and_then(|t| t.color_hex.as_deref())
    }

    fn try_migrate_from_sqlite(db_path: &Path) -> Option<Vec<String>> {
        let conn = rusqlite::Connection::open_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
        )
        .ok()?;

        let mut stmt = conn
            .prepare("SELECT name FROM custom_tags ORDER BY id ASC")
            .ok()?;
        let tag_iter = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .ok()?;

        let mut tags = Vec::new();
        for tag in tag_iter.flatten() {
            let trimmed = tag.trim().to_string();
            if !trimmed.is_empty() && !tags.contains(&trimmed) {
                tags.push(trimmed);
            }
        }

        if tags.is_empty() {
            None
        } else {
            Some(tags)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_tags_store_crud() {
        let dir = tempdir().unwrap();
        let config_path = dir.path().join("tags.json");

        let mut store = TagsStore::load_from_path(config_path.clone());
        assert_eq!(store.tags(), DEFAULT_TAGS);

        // Add with optional color
        assert!(store.add_tag_with_color("🚀 В работе", Some("3B82F6".to_string())));
        assert!(!store.add_tag("🚀 В работе")); // duplicate rejected
        assert_eq!(store.tags().last().map(|s| s.as_str()), Some("🚀 В работе"));
        assert_eq!(store.color_for("🚀 В работе"), Some("3B82F6"));

        // Save & reload
        let reloaded = TagsStore::load_from_path(config_path);
        assert_eq!(reloaded.tags(), store.tags());
        assert_eq!(reloaded.color_for("🚀 В работе"), Some("3B82F6"));

        // Remove
        assert!(store.remove_tag("🚀 В работе"));
        assert!(!store.tags().contains(&"🚀 В работе".to_string()));
    }

    #[test]
    fn test_tags_store_legacy_string_array_migration() {
        let dir = tempdir().unwrap();
        let config_path = dir.path().join("tags.json");
        fs::write(
            &config_path,
            r#"{"tags": ["🔥 Срочно", "⭐ Важно"]}"#,
        )
        .unwrap();

        let store = TagsStore::load_from_path(config_path);
        assert_eq!(store.tags(), &["🔥 Срочно", "⭐ Важно"]);
        assert_eq!(store.color_for("🔥 Срочно"), None);
    }

    #[test]
    fn test_migrate_from_sqlite() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.db");

        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute(
                "CREATE TABLE custom_tags (id INTEGER PRIMARY KEY, name TEXT UNIQUE);",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO custom_tags (name) VALUES ('Тег 1'), ('Тег 2');",
                [],
            )
            .unwrap();
        }

        let migrated = TagsStore::try_migrate_from_sqlite(&db_path).unwrap();
        assert_eq!(migrated, vec!["Тег 1", "Тег 2"]);
    }
}
