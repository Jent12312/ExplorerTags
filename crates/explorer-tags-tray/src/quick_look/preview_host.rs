use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};

use windows::core::{implement, Error, IUnknown, Interface, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    GlobalFree, BOOL, COLORREF, HWND, LPARAM, LRESULT, RECT, S_FALSE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, UpdateWindow};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{
    CLSIDFromString, CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::IObjectWithSite;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY_CLASSES_ROOT, KEY_READ, REG_SZ,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_SPACE};
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
use windows::Win32::UI::Shell::{
    IInitializeWithItem, IPreviewHandler, IPreviewHandlerFrame, IPreviewHandlerFrame_Impl,
    IShellItem, PREVIEWHANDLERFRAMEINFO, SHCreateItemFromParsingName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateAcceleratorTableW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    EnumChildWindows, GetClientRect, GetMessageW, GetWindowLongPtrW, KillTimer, PostMessageW,
    PostThreadMessageW, RegisterClassW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, ACCEL, FVIRTKEY, GWLP_HWNDPARENT, GWL_EXSTYLE, HWND_TOPMOST, MSG, SB_LEFT,
    SB_TOP, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_APP, WM_HSCROLL, WM_KEYDOWN,
    WM_MOUSEWHEEL, WM_TIMER, WM_VSCROLL, WNDCLASSW, WS_CLIPCHILDREN, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::keyboard_hook::{is_quicklook_open, trigger_quicklook_close_from_window};
use super::office_export::prepare_clean_preview_path;
use super::worker::current_preview_gen;

const WM_HOST_COMMAND: u32 = WM_APP + 42;
const SCROLL_TOP_TIMER_ID: usize = 8001;
const PREVIEW_HANDLER_IID_STR: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";
const MAX_STREAM_FILE_BYTES: u64 = 64 * 1024 * 1024;

static PREVIEW_HOST_HWND: AtomicIsize = AtomicIsize::new(0);
static PREVIEW_HOST_VISIBLE: AtomicBool = AtomicBool::new(false);
static SCROLL_TOP_PASSES: AtomicU32 = AtomicU32::new(0);
static CLSID_CACHE: OnceLock<Mutex<HashMap<String, Option<GUID>>>> = OnceLock::new();

pub fn preview_host_hwnd() -> HWND {
    HWND(PREVIEW_HOST_HWND.load(Ordering::Acquire) as *mut _)
}

pub fn is_preview_host_visible() -> bool {
    PREVIEW_HOST_VISIBLE.load(Ordering::Acquire)
}

pub fn has_office_preview_handler(ext: &str) -> bool {
    matches!(ext, "doc" | "docx" | "rtf") && find_preview_handler_clsid(ext).is_some()
}

fn log_host_failure(msg: &str) {
    if let Ok(app_data) = std::env::var("APPDATA") {
        let p = PathBuf::from(app_data)
            .join("ExplorerTags")
            .join("tray_debug.log");
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .map(|mut f| {
                use std::io::Write;
                let _ = writeln!(f, "[PreviewHost] {msg}");
            });
    }
}

fn find_preview_handler_clsid(ext: &str) -> Option<GUID> {
    let cache = CLSID_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(cached) = guard.get(ext) {
            return *cached;
        }
    }

    let dot_ext = format!(".{ext}");
    let mut candidates = vec![format!("{dot_ext}\\ShellEx\\{PREVIEW_HANDLER_IID_STR}")];
    if let Some(prog_id) = read_hkcr_default_string(&dot_ext) {
        if !prog_id.is_empty() {
            candidates.push(format!("{prog_id}\\ShellEx\\{PREVIEW_HANDLER_IID_STR}"));
        }
    }
    candidates.push(format!(
        "SystemFileAssociations\\{dot_ext}\\ShellEx\\{PREVIEW_HANDLER_IID_STR}"
    ));

    let found = candidates
        .into_iter()
        .find_map(|subkey| read_hkcr_default_string(&subkey).and_then(|s| parse_guid_str(&s)));

    if let Ok(mut guard) = cache.lock() {
        guard.insert(ext.to_string(), found);
    }
    found
}

fn read_hkcr_default_string(subkey: &str) -> Option<String> {
    let wide_key: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide_key` NUL-терминирован; `hkey` закрывается через `RegCloseKey`.
    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(
            HKEY_CLASSES_ROOT,
            PCWSTR(wide_key.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }

        let mut buf = [0u16; 260];
        let mut reg_type = REG_SZ;
        let mut byte_len = (buf.len() * 2) as u32;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR::null(),
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut byte_len),
        );
        let _ = RegCloseKey(hkey);

        if ok.is_err() || byte_len < 2 {
            return None;
        }
        let u16_len = (byte_len as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..u16_len]);
        let trimmed = s.trim_end_matches('\0').trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

fn parse_guid_str(s: &str) -> Option<GUID> {
    let h = HSTRING::from(s.trim());
    // SAFETY: `h` — валидный HSTRING.
    unsafe { CLSIDFromString(&h).ok() }
}

enum HostCommand {
    Show {
        gen: u64,
        owner_hwnd: isize,
        path: PathBuf,
        screen_rect: RECT,
        on_failed: Box<dyn FnOnce(u64, PathBuf) + Send>,
    },
    #[allow(dead_code)]
    Reposition {
        screen_rect: RECT,
    },
    Hide,
}

#[derive(Clone)]
pub struct PreviewHostController {
    tx: mpsc::Sender<HostCommand>,
    thread_id: std::sync::Arc<AtomicU32>,
}

impl PreviewHostController {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel::<HostCommand>();
        let thread_id = std::sync::Arc::new(AtomicU32::new(0));
        let tid_clone = std::sync::Arc::clone(&thread_id);

        std::thread::Builder::new()
            .name("ExplorerTags-PreviewHost".to_string())
            .spawn(move || run_host_sta_loop(rx, tid_clone))
            .ok();

        Self { tx, thread_id }
    }

    fn wake(&self) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            // SAFETY: `tid` — действующий Win32 thread ID STA-потока с циклом сообщений.
            unsafe {
                let _ = PostThreadMessageW(tid, WM_HOST_COMMAND, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn show(
        &self,
        gen: u64,
        owner_hwnd: HWND,
        path: PathBuf,
        screen_rect: RECT,
        on_failed: Box<dyn FnOnce(u64, PathBuf) + Send>,
    ) {
        let _ = self.tx.send(HostCommand::Show {
            gen,
            owner_hwnd: owner_hwnd.0 as isize,
            path,
            screen_rect,
            on_failed,
        });
        self.wake();
    }

    #[allow(dead_code)]
    pub fn reposition(&self, screen_rect: RECT) {
        let _ = self.tx.send(HostCommand::Reposition { screen_rect });
        self.wake();
    }

    pub fn hide(&self) {
        let _ = self.tx.send(HostCommand::Hide);
        self.wake();
    }
}

struct ActiveHandler {
    handler: IPreviewHandler,
    client_rect: RECT,
}

fn run_host_sta_loop(rx: mpsc::Receiver<HostCommand>, tid_out: std::sync::Arc<AtomicU32>) {
    // SAFETY: Инициализация STA COM один раз на весь жизненный цикл выделенного потока.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        tid_out.store(GetCurrentThreadId(), Ordering::Release);
    }

    let host_hwnd = create_host_window();
    PREVIEW_HOST_HWND.store(host_hwnd.0 as isize, Ordering::Release);

    let mut active: Option<ActiveHandler> = None;
    let mut msg = MSG::default();

    loop {
        drain_host_commands(&rx, host_hwnd, &mut active);

        // SAFETY: Стандартный цикл сообщений Win32 для STA-потока COM PreviewHandler.
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        if msg.message == WM_HOST_COMMAND {
            drain_host_commands(&rx, host_hwnd, &mut active);
            continue;
        }
        if msg.message == WM_TIMER && msg.wParam.0 == SCROLL_TOP_TIMER_ID {
            let rem = SCROLL_TOP_PASSES.fetch_sub(1, Ordering::AcqRel);
            if rem <= 1 {
                // SAFETY: Stop timer on our own HWND after two reset passes.
                unsafe {
                    let _ = KillTimer(host_hwnd, SCROLL_TOP_TIMER_ID);
                }
            }
            if is_preview_host_visible() {
                if let Some(act) = active.as_ref() {
                    let rc = act.client_rect;
                    let w = (rc.right - rc.left).max(1);
                    let h = (rc.bottom - rc.top).max(1);
                    let nudge = RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: (h - 1).max(1),
                    };
                    let exact = RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    };
                    // SAFETY: 1px SetRect reflow forces WINWORD.EXE to recalculate its top margin.
                    unsafe {
                        let _ = act.handler.SetRect(&nudge);
                        let _ = act.handler.SetRect(&exact);
                    }
                }
                // SAFETY: Enumerate child windows of our host to scroll Word preview to the top.
                unsafe {
                    let _ = EnumChildWindows(host_hwnd, Some(enum_scroll_top_proc), LPARAM(0));
                }
            }
            continue;
        }
        // SAFETY: Валидный `MSG`, полученный от `GetMessageW`.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unload_active(&mut active);
    PREVIEW_HOST_VISIBLE.store(false, Ordering::Release);
    PREVIEW_HOST_HWND.store(0, Ordering::Release);
    if !host_hwnd.0.is_null() {
        // SAFETY: Уничтожение собственного окна хоста при завершении потока.
        unsafe {
            let _ = DestroyWindow(host_hwnd);
        }
    }
    // SAFETY: Парный вызов к `CoInitializeEx` в том же потоке.
    unsafe {
        CoUninitialize();
    }
}

fn drain_host_commands(
    rx: &mpsc::Receiver<HostCommand>,
    host_hwnd: HWND,
    active: &mut Option<ActiveHandler>,
) {
    let mut pending_cmds = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        pending_cmds.push(cmd);
    }
    if pending_cmds.is_empty() {
        return;
    }

    for cmd in pending_cmds {
        match cmd {
            HostCommand::Hide => {
                unload_active(active);
                hide_host_window(host_hwnd);
            }
            HostCommand::Reposition { screen_rect } => {
                if is_preview_host_visible() && !host_hwnd.0.is_null() {
                    position_host_window(host_hwnd, screen_rect, false);
                    if let Some(act) = active.as_ref() {
                        let client_rc = RECT {
                            left: 0,
                            top: 0,
                            right: (screen_rect.right - screen_rect.left).max(1),
                            bottom: (screen_rect.bottom - screen_rect.top).max(1),
                        };
                        // SAFETY: Вызов `IPreviewHandler::SetRect` из STA-потока с валидным RECT.
                        unsafe {
                            let _ = act.handler.SetRect(&client_rc);
                        }
                    }
                }
            }
            HostCommand::Show {
                gen,
                owner_hwnd,
                path,
                screen_rect,
                on_failed,
            } => {
                if gen != current_preview_gen() {
                    continue;
                }

                unload_active(active);
                if host_hwnd.0.is_null() {
                    on_failed(gen, path);
                    continue;
                }

                if owner_hwnd != 0 {
                    // SAFETY: Привязка owned-окна к актуальному `QUICKLOOK_HWND`.
                    unsafe {
                        let _ = SetWindowLongPtrW(host_hwnd, GWLP_HWNDPARENT, owner_hwnd);
                    }
                }

                // Показываем host_hwnd ДО вызова SetWindow / DoPreview: некоторые Office Previewer
                // (например POWERPNT.EXE) требуют видимое окно-контейнер при инициализации.
                ensure_host_noactivate(host_hwnd);
                position_host_window(host_hwnd, screen_rect, true);

                match init_and_preview(host_hwnd, &path, screen_rect) {
                    Some((handler, client_rect)) => {
                        if gen != current_preview_gen() {
                            // SAFETY: Пользователь уже переключился на другой файл; выгружаем устаревший превьюер.
                            unsafe {
                                let _ = handler.Unload();
                            }
                            hide_host_window(host_hwnd);
                            continue;
                        }
                        position_host_window(host_hwnd, screen_rect, true);
                        // SAFETY: Принудительно обновляем окно хоста (без лишнего SetRect, чтобы Word не сбивал скролл).
                        unsafe {
                            let _ = UpdateWindow(host_hwnd);
                        }
                        // После безопасного неактивного показа снимаем WS_EX_NOACTIVATE,
                        // чтобы скролл тачпада Synaptics и клики работали внутри Word-превью.
                        clear_host_noactivate(host_hwnd);
                        PREVIEW_HOST_VISIBLE.store(true, Ordering::Release);
                        *active = Some(ActiveHandler {
                            handler,
                            client_rect,
                        });
                        schedule_scroll_to_top(host_hwnd);
                    }
                    None => {
                        hide_host_window(host_hwnd);
                        if gen == current_preview_gen() {
                            on_failed(gen, path);
                        }
                    }
                }
            }
        }
    }
}

fn unload_active(active: &mut Option<ActiveHandler>) {
    if let Some(act) = active.take() {
        // SAFETY: `act.handler` создан на этом STA-потоке; сбрасываем site и выгружаем превьюер.
        unsafe {
            if let Ok(with_site) = act.handler.cast::<IObjectWithSite>() {
                let _ = with_site.SetSite(None);
            }
            let _ = act.handler.Unload();
        }
    }
}

fn hide_host_window(host_hwnd: HWND) {
    PREVIEW_HOST_VISIBLE.store(false, Ordering::Release);
    SCROLL_TOP_PASSES.store(0, Ordering::Release);
    if !host_hwnd.0.is_null() {
        ensure_host_noactivate(host_hwnd);
        // SAFETY: Cancel any pending scroll-top timer and hide our host window.
        unsafe {
            let _ = KillTimer(host_hwnd, SCROLL_TOP_TIMER_ID);
            let _ = ShowWindow(host_hwnd, SW_HIDE);
        }
    }
}

fn ensure_host_noactivate(hwnd: HWND) {
    // SAFETY: Добавление WS_EX_NOACTIVATE на собственное окно-контейнер.
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let flag = WS_EX_NOACTIVATE.0 as isize;
        if (ex_style & flag) == 0 {
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style | flag);
        }
    }
}

fn clear_host_noactivate(hwnd: HWND) {
    // SAFETY: Снятие WS_EX_NOACTIVATE после показа, чтобы скролл тачпада попадал в документ.
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let flag = WS_EX_NOACTIVATE.0 as isize;
        if (ex_style & flag) != 0 {
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style & !flag);
        }
    }
}

fn position_host_window(host_hwnd: HWND, rect: RECT, show: bool) {
    let w = (rect.right - rect.left).max(1);
    let h = (rect.bottom - rect.top).max(1);
    // НЕ ставим SWP_NOZORDER: окно хоста обязано встать поверх QUICKLOOK_HWND!
    let mut flags = SWP_NOACTIVATE;
    if show {
        flags |= SWP_SHOWWINDOW;
    }
    // SAFETY: Позиционирование собственного owned popup-окна поверх QuickLook без активации.
    unsafe {
        let _ = SetWindowPos(
            host_hwnd,
            HWND_TOPMOST,
            rect.left,
            rect.top,
            w,
            h,
            flags,
        );
    }
}

#[derive(Clone, Copy)]
enum InitMethod {
    Stream,
    File,
    Item,
}

fn init_and_preview(
    host_hwnd: HWND,
    path: &Path,
    screen_rect: RECT,
) -> Option<(IPreviewHandler, RECT)> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let clsid = find_preview_handler_clsid(&ext)?;

    let mut client_rc = RECT {
        left: 0,
        top: 0,
        right: (screen_rect.right - screen_rect.left).max(1),
        bottom: (screen_rect.bottom - screen_rect.top).max(1),
    };
    // SAFETY: Query exact client rect of `host_hwnd` after positioning.
    unsafe {
        let mut actual_rc = RECT::default();
        if GetClientRect(host_hwnd, &mut actual_rc).is_ok()
            && actual_rc.right > actual_rc.left
            && actual_rc.bottom > actual_rc.top
        {
            client_rc = actual_rc;
        }
    }

    // PowerPoint и Excel Previewer отклоняют анонимный IStream без имени файла — им нужен IInitializeWithFile.
    // Для Word пробуем сначала Stream (не блокирует файл), а при сбое делаем повторную попытку с File/Item.
    let order = if matches!(ext.as_str(), "ppt" | "pptx" | "xls" | "xlsx") {
        [InitMethod::File, InitMethod::Item, InitMethod::Stream]
    } else {
        [InitMethod::Stream, InitMethod::File, InitMethod::Item]
    };

    let clean_path = prepare_clean_preview_path(path);

    let mut errors = Vec::new();
    for method in order {
        match try_start_handler(&clsid, host_hwnd, &clean_path, &client_rc, method) {
            Ok(handler) => return Some((handler, client_rc)),
            Err(err) => errors.push(err),
        }
    }

    log_host_failure(&format!(
        "Failed all init methods for {:?}: {}",
        path,
        errors.join(" | ")
    ));
    None
}

#[implement(IPreviewHandlerFrame)]
struct QuickLookPreviewFrame;

impl IPreviewHandlerFrame_Impl for QuickLookPreviewFrame_Impl {
    fn GetWindowContext(&self) -> windows::core::Result<PREVIEWHANDLERFRAMEINFO> {
        let accels = [
            ACCEL {
                fVirt: FVIRTKEY,
                key: VK_SPACE.0,
                cmd: 1,
            },
            ACCEL {
                fVirt: FVIRTKEY,
                key: VK_ESCAPE.0,
                cmd: 2,
            },
        ];
        // SAFETY: `accels` — валидный локальный срез из 2 записей; вызывающий COM-превьюер
        // сам освобождает возвращённый `HACCEL` через `DestroyAcceleratorTable`.
        let haccel = unsafe { CreateAcceleratorTableW(&accels)? };
        Ok(PREVIEWHANDLERFRAMEINFO {
            haccel,
            cAccelEntries: accels.len() as u32,
        })
    }

    fn TranslateAccelerator(&self, pmsg: *const MSG) -> windows::core::Result<()> {
        if !pmsg.is_null() {
            // SAFETY: `pmsg` передан COM-вызовом и проверен на `null`.
            let msg = unsafe { *pmsg };
            if msg.message == WM_KEYDOWN
                && (msg.wParam.0 == VK_SPACE.0 as usize || msg.wParam.0 == VK_ESCAPE.0 as usize)
                && is_quicklook_open()
            {
                trigger_quicklook_close_from_window();
                return Ok(());
            }
        }
        Err(Error::from(S_FALSE))
    }
}

fn try_start_handler(
    clsid: &GUID,
    host_hwnd: HWND,
    path: &Path,
    client_rc: &RECT,
    method: InitMethod,
) -> Result<IPreviewHandler, String> {
    // SAFETY: Создание нового COM-экземпляра `IPreviewHandler` на STA-потоке.
    let handler: IPreviewHandler = unsafe {
        CoCreateInstance(clsid, None, CLSCTX_LOCAL_SERVER)
            .or_else(|_| CoCreateInstance(clsid, None, CLSCTX_LOCAL_SERVER | CLSCTX_INPROC_SERVER))
            .map_err(|e| format!("CoCreateInstance: {e:?}"))?
    };

    if let Ok(with_site) = handler.cast::<IObjectWithSite>() {
        let frame_unk: IUnknown = IPreviewHandlerFrame::from(QuickLookPreviewFrame).into();
        // SAFETY: Передаём `IPreviewHandlerFrame` site для перехвата Space/Esc из Word preview.
        unsafe {
            let _ = with_site.SetSite(&frame_unk);
        }
    }

    initialize_with_method(&handler, path, method)?;

    // При быстром перелистывании WINWORD.EXE может вернуть RPC_E_CALL_REJECTED (0x80010001) —
    // делаем до 3 коротких повторов перед отказом.
    const RPC_E_CALL_REJECTED: i32 = 0x8001_0001u32 as i32;
    let mut set_ok = Err(String::new());
    for attempt in 0..4 {
        // SAFETY: Вызов `SetWindow` для инициализированного `IPreviewHandler`.
        match unsafe { handler.SetWindow(host_hwnd, client_rc) } {
            Ok(()) => {
                set_ok = Ok(());
                break;
            }
            Err(e) if e.code().0 == RPC_E_CALL_REJECTED && attempt < 3 => {
                std::thread::sleep(std::time::Duration::from_millis(120));
            }
            Err(e) => {
                set_ok = Err(format!("SetWindow: {e:?}"));
                break;
            }
        }
    }
    if let Err(e) = set_ok {
        // SAFETY: Выгрузка при ошибке SetWindow.
        unsafe {
            let _ = handler.Unload();
        }
        return Err(e);
    }

    let mut preview_ok = Err(String::new());
    for attempt in 0..4 {
        // SAFETY: Вызов `DoPreview` для инициализированного `IPreviewHandler`.
        match unsafe { handler.DoPreview() } {
            Ok(()) => {
                preview_ok = Ok(());
                break;
            }
            Err(e) if e.code().0 == RPC_E_CALL_REJECTED && attempt < 3 => {
                std::thread::sleep(std::time::Duration::from_millis(120));
            }
            Err(e) => {
                preview_ok = Err(format!("DoPreview: {e:?}"));
                break;
            }
        }
    }
    if let Err(e) = preview_ok {
        // SAFETY: Выгрузка при ошибке DoPreview.
        unsafe {
            let _ = handler.Unload();
        }
        return Err(e);
    }

    Ok(handler)
}

fn initialize_with_method(
    handler: &IPreviewHandler,
    path: &Path,
    method: InitMethod,
) -> Result<(), String> {
    let clean_str = path.to_string_lossy();
    let clean = clean_str.strip_prefix(r"\\?\").unwrap_or(&clean_str);
    let hpath = HSTRING::from(clean);

    match method {
        InitMethod::Stream => {
            let init_stream: IInitializeWithStream = handler
                .cast()
                .map_err(|e| format!("QI IInitializeWithStream: {e:?}"))?;
            let meta = std::fs::metadata(path).map_err(|e| format!("metadata: {e}"))?;
            if meta.len() > MAX_STREAM_FILE_BYTES {
                return Err("file exceeds stream limit".to_string());
            }
            let bytes = std::fs::read(path).map_err(|e| format!("read: {e}"))?;
            let stream =
                create_hglobal_stream(&bytes).ok_or_else(|| "CreateStreamOnHGlobal".to_string())?;
            // SAFETY: Валидный `IStream` в памяти, переданный обработчику в режиме чтения.
            unsafe {
                init_stream
                    .Initialize(&stream, STGM_READ.0)
                    .map_err(|e| format!("Stream::Initialize: {e:?}"))
            }
        }
        InitMethod::File => {
            let init_file: IInitializeWithFile = handler
                .cast()
                .map_err(|e| format!("QI IInitializeWithFile: {e:?}"))?;
            // SAFETY: Валидный `HSTRING` пути к файлу.
            unsafe {
                init_file
                    .Initialize(&hpath, STGM_READ.0)
                    .map_err(|e| format!("File::Initialize: {e:?}"))
            }
        }
        InitMethod::Item => {
            let init_item: IInitializeWithItem = handler
                .cast()
                .map_err(|e| format!("QI IInitializeWithItem: {e:?}"))?;
            // SAFETY: Создание `IShellItem` по валидному пути и передача в `IInitializeWithItem`.
            unsafe {
                let item: IShellItem = SHCreateItemFromParsingName(&hpath, None)
                    .map_err(|e| format!("SHCreateItemFromParsingName: {e:?}"))?;
                init_item
                    .Initialize(&item, STGM_READ.0)
                    .map_err(|e| format!("Item::Initialize: {e:?}"))
            }
        }
    }
}

fn create_hglobal_stream(bytes: &[u8]) -> Option<windows::Win32::System::Com::IStream> {
    if bytes.is_empty() {
        return None;
    }
    // SAFETY: Выделение HGLOBAL, копирование байтов и передача владения `CreateStreamOnHGlobal(..., true)`.
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?;
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        let _ = GlobalUnlock(hmem);
        match CreateStreamOnHGlobal(hmem, true) {
            Ok(stm) => Some(stm),
            Err(_) => {
                let _ = GlobalFree(hmem);
                None
            }
        }
    }
}

fn create_host_window() -> HWND {
    let class_name: Vec<u16> = "ExplorerTagsPreviewHostWnd\0".encode_utf16().collect();
    // SAFETY: Регистрация класса окна и создание скрытого owned-окна без активации.
    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let bg_brush = CreateSolidBrush(COLORREF(0x00121010));
        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hinstance.into(),
            hbrBackground: bg_brush,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            100,
            100,
            None,
            None,
            hinstance,
            None,
        )
        .unwrap_or(HWND::default())
    }
}

fn schedule_scroll_to_top(host_hwnd: HWND) {
    SCROLL_TOP_PASSES.store(2, Ordering::Release);
    // SAFETY: Non-blocking timer on our own STA host HWND to reset Word scroll to top.
    unsafe {
        let _ = SetTimer(host_hwnd, SCROLL_TOP_TIMER_ID, 150, None);
    }
}

unsafe extern "system" fn enum_scroll_top_proc(child: HWND, _lparam: LPARAM) -> BOOL {
    let _ = PostMessageW(child, WM_VSCROLL, WPARAM(SB_TOP.0 as usize), LPARAM(0));
    let _ = PostMessageW(child, WM_HSCROLL, WPARAM(SB_LEFT.0 as usize), LPARAM(0));
    let up_wheel = ((1200i16 as u16) as usize) << 16;
    let _ = PostMessageW(child, WM_MOUSEWHEEL, WPARAM(up_wheel), LPARAM(0));
    BOOL(1)
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_KEYDOWN
        && (wparam.0 == VK_SPACE.0 as usize || wparam.0 == VK_ESCAPE.0 as usize)
        && is_quicklook_open()
    {
        trigger_quicklook_close_from_window();
        return LRESULT(0);
    }
    // SAFETY: Стандартная обработка сообщений Win32 для контейнера IPreviewHandler.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
