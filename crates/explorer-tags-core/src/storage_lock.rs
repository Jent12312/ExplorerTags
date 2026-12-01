use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, HANDLE,
    WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::System::Threading::{
    CreateMutexW, ReleaseMutex, WaitForSingleObject,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Межпроцессная блокировка на основе именованного Win32-мьютекса.
/// Гарантирует последовательный доступ к файлам конфигурации между `tray`, `ui` и `shell`.
pub struct NamedMutexGuard {
    handle: HANDLE,
    held: bool,
}

impl NamedMutexGuard {
    /// Захватывает именованный мьютекс в пределах `timeout_ms`.
    /// Даже при ошибке или таймауте возвращает guard, не блокируя выполнение навечно.
    pub fn acquire(name: &str, timeout_ms: u32) -> Self {
        let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `name_w` является валидной NUL-терминированной UTF-16 строкой.
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(name_w.as_ptr())) };
        let Ok(handle) = handle else {
            return Self {
                handle: HANDLE::default(),
                held: false,
            };
        };

        if handle.is_invalid() || handle.0.is_null() {
            return Self {
                handle: HANDLE::default(),
                held: false,
            };
        }

        // SAFETY: `handle` — валидный handle мьютекса, открытый выше.
        let wait = unsafe { WaitForSingleObject(handle, timeout_ms) };
        let held = wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED;

        Self { handle, held }
    }
}

impl Drop for NamedMutexGuard {
    fn drop(&mut self) {
        if self.handle.0.is_null() {
            return;
        }
        if self.held {
            // SAFETY: `self.handle` был захвачен текущим потоком в `acquire`
            // (WAIT_OBJECT_0 или WAIT_ABANDONED), поэтому `ReleaseMutex` вызывается владельцем.
            unsafe {
                let _ = ReleaseMutex(self.handle);
            }
        }
        // SAFETY: `self.handle` валиден и закрывается ровно один раз при Drop.
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Атомарно записывает `bytes` в `path` через временный файл, `sync_all` и `MoveFileExW`.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all failed: {e}"))?;
    }

    let pid = std::process::id();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("data");
    let tmp_path = path.with_file_name(format!(".{file_name}.{pid}.{seq}.tmp"));

    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| format!("create temp file failed: {e}"))?;

        if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
            drop(file);
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("write/sync temp file failed: {e}"));
        }
    }

    let tmp_w: Vec<u16> = tmp_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dst_w: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut delay_ms = 5u64;
    loop {
        // SAFETY: `tmp_w` и `dst_w` — валидные NUL-терминированные UTF-16 пути.
        let res = unsafe {
            MoveFileExW(
                PCWSTR(tmp_w.as_ptr()),
                PCWSTR(dst_w.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };

        if res.is_ok() {
            return Ok(());
        }

        let err = std::io::Error::last_os_error();
        let code = err.raw_os_error().unwrap_or(0) as u32;
        let retryable = code == ERROR_ACCESS_DENIED.0
            || code == ERROR_SHARING_VIOLATION.0
            || code == ERROR_LOCK_VIOLATION.0;

        if !retryable || delay_ms > 80 {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("MoveFileExW failed: {err}"));
        }

        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        delay_ms *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_atomic_write_replaces_existing_file() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("config.json");

        atomic_write_bytes(&target, br#"{"v":1}"#).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), r#"{"v":1}"#);

        atomic_write_bytes(&target, br#"{"v":2,"ok":true}"#).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), r#"{"v":2,"ok":true}"#);

        // Временных файлов остаться не должно
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn test_named_mutex_acquire_and_drop() {
        let _g1 = NamedMutexGuard::acquire("Local\\ExplorerTagsUnitTestMutex", 1000);
        drop(_g1);
        let g2 = NamedMutexGuard::acquire("Local\\ExplorerTagsUnitTestMutex", 1000);
        assert!(g2.held);
    }
}
