use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use explorer_tags_core::{
    calculate_folder_size_walk_with_subfolders, extract_local_drive_root, is_network_path,
    is_system_folder, normalize_folder_key, query_everything_folder_size, CacheLookup,
    FolderSizeCacheStore, FolderSizeOptions, FolderSizeResult, FolderSizeSource, IoLoadProfile,
    TagsStore,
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

const DEEP_WORKER_COUNT: usize = 2;
const MAX_FAST_QUEUE_LEN: usize = 256;
const MAX_DEEP_QUEUE_LEN: usize = 128;
const FAST_PASS_ENTRY_BUDGET: u64 = 3_000;
const FAST_PASS_TIME_BUDGET_MS: u64 = 250;
const DEBOUNCE_WINDOW: Duration = Duration::from_millis(1000);
const DISK_FLUSH_INTERVAL: Duration = Duration::from_secs(15);
const ACTIVE_VIEW_WINDOW: Duration = Duration::from_secs(15);
const SMALL_REFRESH_COOLDOWN: Duration = Duration::from_secs(10);
const LARGE_REFRESH_COOLDOWN: Duration = Duration::from_secs(120);
const LARGE_FOLDER_FILES_THRESHOLD: u64 = 20_000;

struct FastQueueState {
    pending: VecDeque<PathBuf>,
    in_flight: HashSet<String>,
}

struct DeepQueueState {
    pending: VecDeque<PathBuf>,
    in_flight: HashSet<String>,
}

struct DirtyBatch {
    changed_paths: Vec<PathBuf>,
    overflow_drives: Vec<PathBuf>,
    last_event_at: Option<Instant>,
}

/// Потокобезопасный сервис размеров папок:
/// - постоянный дисковый кэш (`folder_sizes.json`) + bottom-up кэширование подпапок за 1 проход;
/// - двухконтурный приоритетный планировщик (Fast Lane 250мс / 3000 записей + Deep Lane LIFO);
/// - ленивая инвалидация от `ReadDirectoryChangesW` без фоновых штормов пересчёта чужих каталогов;
/// - мгновенное переключение профиля нагрузки `IoLoadProfile` прямо во время обхода.
pub struct FolderSizeService {
    store: Arc<Mutex<FolderSizeCacheStore>>,
    fast_queue: Arc<(Mutex<FastQueueState>, Condvar)>,
    deep_queue: Arc<(Mutex<DeepQueueState>, Condvar)>,
    options: Arc<Mutex<FolderSizeOptions>>,
    live_io_load: Arc<AtomicU8>,
    recently_viewed: Arc<Mutex<HashMap<String, Instant>>>,
    last_refreshed: Arc<Mutex<HashMap<String, Instant>>>,
    dirty_batch: Arc<(Mutex<DirtyBatch>, Condvar)>,
    watched_drives: Arc<Mutex<HashSet<String>>>,
    app_data_norm: String,
    stop_flag: AtomicBool,
    self_weak: OnceLock<Weak<Self>>,
}

impl FolderSizeService {
    pub fn new(mut options: FolderSizeOptions) -> Arc<Self> {
        options.time_budget_ms = 0;
        let initial_load = options.io_load.as_u8();

        let store = FolderSizeCacheStore::load_default();
        let initial_roots = store.cached_drive_roots();
        let app_data_norm = normalize_folder_key(&TagsStore::app_data_dir());

        let service = Arc::new(Self {
            store: Arc::new(Mutex::new(store)),
            fast_queue: Arc::new((
                Mutex::new(FastQueueState {
                    pending: VecDeque::new(),
                    in_flight: HashSet::new(),
                }),
                Condvar::new(),
            )),
            deep_queue: Arc::new((
                Mutex::new(DeepQueueState {
                    pending: VecDeque::new(),
                    in_flight: HashSet::new(),
                }),
                Condvar::new(),
            )),
            options: Arc::new(Mutex::new(options)),
            live_io_load: Arc::new(AtomicU8::new(initial_load)),
            recently_viewed: Arc::new(Mutex::new(HashMap::new())),
            last_refreshed: Arc::new(Mutex::new(HashMap::new())),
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

        // 1. Выделенный быстрый поток (Fast Lane): мгновенно считает небольшие/средние папки
        // в текущем окне Проводника, никогда не застревая на гигантских деревьях.
        {
            let svc = Arc::clone(&service);
            std::thread::Builder::new()
                .name("ExplorerTags-SizeFast".to_string())
                .spawn(move || svc.fast_worker_loop())
                .ok();
        }

        // 2. Потоки глубокого обхода (Deep Lane): доводят до конца крупные каталоги (LIFO)
        // и попутно кэшируют все их подпапки (bottom-up).
        for idx in 0..DEEP_WORKER_COUNT {
            let svc = Arc::clone(&service);
            std::thread::Builder::new()
                .name(format!("ExplorerTags-SizeDeep-{idx}"))
                .spawn(move || svc.deep_worker_loop(idx))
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
        let load_u8 = new_opts.io_load.as_u8();
        self.live_io_load.store(load_u8, Ordering::Relaxed);
        if let Ok(mut lock) = self.options.lock() {
            *lock = new_opts;
        }
        self.fast_queue.1.notify_all();
        self.deep_queue.1.notify_all();
    }

    pub fn clear_cache(&self) {
        if let Ok(mut lock) = self.store.lock() {
            lock.clear();
            let _ = lock.save_to_disk();
        }
        if let Ok(mut viewed) = self.recently_viewed.lock() {
            viewed.clear();
        }
        if let Ok(mut refreshed) = self.last_refreshed.lock() {
            refreshed.clear();
        }
    }

    pub fn flush_to_disk(&self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        self.fast_queue.1.notify_all();
        self.deep_queue.1.notify_all();
        self.dirty_batch.1.notify_all();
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
    /// 1. Проверяет постоянный кэш (`Hit` -> мгновенный возврат, `Stale` -> возврат прошлого размера + фоновое обновление).
    /// 2. На промахе опрашивает Everything IPC (`<1 мс`).
    /// 3. Иначе ставит папку в НАЧАЛО быстрой очереди (`Fast Lane LIFO`), чтобы текущее окно Проводника считалось первым.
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
        self.mark_viewed(&key);

        let stale_fallback = if let Ok(mut store) = self.store.lock() {
            match store.lookup(path) {
                CacheLookup::Hit(res) => return (Some(res), false),
                CacheLookup::Stale(old_res) => Some(old_res),
                CacheLookup::Miss => None,
            }
        } else {
            None
        };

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
            self.mark_refreshed(&key);
            return (Some(res), false);
        }

        if allow_walk {
            let outcome = calculate_folder_size_walk_with_subfolders(
                path,
                &opts,
                Some(&self.live_io_load),
                Some(&self.stop_flag),
                None,
                2,
            );
            if let Ok(mut store) = self.store.lock() {
                store.upsert_batch(&outcome.subfolders);
                store.upsert(path, &outcome.root);
            }
            self.mark_refreshed(&key);
            return (Some(outcome.root), false);
        }

        // Если запись устарела, но недавно уже пересчитывалась (cooldown для очень больших папок),
        // показываем сохранённый размер без немедленного повторного шторма.
        if let Some(old_res) = stale_fallback {
            if self.can_refresh_now(&key, old_res.files_count) {
                self.enqueue_fast_front(path.to_path_buf(), key);
                return (Some(old_res), true);
            }
            return (Some(old_res), false);
        }

        self.enqueue_fast_front(path.to_path_buf(), key);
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

    fn mark_viewed(&self, key: &str) {
        if let Ok(mut map) = self.recently_viewed.lock() {
            if map.len() > 1024 {
                let cutoff = Instant::now() - ACTIVE_VIEW_WINDOW;
                map.retain(|_, ts| *ts >= cutoff);
            }
            map.insert(key.to_string(), Instant::now());
        }
    }

    fn is_recently_viewed(&self, key: &str) -> bool {
        self.recently_viewed
            .lock()
            .ok()
            .and_then(|map| map.get(key).copied())
            .is_some_and(|ts| ts.elapsed() <= ACTIVE_VIEW_WINDOW)
    }

    fn mark_refreshed(&self, key: &str) {
        if let Ok(mut map) = self.last_refreshed.lock() {
            if map.len() > 2048 {
                let cutoff = Instant::now() - LARGE_REFRESH_COOLDOWN;
                map.retain(|_, ts| *ts >= cutoff);
            }
            map.insert(key.to_string(), Instant::now());
        }
    }

    fn can_refresh_now(&self, key: &str, known_files_count: u64) -> bool {
        let cooldown = if known_files_count >= LARGE_FOLDER_FILES_THRESHOLD {
            LARGE_REFRESH_COOLDOWN
        } else {
            SMALL_REFRESH_COOLDOWN
        };
        self.last_refreshed
            .lock()
            .ok()
            .and_then(|map| map.get(key).copied())
            .map(|ts| ts.elapsed() >= cooldown)
            .unwrap_or(true)
    }

    fn enqueue_fast_front(&self, path: PathBuf, key: String) {
        // Если уже считается в Deep Lane, не дублируем в Fast Lane
        if let Ok(deep) = self.deep_queue.0.lock() {
            if deep.in_flight.contains(&key) {
                return;
            }
        }

        let (lock, cvar) = &*self.fast_queue;
        let mut st = lock.lock().unwrap();
        if st.in_flight.contains(&key) {
            return;
        }
        while st.pending.len() >= MAX_FAST_QUEUE_LEN {
            if let Some(evicted) = st.pending.pop_back() {
                st.in_flight.remove(&normalize_folder_key(&evicted));
            }
        }
        st.in_flight.insert(key);
        st.pending.push_front(path);
        cvar.notify_one();
    }

    fn enqueue_deep_front(&self, path: PathBuf, key: String) {
        let (lock, cvar) = &*self.deep_queue;
        let mut st = lock.lock().unwrap();
        if st.in_flight.contains(&key) {
            return;
        }
        while st.pending.len() >= MAX_DEEP_QUEUE_LEN {
            if let Some(evicted) = st.pending.pop_back() {
                st.in_flight.remove(&normalize_folder_key(&evicted));
            }
        }
        st.in_flight.insert(key);
        st.pending.push_front(path);
        cvar.notify_all();
    }

    fn fast_worker_loop(&self) {
        while !self.stop_flag.load(Ordering::Relaxed) {
            let path = {
                let (lock, cvar) = &*self.fast_queue;
                let mut st = lock.lock().unwrap();
                loop {
                    if self.stop_flag.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Some(p) = st.pending.pop_front() {
                        break Some(p);
                    }
                    st = cvar.wait(st).unwrap();
                }
            };
            let Some(path) = path else {
                continue;
            };
            let key = normalize_folder_key(&path);

            // Если за время ожидания родительский проход уже положил свежий кэш для этой папки — пропускаем!
            let already_fresh = self
                .store
                .lock()
                .map(|mut s| matches!(s.lookup(&path), CacheLookup::Hit(_)))
                .unwrap_or(false);
            if already_fresh {
                let mut st = self.fast_queue.0.lock().unwrap();
                st.in_flight.remove(&key);
                continue;
            }

            let mut opts = self.options.lock().map(|o| o.clone()).unwrap_or_default();
            opts.time_budget_ms = FAST_PASS_TIME_BUDGET_MS;

            let outcome = if let Some(bytes) = query_everything_folder_size(&path) {
                explorer_tags_core::FolderWalkOutcome {
                    root: FolderSizeResult {
                        bytes,
                        files_count: 0,
                        dirs_count: 0,
                        partial: false,
                        source: FolderSizeSource::Everything,
                    },
                    subfolders: Vec::new(),
                }
            } else {
                // В Fast Lane не спим искусственно на первых 3000 записях (250 мс макс),
                // чтобы мелкие и средние папки в текущем окне Проводника появлялись мгновенно!
                let mut fast_opts = opts.clone();
                fast_opts.io_load = IoLoadProfile::High;
                calculate_folder_size_walk_with_subfolders(
                    &path,
                    &fast_opts,
                    None,
                    Some(&self.stop_flag),
                    Some(FAST_PASS_ENTRY_BUDGET),
                    2,
                )
            };

            let mut updated_paths: Vec<PathBuf> = Vec::new();
            if let Ok(mut store) = self.store.lock() {
                if !outcome.subfolders.is_empty() {
                    store.upsert_batch(&outcome.subfolders);
                    for (sub_p, _) in &outcome.subfolders {
                        updated_paths.push(sub_p.clone());
                    }
                }
                if !outcome.root.partial {
                    store.upsert(&path, &outcome.root);
                    updated_paths.push(path.clone());
                }
            }

            {
                let mut st = self.fast_queue.0.lock().unwrap();
                st.in_flight.remove(&key);
            }

            if outcome.root.partial {
                // Крупная папка (>3000 записей или >250мс) уходит в Deep Lane, не тормозя соседей!
                self.enqueue_deep_front(path, key);
            } else {
                self.mark_refreshed(&key);
            }

            for p in updated_paths {
                notify_explorer_item_updated(&p);
            }
        }
    }

    fn deep_worker_loop(&self, worker_idx: usize) {
        while !self.stop_flag.load(Ordering::Relaxed) {
            let path = {
                let (lock, cvar) = &*self.deep_queue;
                let mut st = lock.lock().unwrap();
                loop {
                    if self.stop_flag.load(Ordering::Relaxed) {
                        return;
                    }
                    let current_load = IoLoadProfile::from_u8(self.live_io_load.load(Ordering::Relaxed));
                    let allow_worker = worker_idx == 0 || current_load == IoLoadProfile::High;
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

            let already_fresh = self
                .store
                .lock()
                .map(|mut s| matches!(s.lookup(&path), CacheLookup::Hit(_)))
                .unwrap_or(false);
            if already_fresh {
                let mut st = self.deep_queue.0.lock().unwrap();
                st.in_flight.remove(&key);
                continue;
            }

            let mut opts = self.options.lock().map(|o| o.clone()).unwrap_or_default();
            opts.time_budget_ms = 0;

            let outcome = if let Some(bytes) = query_everything_folder_size(&path) {
                explorer_tags_core::FolderWalkOutcome {
                    root: FolderSizeResult {
                        bytes,
                        files_count: 0,
                        dirs_count: 0,
                        partial: false,
                        source: FolderSizeSource::Everything,
                    },
                    subfolders: Vec::new(),
                }
            } else {
                calculate_folder_size_walk_with_subfolders(
                    &path,
                    &opts,
                    Some(&self.live_io_load),
                    Some(&self.stop_flag),
                    None,
                    3,
                )
            };

            if let Ok(mut store) = self.store.lock() {
                if !outcome.subfolders.is_empty() {
                    store.upsert_batch(&outcome.subfolders);
                }
                if !outcome.root.partial {
                    store.upsert(&path, &outcome.root);
                }
            }

            {
                let mut st = self.deep_queue.0.lock().unwrap();
                st.in_flight.remove(&key);
            }

            if !outcome.root.partial {
                self.mark_refreshed(&key);
                notify_explorer_item_updated(&path);
            }
        }
    }

    fn persist_loop(&self) {
        while !self.stop_flag.load(Ordering::Relaxed) {
            std::thread::sleep(DISK_FLUSH_INTERVAL);
            if self.stop_flag.load(Ordering::Relaxed) {
                break;
            }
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

            // ЛЕНИВАЯ ИНВАЛИДАЦИЯ:
            // Помечаем затронутые папки и их предков как `dirty` только в памяти (0 дискового I/O!).
            // В очередь пересчёта ставим ТОЛЬКО те папки, на которые пользователь реально смотрит прямо сейчас
            // (запрашивались Проводником за последние 15 секунд) с учётом cooldown.
            // Фоновые записи в C:\Users, AppData, .gemini, Telegram и т.п. больше никогда не вызывают
            // шторм повторного обхода миллионов файлов.
            let mut active_to_refresh: Vec<(PathBuf, String)> = Vec::new();
            let mut seen_keys: HashSet<String> = HashSet::new();

            if let Ok(mut store) = self.store.lock() {
                for drive in overflows {
                    let _ = store.mark_drive_dirty(&drive);
                }

                for path in changed {
                    for p in store.mark_changed_path(&path) {
                        let k = normalize_folder_key(&p);
                        if seen_keys.insert(k.clone()) && self.is_recently_viewed(&k) {
                            let files_cnt = store.entry_files_count(&p);
                            if self.can_refresh_now(&k, files_cnt) {
                                active_to_refresh.push((p, k));
                            }
                        }
                    }
                }
            }

            for (dir_path, key) in active_to_refresh {
                self.enqueue_fast_front(dir_path, key);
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
    // SAFETY: `path_w` валидная NUL-терминированная UTF-16 строка.
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEITEM,
            SHCNF_PATHW,
            Some(path_w.as_ptr() as *const _),
            None,
        );
    }
}
