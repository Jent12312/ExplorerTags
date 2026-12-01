use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use explorer_tags_core::{
    calculate_folder_size_walk, extract_local_drive_root, is_network_path, is_system_folder,
    normalize_folder_key, query_everything_folder_size, CacheLookup, FolderSizeCacheStore,
    FolderSizeOptions, FolderSizeResult, FolderSizeSource, IoLoadProfile, TagsStore,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED,
    FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_UPDATEITEM, SHCNF_PATHW};

const WORKER_COUNT: usize = 2;
const MAX_QUEUE_LEN: usize = 512;
const DEBOUNCE_WINDOW: Duration = Duration::from_millis(750);
const DISK_FLUSH_INTERVAL: Duration = Duration::from_secs(3);

struct QueueState {
    pending: VecDeque<PathBuf>,
    in_flight: HashSet<String>,
}

struct DirtyBatch {
    changed_paths: Vec<PathBuf>,
    overflow_drives: Vec<PathBuf>,
    last_event_at: Option<Instant>,
}

/// Потокобезопасный сервис размеров папок с постоянным кэшем на диске (`folder_sizes.json`),
/// пулом фоновых воркеров без обрыва больших папок и точечным `ReadDirectoryChangesW` наблюдателем.
pub struct FolderSizeService {
    store: Arc<Mutex<FolderSizeCacheStore>>,
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    options: Arc<Mutex<FolderSizeOptions>>,
    dirty_batch: Arc<(Mutex<DirtyBatch>, Condvar)>,
    watched_drives: Arc<Mutex<HashSet<String>>>,
    app_data_norm: String,
    stop_flag: AtomicBool,
    self_weak: OnceLock<Weak<Self>>,
}

impl FolderSizeService {
    pub fn new(mut options: FolderSizeOptions) -> Arc<Self> {
        // В фоновых потоках считаем большие папки полностью (0 = без жёсткого таймаута)
        options.time_budget_ms = 0;

        let store = FolderSizeCacheStore::load_default();
        let initial_roots = store.cached_drive_roots();
        let app_data_norm = normalize_folder_key(&TagsStore::app_data_dir());

        let service = Arc::new(Self {
            store: Arc::new(Mutex::new(store)),
            queue: Arc::new((
                Mutex::new(QueueState {
                    pending: VecDeque::new(),
                    in_flight: HashSet::new(),
                }),
                Condvar::new(),
            )),
            options: Arc::new(Mutex::new(options)),
            dirty_batch: Arc::new((
                Mutex::new(DirtyBatch {
                    changed_paths: Vec::new(),
                    overflow_drives: Vec::new(),
                    last_event_at: None,
                }),
                Condvar::new(),
            )),
            watched_drives: Arc::new(Mutex::new(HashSet::new())),
            app_data_norm,
            stop_flag: AtomicBool::new(false),
            self_weak: OnceLock::new(),
        });
        let _ = service.self_weak.set(Arc::downgrade(&service));

        for idx in 0..WORKER_COUNT {
            let svc = Arc::clone(&service);
            std::thread::Builder::new()
                .name(format!("ExplorerTags-SizeWorker-{idx}"))
                .spawn(move || svc.worker_loop(idx))
                .ok();
        }

        {
            let svc = Arc::clone(&service);
            std::thread::Builder::new()
                .name("ExplorerTags-SizeDebounce".to_string())
                .spawn(move || svc.debounce_loop())
                .ok();
        }

        {
            let svc = Arc::clone(&service);
            std::thread::Builder::new()
                .name("ExplorerTags-SizePersist".to_string())
                .spawn(move || svc.persist_loop())
                .ok();
        }

        for root in initial_roots {
            service.ensure_drive_watched(&root);
        }

        service
    }

    pub fn update_options(&self, mut new_opts: FolderSizeOptions) {
        new_opts.time_budget_ms = 0;
        if let Ok(mut lock) = self.options.lock() {
            *lock = new_opts;
        }
        let (_, cvar) = &*self.queue;
        cvar.notify_all();
    }

    pub fn clear_cache(&self) {
        if let Ok(mut lock) = self.store.lock() {
            lock.clear();
            let _ = lock.save_to_disk();
        }
    }

    pub fn flush_to_disk(&self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Ok(mut lock) = self.store.lock() {
            let _ = lock.save_if_dirty();
        }
    }

    pub fn stats(&self) -> (usize, usize) {
        let count = self.store.lock().map(|s| s.len()).unwrap_or(0);
        let watches = self.watched_drives.lock().map(|w| w.len()).unwrap_or(0);
        (count, watches)
    }

    /// Синхронный неблокирующий запрос для брокера Named Pipe:
    /// 1. Проверяет постоянный кэш (+ быстрая сверка `dir_mtime` без обхода подпапок).
    /// 2. На промахе/устаревании опрашивает Everything IPC (`<1 мс`).
    /// 3. Иначе ставит только нужную папку в фон (`pending: true`) и подписывает диск на `ReadDirectoryChangesW`.
    pub fn query_for_broker(&self, path: &Path, allow_walk: bool) -> (Option<FolderSizeResult>, bool) {
        let opts = self.options.lock().map(|o| o.clone()).unwrap_or_default();
        if opts.skip_network && is_network_path(path) {
            return (None, false);
        }
        if opts.skip_system && is_system_folder(path) {
            return (None, false);
        }

        self.ensure_drive_watched(path);

        let key = normalize_folder_key(path);
        if let Ok(mut store) = self.store.lock() {
            if let CacheLookup::Hit(res) = store.lookup(path) {
                return (Some(res), false);
            }
        }

        if let Some(bytes) = query_everything_folder_size(path) {
            let res = FolderSizeResult {
                bytes,
                files_count: 0,
                dirs_count: 0,
                partial: false,
                source: FolderSizeSource::Everything,
            };
            if let Ok(mut store) = self.store.lock() {
                store.upsert(path, &res);
            }
            return (Some(res), false);
        }

        if allow_walk {
            let res = calculate_folder_size_walk(path, &opts);
            if let Ok(mut store) = self.store.lock() {
                store.upsert(path, &res);
            }
            return (Some(res), false);
        }

        self.enqueue(path.to_path_buf(), key);
        (None, true)
    }

    /// Прямой запрос с вычислением (для QuickLook и UI трея).
    pub fn get_or_compute(&self, path: &Path) -> FolderSizeResult {
        let (existing, _) = self.query_for_broker(path, true);
        existing.unwrap_or(FolderSizeResult {
            bytes: 0,
            files_count: 0,
            dirs_count: 0,
            partial: false,
            source: FolderSizeSource::Walk,
        })
    }

    fn enqueue(&self, path: PathBuf, key: String) {
        let (lock, cvar) = &*self.queue;
        let mut st = lock.lock().unwrap();
        if st.in_flight.contains(&key) {
            return;
        }
        if st.pending.len() >= MAX_QUEUE_LEN {
            return;
        }
        st.in_flight.insert(key);
        st.pending.push_back(path);
        cvar.notify_one();
    }

    fn worker_loop(&self, worker_idx: usize) {
        while !self.stop_flag.load(Ordering::Relaxed) {
            let path = {
                let (lock, cvar) = &*self.queue;
                let mut st = lock.lock().unwrap();
                loop {
                    if self.stop_flag.load(Ordering::Relaxed) {
                        return;
                    }
                    let allow_worker = worker_idx == 0
                        || self
                            .options
                            .lock()
                            .map(|o| o.io_load == IoLoadProfile::High)
                            .unwrap_or(false);
                    if allow_worker && !st.pending.is_empty() {
                        break st.pending.pop_front();
                    }
                    st = cvar.wait(st).unwrap();
                }
            };
            let Some(path) = path else {
                continue;
            };

            let key = normalize_folder_key(&path);
            let opts = self.options.lock().map(|o| o.clone()).unwrap_or_default();
            let res = if let Some(bytes) = query_everything_folder_size(&path) {
                FolderSizeResult {
                    bytes,
                    files_count: 0,
                    dirs_count: 0,
                    partial: false,
                    source: FolderSizeSource::Everything,
                }
            } else {
                calculate_folder_size_walk(&path, &opts)
            };

            if let Ok(mut store) = self.store.lock() {
                store.upsert(&path, &res);
            }

            {
                let (lock, _) = &*self.queue;
                lock.lock().unwrap().in_flight.remove(&key);
            }

            notify_explorer_item_updated(&path);
        }
    }

    fn persist_loop(&self) {
        while !self.stop_flag.load(Ordering::Relaxed) {
            std::thread::sleep(DISK_FLUSH_INTERVAL);
            if let Ok(mut store) = self.store.lock() {
                if store.is_dirty_disk() {
                    let _ = store.save_if_dirty();
                }
            }
        }
    }

    fn debounce_loop(&self) {
        let (lock, cvar) = &*self.dirty_batch;
        while !self.stop_flag.load(Ordering::Relaxed) {
            let (changed, overflows) = {
                let mut batch = lock.lock().unwrap();
                loop {
                    if self.stop_flag.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Some(last) = batch.last_event_at {
                        let elapsed = last.elapsed();
                        if elapsed >= DEBOUNCE_WINDOW {
                            let c = std::mem::take(&mut batch.changed_paths);
                            let o = std::mem::take(&mut batch.overflow_drives);
                            batch.last_event_at = None;
                            break (c, o);
                        }
                        let wait = DEBOUNCE_WINDOW - elapsed;
                        let (g, _) = cvar.wait_timeout(batch, wait).unwrap();
                        batch = g;
                    } else {
                        batch = cvar.wait(batch).unwrap();
                    }
                }
            };

            let mut to_recompute: Vec<PathBuf> = Vec::new();
            let mut seen_keys: HashSet<String> = HashSet::new();

            if let Ok(mut store) = self.store.lock() {
                for drive in overflows {
                    for p in store.mark_drive_dirty(&drive) {
                        let k = normalize_folder_key(&p);
                        if seen_keys.insert(k) {
                            to_recompute.push(p);
                        }
                    }
                }

                for path in changed {
                    for p in store.mark_changed_path(&path) {
                        let k = normalize_folder_key(&p);
                        if seen_keys.insert(k) {
                            to_recompute.push(p);
                        }
                    }
                }
            }

            for dir_path in to_recompute {
                let k = normalize_folder_key(&dir_path);
                self.enqueue(dir_path, k);
            }
        }
    }

    fn record_fs_event(&self, full_path: PathBuf) {
        let norm = normalize_folder_key(&full_path);
        if norm.is_empty() || self.should_ignore_path(&norm) {
            return;
        }
        let (lock, cvar) = &*self.dirty_batch;
        if let Ok(mut batch) = lock.lock() {
            if batch.changed_paths.len() < 4096 {
                batch.changed_paths.push(full_path);
            }
            batch.last_event_at = Some(Instant::now());
            cvar.notify_one();
        }
    }

    fn record_overflow(&self, drive_root: PathBuf) {
        let (lock, cvar) = &*self.dirty_batch;
        if let Ok(mut batch) = lock.lock() {
            if !batch.overflow_drives.contains(&drive_root) {
                batch.overflow_drives.push(drive_root);
            }
            batch.last_event_at = Some(Instant::now());
            cvar.notify_one();
        }
    }

    fn should_ignore_path(&self, norm: &str) -> bool {
        if !self.app_data_norm.is_empty()
            && (norm == self.app_data_norm
                || norm
                    .strip_prefix(&self.app_data_norm)
                    .is_some_and(|rest| rest.starts_with('\\')))
        {
            return true;
        }
        norm.ends_with(".tmp")
            || norm.contains("\\$recycle.bin")
            || norm.contains("\\system volume information")
    }

    fn ensure_drive_watched(&self, path: &Path) {
        let Some(root) = extract_local_drive_root(path) else {
            return;
        };
        if is_network_path(&root) {
            return;
        }
        let Some(svc) = self.self_weak.get().and_then(|w| w.upgrade()) else {
            return;
        };
        let key = normalize_folder_key(&root);
        let should_spawn = {
            let Ok(mut set) = self.watched_drives.lock() else {
                return;
            };
            set.insert(key)
        };
        if !should_spawn {
            return;
        }

        let drive_label = root.to_string_lossy().chars().next().unwrap_or('C');
        std::thread::Builder::new()
            .name(format!("ExplorerTags-FsWatch-{drive_label}"))
            .spawn(move || svc.watch_drive_loop(root))
            .ok();
    }

    fn watch_drive_loop(&self, drive_root: PathBuf) {
        let root_w: Vec<u16> = drive_root
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let dir_handle = unsafe {
            CreateFileW(
                PCWSTR(root_w.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                HANDLE::default(),
            )
        };

        let Ok(handle) = dir_handle else {
            return;
        };
        if handle == INVALID_HANDLE_VALUE || handle.0.is_null() {
            return;
        }

        let mut buffer = vec![0u32; 16 * 1024]; // 64 КБ выровнен на 4 байта
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE;

        while !self.stop_flag.load(Ordering::Relaxed) {
            let mut bytes_returned = 0u32;
            let ok = unsafe {
                ReadDirectoryChangesW(
                    handle,
                    buffer.as_mut_ptr() as _,
                    (buffer.len() * std::mem::size_of::<u32>()) as u32,
                    true,
                    filter,
                    Some(&mut bytes_returned),
                    None,
                    None,
                )
            };

            if ok.is_err() {
                break;
            }

            if bytes_returned == 0 {
                self.record_overflow(drive_root.clone());
                continue;
            }

            let raw_bytes = buffer.as_ptr() as *const u8;
            let mut offset = 0usize;
            while offset < bytes_returned as usize {
                let info = unsafe { &*(raw_bytes.add(offset) as *const FILE_NOTIFY_INFORMATION) };
                let name_chars = (info.FileNameLength as usize) / std::mem::size_of::<u16>();
                if name_chars > 0 {
                    let name_slice =
                        unsafe { std::slice::from_raw_parts(info.FileName.as_ptr(), name_chars) };
                    let rel = String::from_utf16_lossy(name_slice);
                    match info.Action {
                        FILE_ACTION_ADDED
                        | FILE_ACTION_REMOVED
                        | FILE_ACTION_MODIFIED
                        | FILE_ACTION_RENAMED_OLD_NAME
                        | FILE_ACTION_RENAMED_NEW_NAME => {
                            let full = drive_root.join(&rel);
                            self.record_fs_event(full);
                        }
                        _ => {}
                    }
                }
                if info.NextEntryOffset == 0 {
                    break;
                }
                offset += info.NextEntryOffset as usize;
            }
        }

        unsafe {
            let _ = CloseHandle(handle);
        }
    }
}

fn notify_explorer_item_updated(path: &Path) {
    let path_w: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEITEM,
            SHCNF_PATHW,
            Some(path_w.as_ptr() as _),
            None,
        );
    }
}
