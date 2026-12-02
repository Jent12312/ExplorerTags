use std::collections::HashSet;
use std::ffi::{c_void, OsString};
use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, WPARAM};
use windows::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    GetDriveTypeW, FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW, GetMessageW, RegisterClassW,
    SendMessageTimeoutW, TranslateMessage, HMENU, MSG, SMTO_ABORTIFHUNG, SMTO_BLOCK,
    WINDOW_EX_STYLE, WM_COPYDATA, WNDCLASSW, WS_OVERLAPPED,
};

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
const DRIVE_REMOTE: u32 = 4;

const EVERYTHING_IPC_WNDCLASSW: &str = "EVERYTHING_TASKBAR_NOTIFICATION";
const EVERYTHING_IPC_WNDCLASSW_15A: &str = "EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)";
const EVERYTHING_IPC_MATCHCASE: u32 = 0x0000_0001;
const EVERYTHING_IPC_MATCHDIACRITICS: u32 = 0x0000_0010;
const EVERYTHING_IPC_COPYDATA_QUERY2W: usize = 18;
const EVERYTHING_IPC_SORT_NAME_ASCENDING: u32 = 1;
const EVERYTHING_IPC_QUERY2_REQUEST_SIZE: u32 = 0x0000_0010;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum FolderSizeSource {
    Everything,
    Walk,
    Cache,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FolderSizeResult {
    pub bytes: u64,
    pub files_count: u64,
    pub dirs_count: u64,
    pub partial: bool,
    pub source: FolderSizeSource,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum IoLoadProfile {
    /// Щадящий режим: до ~10% нагрузки на диск (`THREAD_MODE_BACKGROUND_BEGIN` + паузы между батчами).
    #[default]
    Low,
    /// Сбалансированный режим (~35% нагрузки на диск).
    Medium,
    /// Быстрый режим без искусственных пауз.
    High,
}

impl IoLoadProfile {
    pub fn as_index(self) -> i32 {
        match self {
            IoLoadProfile::Low => 0,
            IoLoadProfile::Medium => 1,
            IoLoadProfile::High => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => IoLoadProfile::Medium,
            2 => IoLoadProfile::High,
            _ => IoLoadProfile::Low,
        }
    }

    pub fn as_u8(self) -> u8 {
        self.as_index() as u8
    }

    pub fn from_u8(v: u8) -> Self {
        Self::from_index(v as i32)
    }
}

/// Результат обхода каталога вместе с посчитанными в том же проходе подпапками (bottom-up).
#[derive(Debug, Clone)]
pub struct FolderWalkOutcome {
    pub root: FolderSizeResult,
    pub subfolders: Vec<(PathBuf, FolderSizeResult)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderSizeOptions {
    pub skip_system: bool,
    pub skip_network: bool,
    pub time_budget_ms: u64,
    pub io_load: IoLoadProfile,
}

impl Default for FolderSizeOptions {
    fn default() -> Self {
        Self {
            skip_system: true,
            skip_network: true,
            time_budget_ms: 2500,
            io_load: IoLoadProfile::Low,
        }
    }
}

/// Форматирует размер в байтах в человекочитаемую строку (Б, КБ, МБ, ГБ, ТБ).
pub fn format_size_human(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;

    let b = bytes as f64;
    if b < KB {
        format!("{bytes} Б")
    } else if b < MB {
        format!("{:.1} КБ", b / KB)
    } else if b < GB {
        format!("{:.1} МБ", b / MB)
    } else if b < TB {
        format!("{:.2} ГБ", b / GB)
    } else {
        format!("{:.2} ТБ", b / TB)
    }
}

/// Проверяет, является ли путь сетевым (UNC или сетевой диск `DRIVE_REMOTE`).
pub fn is_network_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    if s.starts_with("\\\\") && !s.starts_with("\\\\?\\") {
        return true;
    }
    if s.starts_with("\\\\?\\UNC\\") {
        return true;
    }
    let clean = s.strip_prefix("\\\\?\\").unwrap_or(&s);
    let bytes = clean.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let root_str = format!("{}:\\", bytes[0] as char);
        let root_w: Vec<u16> = root_str.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `root_w` — валидная NUL-терминированная строка вида `X:\`.
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) };
        return drive_type == DRIVE_REMOTE;
    }
    false
}

/// Проверяет, относится ли папка к системным каталогам (`Windows`, `Program Files`, `ProgramData`).
pub fn is_system_folder(path: &Path) -> bool {
    let norm = normalize_win_path(path);
    for env_var in ["WINDIR", "SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"] {
        if let Ok(val) = std::env::var(env_var) {
            let sys_norm = normalize_win_path(Path::new(&val));
            if !sys_norm.is_empty()
                && (norm == sys_norm
                    || norm
                        .strip_prefix(&sys_norm)
                        .is_some_and(|rest| rest.starts_with('\\')))
            {
                return true;
            }
        }
    }
    false
}

/// Нормализует путь к папке для использования в качестве ключа кэша.
pub fn normalize_folder_key(path: &Path) -> String {
    normalize_win_path(path)
}

fn normalize_win_path(path: &Path) -> String {
    let s = path.to_string_lossy().replace('/', "\\");
    let stripped = s.strip_prefix("\\\\?\\").unwrap_or(&s);
    stripped.trim_end_matches('\\').to_ascii_lowercase()
}

fn has_skipped_attributes(attrs: u32) -> bool {
    (attrs
        & (FILE_ATTRIBUTE_REPARSE_POINT
            | FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS))
        != 0
}

/// Проверяет, запущен ли клиент Voidtools Everything (1.4 или 1.5a) с активным IPC окном.
pub fn is_everything_ipc_available() -> bool {
    find_everything_ipc_hwnd().is_some()
}

fn find_everything_ipc_hwnd() -> Option<HWND> {
    for cls in [EVERYTHING_IPC_WNDCLASSW_15A, EVERYTHING_IPC_WNDCLASSW] {
        let cls_w: Vec<u16> = cls.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `cls_w` — валидная NUL-терминированная UTF-16 строка.
        if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR(cls_w.as_ptr()), PCWSTR::null()) } {
            if !hwnd.0.is_null() {
                return Some(hwnd);
            }
        }
    }
    None
}

#[repr(C)]
struct EverythingIpcQuery2 {
    reply_hwnd: u32,
    reply_copydata_message: u32,
    search_flags: u32,
    offset: u32,
    max_results: u32,
    request_flags: u32,
    sort_type: u32,
}

#[repr(C)]
struct EverythingIpcList2 {
    totitems: u32,
    numitems: u32,
    offset: u32,
    request_flags: u32,
    sort_type: u32,
}

#[repr(C)]
struct EverythingIpcItem2 {
    flags: u32,
    data_offset: u32,
}

struct ReplyState {
    expected_msg_id: u32,
    ready: bool,
    size_bytes: Option<u64>,
}

struct EverythingIpcClient {
    receiver_hwnd: AtomicIsize,
    query_mutex: Mutex<()>,
    reply_counter: AtomicU32,
    reply: Arc<(Mutex<ReplyState>, Condvar)>,
}

static EVERYTHING_CLIENT: OnceLock<EverythingIpcClient> = OnceLock::new();

fn get_everything_client() -> &'static EverythingIpcClient {
    EVERYTHING_CLIENT.get_or_init(|| {
        let reply = Arc::new((
            Mutex::new(ReplyState {
                expected_msg_id: 0,
                ready: false,
                size_bytes: None,
            }),
            Condvar::new(),
        ));

        let ready_pair = Arc::new((Mutex::new(Option::<isize>::None), Condvar::new()));
        let ready_pair_bg = Arc::clone(&ready_pair);
        let reply_bg = Arc::clone(&reply);

        std::thread::Builder::new()
            .name("ExplorerTags-EverythingIPC".to_string())
            .spawn(move || run_everything_ipc_window(ready_pair_bg, reply_bg))
            .ok();

        let (lock, cvar) = &*ready_pair;
        let mut guard = lock.lock().unwrap();
        let deadline = Instant::now() + Duration::from_millis(1000);
        while guard.is_none() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (g, _) = cvar.wait_timeout(guard, remaining).unwrap();
            guard = g;
        }

        let hwnd_val = guard.unwrap_or(0);
        EverythingIpcClient {
            receiver_hwnd: AtomicIsize::new(hwnd_val),
            query_mutex: Mutex::new(()),
            reply_counter: AtomicU32::new(1),
            reply,
        }
    })
}

static IPC_REPLY_GLOBAL: OnceLock<Arc<(Mutex<ReplyState>, Condvar)>> = OnceLock::new();

unsafe extern "system" fn everything_ipc_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_COPYDATA {
        if let Some(reply_arc) = IPC_REPLY_GLOBAL.get() {
            let cds = &*(lparam.0 as *const COPYDATASTRUCT);
            let (lock, cvar) = &**reply_arc;
            let mut state = lock.lock().unwrap();
            if cds.dwData != 0 && cds.dwData == state.expected_msg_id as usize {
                let min_list_bytes = std::mem::size_of::<EverythingIpcList2>();
                let min_item_bytes = min_list_bytes + std::mem::size_of::<EverythingIpcItem2>();
                if !cds.lpData.is_null() && (cds.cbData as usize) >= min_list_bytes {
                    let list = &*(cds.lpData as *const EverythingIpcList2);
                    if list.numitems > 0 && (cds.cbData as usize) >= min_item_bytes + 8 {
                        let size_ptr = (cds.lpData as *const u8).add(min_item_bytes) as *const u64;
                        let raw_size = std::ptr::read_unaligned(size_ptr);
                        state.size_bytes = if raw_size == u64::MAX {
                            None
                        } else {
                            Some(raw_size)
                        };
                    } else {
                        state.size_bytes = None;
                    }
                } else {
                    state.size_bytes = None;
                }
                state.ready = true;
                cvar.notify_all();
                return LRESULT(1);
            }
        }
    }
    // SAFETY: Передаём необработанные сообщения стандартной процедуре окна Win32.
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn run_everything_ipc_window(
    ready_pair: Arc<(Mutex<Option<isize>>, Condvar)>,
    reply: Arc<(Mutex<ReplyState>, Condvar)>,
) {
    let _ = IPC_REPLY_GLOBAL.set(reply);
    let class_name: Vec<u16> = "ExplorerTagsEverythingIpcWnd\0".encode_utf16().collect();
    // SAFETY: `GetModuleHandleW(None)` возвращает дескриптор текущего модуля процесса.
    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(everything_ipc_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };

    // SAFETY: `wc` валиден и `class_name` NUL-терминирован.
    unsafe {
        let _ = RegisterClassW(&wc);
    }

    // SAFETY: Создаётся скрытое окно только для приёма WM_COPYDATA от Everything в этом потоке.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(class_name.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            HWND::default(),
            HMENU::default(),
            hinstance,
            None,
        )
    };

    let hwnd_val = hwnd.map(|h| h.0 as isize).unwrap_or(0);
    {
        let (lock, cvar) = &*ready_pair;
        *lock.lock().unwrap() = Some(hwnd_val);
        cvar.notify_all();
    }

    if hwnd_val == 0 {
        return;
    }

    let mut msg = MSG::default();
    // SAFETY: Стандартный цикл сообщений для приёмного окна текущего потока.
    unsafe {
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Запрашивает размер папки напрямую у Everything через IPC (`WM_COPYDATA`).
/// Возвращает `None`, если Everything не запущен, папка не проиндексирована или не индексируются размеры папок.
pub fn query_everything_folder_size(path: &Path) -> Option<u64> {
    let h_everything = find_everything_ipc_hwnd()?;
    let meta = fs::symlink_metadata(path).ok()?;
    if has_skipped_attributes(meta.file_attributes()) {
        return None;
    }

    let path_str = path.to_string_lossy();
    let clean_path = path_str
        .strip_prefix("\\\\?\\")
        .unwrap_or(&path_str)
        .trim_end_matches('\\');
    if clean_path.is_empty() {
        return None;
    }

    let client = get_everything_client();
    let rx_raw = client.receiver_hwnd.load(Ordering::Acquire);
    if rx_raw == 0 {
        return None;
    }
    let rx_hwnd = HWND(rx_raw as *mut _);

    let search = format!("folder:wfn:\"{clean_path}\"");
    let search_w: Vec<u16> = search.encode_utf16().chain(std::iter::once(0)).collect();

    let query_hdr_len = std::mem::size_of::<EverythingIpcQuery2>();
    let total_len = query_hdr_len + search_w.len() * 2;
    let mut payload = vec![0u8; total_len];

    let _serial_guard = client.query_mutex.lock().unwrap();
    let msg_id = client.reply_counter.fetch_add(1, Ordering::Relaxed).max(1);

    let hdr = EverythingIpcQuery2 {
        reply_hwnd: rx_raw as u32,
        reply_copydata_message: msg_id,
        search_flags: EVERYTHING_IPC_MATCHCASE | EVERYTHING_IPC_MATCHDIACRITICS,
        offset: 0,
        max_results: 1,
        request_flags: EVERYTHING_IPC_QUERY2_REQUEST_SIZE,
        sort_type: EVERYTHING_IPC_SORT_NAME_ASCENDING,
    };

    // SAFETY: `payload` выделен размером `query_hdr_len + search_w.len() * 2`, выровнен для копирования байтов.
    unsafe {
        std::ptr::copy_nonoverlapping(
            &hdr as *const EverythingIpcQuery2 as *const u8,
            payload.as_mut_ptr(),
            query_hdr_len,
        );
        std::ptr::copy_nonoverlapping(
            search_w.as_ptr() as *const u8,
            payload.as_mut_ptr().add(query_hdr_len),
            search_w.len() * 2,
        );
    }

    {
        let (lock, _) = &*client.reply;
        let mut st = lock.lock().unwrap();
        st.expected_msg_id = msg_id;
        st.ready = false;
        st.size_bytes = None;
    }

    let cds = COPYDATASTRUCT {
        dwData: EVERYTHING_IPC_COPYDATA_QUERY2W,
        cbData: payload.len() as u32,
        lpData: payload.as_mut_ptr() as *mut _,
    };

    // SAFETY: `h_everything` валидное окно Everything IPC, `rx_hwnd` наше окно, `cds` живёт на время вызова.
    let sent = unsafe {
        SendMessageTimeoutW(
            h_everything,
            WM_COPYDATA,
            WPARAM(rx_hwnd.0 as usize),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_BLOCK | SMTO_ABORTIFHUNG,
            800,
            None,
        )
    };

    if sent.0 == 0 {
        let (lock, _) = &*client.reply;
        lock.lock().unwrap().expected_msg_id = 0;
        return None;
    }

    let (lock, cvar) = &*client.reply;
    let mut st = lock.lock().unwrap();
    let deadline = Instant::now() + Duration::from_millis(800);
    while !st.ready {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        let (g, _) = cvar.wait_timeout(st, rem).unwrap();
        st = g;
    }
    st.expected_msg_id = 0;
    if st.ready {
        st.size_bytes
    } else {
        None
    }
}

struct BackgroundIoGuard {
    active: bool,
}

impl BackgroundIoGuard {
    fn enter(profile: IoLoadProfile) -> Self {
        let mut guard = Self { active: false };
        guard.sync(profile);
        guard
    }

    fn sync(&mut self, profile: IoLoadProfile) {
        let want_bg = !matches!(profile, IoLoadProfile::High);
        if want_bg && !self.active {
            // SAFETY: `GetCurrentThread()` возвращает псевдодескриптор текущего потока;
            // перевод в `THREAD_MODE_BACKGROUND_BEGIN` снижает только его I/O и page приоритет.
            let ok = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN).is_ok() };
            self.active = ok;
        } else if !want_bg && self.active {
            // SAFETY: Возвращаем стандартный приоритет ввода-вывода текущего потока при переходе на High.
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
            }
            self.active = false;
        }
    }
}

impl Drop for BackgroundIoGuard {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: Возвращаем стандартный приоритет ввода-вывода текущего потока при выходе.
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
            }
        }
    }
}

struct FindHandleGuard(HANDLE);

impl Drop for FindHandleGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: `self.0` был открыт `FindFirstFileExW` в этом потоке.
            unsafe {
                let _ = FindClose(self.0);
            }
        }
    }
}

fn to_extended_wildcard_utf16(dir: &Path) -> Vec<u16> {
    let raw = dir.to_string_lossy();
    let replaced = raw.replace('/', "\\");
    let trimmed = replaced.trim_end_matches('\\');
    let pattern = if let Some(unc) = trimmed.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\?\\UNC\\{unc}\\*")
    } else if let Some(ext) = trimmed.strip_prefix("\\\\?\\") {
        format!("\\\\?\\{ext}\\*")
    } else if let Some(unc) = trimmed.strip_prefix("\\\\") {
        format!("\\\\?\\UNC\\{unc}\\*")
    } else {
        format!("\\\\?\\{trimmed}\\*")
    };
    pattern.encode_utf16().chain(std::iter::once(0)).collect()
}

fn is_dot_or_dotdot(name_buf: &[u16]) -> bool {
    if name_buf.first().copied() != Some(b'.' as u16) {
        return false;
    }
    match name_buf.get(1).copied() {
        Some(0) | None => true,
        Some(c) if c == b'.' as u16 => name_buf.get(2).copied().unwrap_or(0) == 0,
        _ => false,
    }
}

fn file_name_from_find_data(data: &WIN32_FIND_DATAW) -> OsString {
    let len = data
        .cFileName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(data.cFileName.len());
    OsString::from_wide(&data.cFileName[..len])
}

fn pace_io_batch(
    profile: IoLoadProfile,
    bg_guard: &mut BackgroundIoGuard,
    batch_started: &mut Instant,
    processed: &mut u32,
) {
    bg_guard.sync(profile);
    let (batch_limit, mult, min_ms, max_ms) = match profile {
        IoLoadProfile::Low => (32u32, 8u32, 2u64, 40u64),
        IoLoadProfile::Medium => (64u32, 2u32, 1u64, 15u64),
        IoLoadProfile::High => {
            *processed = 0;
            return;
        }
    };

    *processed += 1;
    if *processed < batch_limit {
        return;
    }

    let elapsed = batch_started.elapsed();
    let sleep_dur = elapsed
        .saturating_mul(mult)
        .clamp(Duration::from_millis(min_ms), Duration::from_millis(max_ms));
    std::thread::sleep(sleep_dur);
    *processed = 0;
    *batch_started = Instant::now();
}

struct DirFrame {
    path: PathBuf,
    depth: u32,
    bytes: u64,
    files_count: u64,
    dirs_count: u64,
    children: Vec<PathBuf>,
    enumerated: bool,
    partial: bool,
}

impl DirFrame {
    fn new(path: PathBuf, depth: u32) -> Self {
        Self {
            path,
            depth,
            bytes: 0,
            files_count: 0,
            dirs_count: 0,
            children: Vec::new(),
            enumerated: false,
            partial: false,
        }
    }
}

/// Выполняет быстрый безопасный обход каталога через `FindFirstFileExW` (`FindExInfoBasic` +
/// `FIND_FIRST_EX_LARGE_FETCH`) с агрегацией подпапок снизу вверх (bottom-up),
/// динамическим чтением профиля нагрузки `live_io_load`, опциональным лимитом записей
/// (`entry_budget`) и флагом отмены (`cancel`).
pub fn calculate_folder_size_walk_with_subfolders(
    path: &Path,
    opts: &FolderSizeOptions,
    live_io_load: Option<&AtomicU8>,
    cancel: Option<&AtomicBool>,
    entry_budget: Option<u64>,
    max_subfolder_depth: u32,
) -> FolderWalkOutcome {
    let read_profile = || -> IoLoadProfile {
        live_io_load
            .map(|a| IoLoadProfile::from_u8(a.load(Ordering::Relaxed)))
            .unwrap_or(opts.io_load)
    };

    let mut bg_guard = BackgroundIoGuard::enter(read_profile());
    let empty = FolderSizeResult {
        bytes: 0,
        files_count: 0,
        dirs_count: 0,
        partial: false,
        source: FolderSizeSource::Walk,
    };

    let Ok(root_meta) = fs::symlink_metadata(path) else {
        return FolderWalkOutcome {
            root: empty,
            subfolders: Vec::new(),
        };
    };
    let root_attrs = root_meta.file_attributes();
    if (root_attrs & FILE_ATTRIBUTE_DIRECTORY) == 0 || has_skipped_attributes(root_attrs) {
        return FolderWalkOutcome {
            root: empty,
            subfolders: Vec::new(),
        };
    }
    if opts.skip_network && is_network_path(path) {
        return FolderWalkOutcome {
            root: empty,
            subfolders: Vec::new(),
        };
    }
    if opts.skip_system && is_system_folder(path) {
        return FolderWalkOutcome {
            root: empty,
            subfolders: Vec::new(),
        };
    }

    let deadline = if opts.time_budget_ms > 0 {
        Some(Instant::now() + Duration::from_millis(opts.time_budget_ms))
    } else {
        None
    };

    let mut stack: Vec<DirFrame> = vec![DirFrame::new(path.to_path_buf(), 0)];
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(normalize_win_path(path));

    let mut subfolders: Vec<(PathBuf, FolderSizeResult)> = Vec::new();
    let mut batch_started = Instant::now();
    let mut batch_count = 0u32;
    let mut total_entries_seen = 0u64;
    let mut aborted = false;

    const MAX_CACHED_SUBFOLDERS: usize = 512;

    while let Some(frame) = stack.last_mut() {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            aborted = true;
            break;
        }
        if let Some(dl) = deadline {
            if Instant::now() >= dl {
                aborted = true;
                break;
            }
        }
        if let Some(limit) = entry_budget {
            if total_entries_seen >= limit {
                aborted = true;
                break;
            }
        }

        if !frame.enumerated {
            frame.enumerated = true;
            let pattern = to_extended_wildcard_utf16(&frame.path);
            let mut find_data = WIN32_FIND_DATAW::default();
            // SAFETY: `pattern` NUL-терминирован, `find_data` валиден, `FindExInfoBasic` совместим с `WIN32_FIND_DATAW`.
            let handle = unsafe {
                FindFirstFileExW(
                    PCWSTR(pattern.as_ptr()),
                    FindExInfoBasic,
                    &mut find_data as *mut WIN32_FIND_DATAW as *mut c_void,
                    FindExSearchNameMatch,
                    None,
                    FIND_FIRST_EX_LARGE_FETCH,
                )
            };

            if let Ok(h) = handle {
                if !h.0.is_null() && h != INVALID_HANDLE_VALUE {
                    let _find_guard = FindHandleGuard(h);
                    loop {
                        total_entries_seen += 1;
                        if (total_entries_seen & 0xF) == 0 {
                            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                                aborted = true;
                                break;
                            }
                            if let Some(dl) = deadline {
                                if Instant::now() >= dl {
                                    aborted = true;
                                    break;
                                }
                            }
                            if let Some(limit) = entry_budget {
                                if total_entries_seen >= limit {
                                    aborted = true;
                                    break;
                                }
                            }
                        }

                        pace_io_batch(
                            read_profile(),
                            &mut bg_guard,
                            &mut batch_started,
                            &mut batch_count,
                        );

                        if !is_dot_or_dotdot(&find_data.cFileName) {
                            let attrs = find_data.dwFileAttributes;
                            if !has_skipped_attributes(attrs) {
                                if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                                    let child_name = file_name_from_find_data(&find_data);
                                    let sub_path = frame.path.join(child_name);
                                    if !(opts.skip_system && is_system_folder(&sub_path)) {
                                        frame.dirs_count += 1;
                                        frame.children.push(sub_path);
                                    }
                                } else {
                                    let file_size = ((find_data.nFileSizeHigh as u64) << 32)
                                        | (find_data.nFileSizeLow as u64);
                                    frame.files_count += 1;
                                    frame.bytes = frame.bytes.saturating_add(file_size);
                                }
                            }
                        }

                        // SAFETY: `h` открыт `FindFirstFileExW`, `find_data` валиден.
                        if unsafe { FindNextFileW(h, &mut find_data) }.is_err() {
                            break;
                        }
                    }
                }
            }

            if aborted {
                break;
            }
            // Сохраняем естественный порядок обхода (как в Проводнике сверху вниз)
            frame.children.reverse();
            continue;
        }

        if let Some(child_path) = frame.children.pop() {
            let child_depth = frame.depth + 1;
            let norm = normalize_win_path(&child_path);
            if visited.insert(norm) {
                stack.push(DirFrame::new(child_path, child_depth));
            }
            continue;
        }

        // Все подпапки текущего фрейма полностью посчитаны — сворачиваем результат снизу вверх
        let finished = stack.pop().unwrap();
        if !finished.partial
            && finished.depth > 0
            && finished.depth <= max_subfolder_depth
            && (finished.depth == 1 || subfolders.len() < MAX_CACHED_SUBFOLDERS)
        {
            subfolders.push((
                finished.path,
                FolderSizeResult {
                    bytes: finished.bytes,
                    files_count: finished.files_count,
                    dirs_count: finished.dirs_count,
                    partial: false,
                    source: FolderSizeSource::Walk,
                },
            ));
        }

        if let Some(parent) = stack.last_mut() {
            parent.bytes = parent.bytes.saturating_add(finished.bytes);
            parent.files_count = parent.files_count.saturating_add(finished.files_count);
            parent.dirs_count = parent.dirs_count.saturating_add(finished.dirs_count);
            parent.partial |= finished.partial;
        } else {
            return FolderWalkOutcome {
                root: FolderSizeResult {
                    bytes: finished.bytes,
                    files_count: finished.files_count,
                    dirs_count: finished.dirs_count,
                    partial: finished.partial,
                    source: FolderSizeSource::Walk,
                },
                subfolders,
            };
        }
    }

    // Если обход был прерван по бюджету/отмене, агрегируем то, что успели посчитать, с флагом `partial = true`
    let mut partial_bytes = 0u64;
    let mut partial_files = 0u64;
    let mut partial_dirs = 0u64;
    for f in stack {
        partial_bytes = partial_bytes.saturating_add(f.bytes);
        partial_files = partial_files.saturating_add(f.files_count);
        partial_dirs = partial_dirs.saturating_add(f.dirs_count);
    }

    FolderWalkOutcome {
        root: FolderSizeResult {
            bytes: partial_bytes,
            files_count: partial_files,
            dirs_count: partial_dirs,
            partial: true,
            source: FolderSizeSource::Walk,
        },
        subfolders,
    }
}

/// Выполняет безопасный рекурсивный обход папки в пределах бюджета времени,
/// пропуская симлинки/junctions, облачные placeholder-ы (OneDrive) и настроенные исключения,
/// с регулировкой дисковой нагрузки (`IoLoadProfile`).
pub fn calculate_folder_size_walk(path: &Path, opts: &FolderSizeOptions) -> FolderSizeResult {
    calculate_folder_size_walk_with_subfolders(path, opts, None, None, None, 0).root
}

/// Гибридный расчёт размера папки: сначала Everything IPC (если доступен), иначе безопасный обход.
pub fn calculate_folder_size(path: &Path, opts: &FolderSizeOptions) -> FolderSizeResult {
    if opts.skip_network && is_network_path(path) {
        return FolderSizeResult {
            bytes: 0,
            files_count: 0,
            dirs_count: 0,
            partial: false,
            source: FolderSizeSource::Walk,
        };
    }
    if opts.skip_system && is_system_folder(path) {
        return FolderSizeResult {
            bytes: 0,
            files_count: 0,
            dirs_count: 0,
            partial: false,
            source: FolderSizeSource::Walk,
        };
    }

    if let Some(bytes) = query_everything_folder_size(path) {
        return FolderSizeResult {
            bytes,
            files_count: 0,
            dirs_count: 0,
            partial: false,
            source: FolderSizeSource::Everything,
        };
    }

    calculate_folder_size_walk(path, opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_format_size_human() {
        assert_eq!(format_size_human(0), "0 Б");
        assert_eq!(format_size_human(500), "500 Б");
        assert_eq!(format_size_human(1024), "1.0 КБ");
        assert_eq!(format_size_human(1024 * 1024 * 3), "3.0 МБ");
        assert_eq!(format_size_human(1024 * 1024 * 1024 * 2), "2.00 ГБ");
    }

    #[test]
    fn test_walk_recursive_folder_size() {
        let dir = tempdir().unwrap();
        let sub = dir.path().join("nested");
        let deep = sub.join("deep");
        fs::create_dir_all(&deep).unwrap();

        fs::write(dir.path().join("a.bin"), vec![1u8; 100]).unwrap();
        fs::write(sub.join("b.bin"), vec![2u8; 250]).unwrap();
        fs::write(deep.join("c.bin"), vec![3u8; 50]).unwrap();

        let res = calculate_folder_size_walk(
            dir.path(),
            &FolderSizeOptions {
                skip_system: false,
                skip_network: false,
                time_budget_ms: 5000,
                io_load: IoLoadProfile::Low,
            },
        );

        assert_eq!(res.bytes, 400);
        assert_eq!(res.files_count, 3);
        assert_eq!(res.dirs_count, 2);
        assert!(!res.partial);
        assert_eq!(res.source, FolderSizeSource::Walk);

        let outcome = calculate_folder_size_walk_with_subfolders(
            dir.path(),
            &FolderSizeOptions {
                skip_system: false,
                skip_network: false,
                time_budget_ms: 5000,
                io_load: IoLoadProfile::High,
            },
            None,
            None,
            None,
            2,
        );
        assert_eq!(outcome.root.bytes, 400);
        assert!(!outcome.root.partial);
        let sub_entry = outcome
            .subfolders
            .iter()
            .find(|(p, _)| normalize_win_path(p) == normalize_win_path(&sub))
            .expect("nested subfolder must be cached bottom-up");
        assert_eq!(sub_entry.1.bytes, 300);
        assert_eq!(sub_entry.1.files_count, 2);
        assert_eq!(sub_entry.1.dirs_count, 1);

        let deep_entry = outcome
            .subfolders
            .iter()
            .find(|(p, _)| normalize_win_path(p) == normalize_win_path(&deep))
            .expect("deep subfolder must be cached bottom-up");
        assert_eq!(deep_entry.1.bytes, 50);
    }

    #[test]
    fn test_skipped_attributes_flags() {
        assert!(has_skipped_attributes(FILE_ATTRIBUTE_REPARSE_POINT));
        assert!(has_skipped_attributes(FILE_ATTRIBUTE_OFFLINE));
        assert!(has_skipped_attributes(FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS));
        assert!(has_skipped_attributes(FILE_ATTRIBUTE_RECALL_ON_OPEN));
        assert!(!has_skipped_attributes(FILE_ATTRIBUTE_DIRECTORY));
    }

    #[test]
    fn test_system_folder_detection() {
        if let Ok(windir) = std::env::var("WINDIR") {
            let sys32 = PathBuf::from(&windir).join("System32");
            assert!(is_system_folder(Path::new(&windir)));
            assert!(is_system_folder(&sys32));
        }
    }
}
