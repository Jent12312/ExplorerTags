use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{mpsc, OnceLock};
use std::time::Instant;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, GetAvailableCoreWebView2BrowserVersionString,
    ICoreWebView2, ICoreWebView2Controller, ICoreWebView2Controller2, ICoreWebView2Environment,
    ICoreWebView2EnvironmentOptions, ICoreWebView2Settings7, ICoreWebView2_3, COREWEBVIEW2_COLOR,
    COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN,
    COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN, COREWEBVIEW2_PDF_TOOLBAR_ITEMS,
    COREWEBVIEW2_PDF_TOOLBAR_ITEMS_BOOKMARKS, COREWEBVIEW2_PDF_TOOLBAR_ITEMS_FIT_PAGE,
    COREWEBVIEW2_PDF_TOOLBAR_ITEMS_FULL_SCREEN, COREWEBVIEW2_PDF_TOOLBAR_ITEMS_MORE_SETTINGS,
    COREWEBVIEW2_PDF_TOOLBAR_ITEMS_PAGE_LAYOUT, COREWEBVIEW2_PDF_TOOLBAR_ITEMS_PAGE_SELECTOR,
    COREWEBVIEW2_PDF_TOOLBAR_ITEMS_PRINT, COREWEBVIEW2_PDF_TOOLBAR_ITEMS_ROTATE,
    COREWEBVIEW2_PDF_TOOLBAR_ITEMS_SAVE, COREWEBVIEW2_PDF_TOOLBAR_ITEMS_SAVE_AS,
    COREWEBVIEW2_PDF_TOOLBAR_ITEMS_SEARCH, COREWEBVIEW2_PDF_TOOLBAR_ITEMS_ZOOM_IN,
    COREWEBVIEW2_PDF_TOOLBAR_ITEMS_ZOOM_OUT,
};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NavigationCompletedEventHandler,
    WebMessageReceivedEventHandler,
};
use windows::core::{w, Interface, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::CreateSolidBrush;
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_SPACE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowLongPtrW, KillTimer, PostThreadMessageW, RegisterClassW, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, GWLP_HWNDPARENT, GWL_EXSTYLE, HWND_TOPMOST, MSG,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_APP, WM_KEYDOWN, WM_TIMER, WNDCLASSW,
    WS_CLIPCHILDREN, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::keyboard_hook::{is_quicklook_open, trigger_quicklook_close_from_window};
use super::worker::current_preview_gen;

const WM_WV_COMMAND: u32 = WM_APP + 43;
const WM_WV_INIT_PROGRESS: u32 = WM_APP + 44;
const IDLE_TIMER_ID: usize = 9001;
const REVEAL_TIMER_ID: usize = 9002;
const IDLE_TIMER_INTERVAL_MS: u32 = 30_000;
const REVEAL_SAFETY_MS: u32 = 250;
const IDLE_UNLOAD_SECS: u64 = 180;

static WEBVIEW_HOST_HWND: AtomicIsize = AtomicIsize::new(0);
static WEBVIEW_HOST_VISIBLE: AtomicBool = AtomicBool::new(false);
static WEBVIEW_RUNTIME_FAILED: AtomicBool = AtomicBool::new(false);
static WEBVIEW_AVAILABLE: OnceLock<bool> = OnceLock::new();

pub fn webview_host_hwnd() -> HWND {
    HWND(WEBVIEW_HOST_HWND.load(Ordering::Acquire) as *mut _)
}

pub fn is_webview_host_visible() -> bool {
    WEBVIEW_HOST_VISIBLE.load(Ordering::Acquire)
}

pub fn is_webview_available() -> bool {
    if WEBVIEW_RUNTIME_FAILED.load(Ordering::Acquire) {
        return false;
    }
    *WEBVIEW_AVAILABLE.get_or_init(|| {
        let mut version_ptr = PWSTR::null();
        // SAFETY: `version_ptr` receives a CoTaskMem-allocated string that we free below.
        let ok = unsafe {
            GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version_ptr).is_ok()
        };
        let has_version = ok && !version_ptr.is_null();
        if !version_ptr.is_null() {
            // SAFETY: Allocated by `GetAvailableCoreWebView2BrowserVersionString`.
            unsafe {
                CoTaskMemFree(Some(version_ptr.0 as *const _));
            }
        }
        has_version
    })
}

#[derive(Clone, Debug)]
pub enum WebViewContent {
    Html {
        html: String,
        virtual_folder: Option<PathBuf>,
    },
    VirtualFileUrl {
        folder: PathBuf,
        url_path: String,
    },
}

enum WvCommand {
    Show {
        gen: u64,
        owner_hwnd: isize,
        path: PathBuf,
        screen_rect: RECT,
        content: WebViewContent,
        on_failed: Box<dyn FnOnce(u64, PathBuf) + Send>,
    },
    #[allow(dead_code)]
    Reposition {
        screen_rect: RECT,
    },
    Hide,
}

#[derive(Clone)]
pub struct WebViewHostController {
    tx: mpsc::Sender<WvCommand>,
    thread_id: std::sync::Arc<AtomicU32>,
}

impl WebViewHostController {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel::<WvCommand>();
        let thread_id = std::sync::Arc::new(AtomicU32::new(0));
        let tid_clone = std::sync::Arc::clone(&thread_id);

        std::thread::Builder::new()
            .name("ExplorerTags-WebViewHost".to_string())
            .spawn(move || run_wv_sta_loop(rx, tid_clone))
            .ok();

        Self { tx, thread_id }
    }

    fn wake(&self) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            // SAFETY: `tid` is the active Win32 STA thread ID running `GetMessageW`.
            unsafe {
                let _ = PostThreadMessageW(tid, WM_WV_COMMAND, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn show(
        &self,
        gen: u64,
        owner_hwnd: HWND,
        path: PathBuf,
        screen_rect: RECT,
        content: WebViewContent,
        on_failed: Box<dyn FnOnce(u64, PathBuf) + Send>,
    ) {
        let _ = self.tx.send(WvCommand::Show {
            gen,
            owner_hwnd: owner_hwnd.0 as isize,
            path,
            screen_rect,
            content,
            on_failed,
        });
        self.wake();
    }

    #[allow(dead_code)]
    pub fn reposition(&self, screen_rect: RECT) {
        let _ = self.tx.send(WvCommand::Reposition { screen_rect });
        self.wake();
    }

    pub fn hide(&self) {
        let _ = self.tx.send(WvCommand::Hide);
        self.wake();
    }
}

struct PendingShow {
    gen: u64,
    owner_hwnd: isize,
    path: PathBuf,
    screen_rect: RECT,
    content: WebViewContent,
    on_failed: Option<Box<dyn FnOnce(u64, PathBuf) + Send>>,
}

struct WvRuntimeState {
    host_hwnd: HWND,
    sta_tid: u32,
    initializing: bool,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    pending_show: Option<PendingShow>,
    pending_reveal: Option<(u64, RECT)>,
    last_hidden_at: Option<Instant>,
    accel_token: i64,
}

impl WvRuntimeState {
    fn unload_webview(&mut self) {
        if let Some(ctrl) = self.controller.take() {
            // SAFETY: `ctrl` was created on this STA thread; closing releases `msedgewebview2.exe`.
            unsafe {
                let _ = ctrl.Close();
            }
        }
        self.webview = None;
        self.initializing = false;
        self.pending_reveal = None;
        self.accel_token = 0;
    }
}

fn webview_user_data_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    let dir = PathBuf::from(base).join("ExplorerTags").join("WebView2");
    let _ = std::fs::create_dir_all(&dir);
    Some(dir)
}

fn run_wv_sta_loop(rx: mpsc::Receiver<WvCommand>, tid_out: std::sync::Arc<AtomicU32>) {
    // SAFETY: Initialize STA COM once for the WebView2 host thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    // SAFETY: `GetCurrentThreadId` has no preconditions.
    let sta_tid = unsafe { GetCurrentThreadId() };
    tid_out.store(sta_tid, Ordering::Release);

    let host_hwnd = create_wv_host_window();
    WEBVIEW_HOST_HWND.store(host_hwnd.0 as isize, Ordering::Release);

    if !host_hwnd.0.is_null() {
        // SAFETY: Periodic timer on own HWND to auto-unload WebView2 after idle timeout.
        unsafe {
            let _ = SetTimer(host_hwnd, IDLE_TIMER_ID, IDLE_TIMER_INTERVAL_MS, None);
        }
    }

    let state = Rc::new(RefCell::new(WvRuntimeState {
        host_hwnd,
        sta_tid,
        initializing: false,
        controller: None,
        webview: None,
        pending_show: None,
        pending_reveal: None,
        last_hidden_at: None,
        accel_token: 0,
    }));

    let mut msg = MSG::default();
    loop {
        drain_wv_commands(&rx, &state);

        // SAFETY: Standard Win32 STA message pump required by WebView2 COM callbacks.
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        if msg.message == WM_WV_COMMAND {
            drain_wv_commands(&rx, &state);
            continue;
        }
        if msg.message == WM_WV_INIT_PROGRESS {
            apply_pending_if_ready(&state);
            continue;
        }
        if msg.message == WM_TIMER && msg.wParam.0 == REVEAL_TIMER_ID {
            reveal_pending_webview(&state);
            continue;
        }
        if msg.message == WM_TIMER && msg.wParam.0 == IDLE_TIMER_ID {
            let mut st = state.borrow_mut();
            if !is_webview_host_visible() && st.controller.is_some() {
                if let Some(hidden_at) = st.last_hidden_at {
                    if hidden_at.elapsed().as_secs() >= IDLE_UNLOAD_SECS {
                        st.unload_webview();
                        st.last_hidden_at = None;
                    }
                }
            }
            continue;
        }

        // SAFETY: Valid `MSG` returned by `GetMessageW`.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if !host_hwnd.0.is_null() {
        // SAFETY: Stop idle timer and destroy own host window on shutdown.
        unsafe {
            let _ = KillTimer(host_hwnd, IDLE_TIMER_ID);
        }
    }
    state.borrow_mut().unload_webview();
    WEBVIEW_HOST_VISIBLE.store(false, Ordering::Release);
    WEBVIEW_HOST_HWND.store(0, Ordering::Release);
    if !host_hwnd.0.is_null() {
        // SAFETY: Destroy own HWND created on this thread.
        unsafe {
            let _ = DestroyWindow(host_hwnd);
        }
    }
    // SAFETY: Paired with `CoInitializeEx` on this thread.
    unsafe {
        CoUninitialize();
    }
}

fn drain_wv_commands(rx: &mpsc::Receiver<WvCommand>, state: &Rc<RefCell<WvRuntimeState>>) {
    let mut cmds = Vec::new();
    while let Ok(c) = rx.try_recv() {
        cmds.push(c);
    }
    for cmd in cmds {
        match cmd {
            WvCommand::Hide => {
                let mut st = state.borrow_mut();
                st.pending_show = None;
                hide_wv_window(&mut st);
            }
            WvCommand::Reposition { screen_rect } => {
                let st = state.borrow();
                if is_webview_host_visible() && !st.host_hwnd.0.is_null() {
                    position_wv_window(st.host_hwnd, screen_rect, false);
                    if let Some(ctrl) = st.controller.as_ref() {
                        let bounds = RECT {
                            left: 0,
                            top: 0,
                            right: (screen_rect.right - screen_rect.left).max(1),
                            bottom: (screen_rect.bottom - screen_rect.top).max(1),
                        };
                        // SAFETY: Valid `ICoreWebView2Controller` on its STA thread.
                        unsafe {
                            let _ = ctrl.SetBounds(bounds);
                        }
                    }
                }
            }
            WvCommand::Show {
                gen,
                owner_hwnd,
                path,
                screen_rect,
                content,
                on_failed,
            } => {
                if gen != current_preview_gen() {
                    continue;
                }
                if !is_webview_available() || state.borrow().host_hwnd.0.is_null() {
                    on_failed(gen, path);
                    continue;
                }

                {
                    let mut st = state.borrow_mut();
                    st.last_hidden_at = None;
                    st.pending_show = Some(PendingShow {
                        gen,
                        owner_hwnd,
                        path,
                        screen_rect,
                        content,
                        on_failed: Some(on_failed),
                    });
                }

                if state.borrow().webview.is_some() && state.borrow().controller.is_some() {
                    apply_pending_if_ready(state);
                } else if !state.borrow().initializing {
                    start_async_webview_init(state);
                }
            }
        }
    }
}

fn start_async_webview_init(state: &Rc<RefCell<WvRuntimeState>>) {
    let host_hwnd = {
        let mut st = state.borrow_mut();
        if st.initializing {
            return;
        }
        st.initializing = true;
        st.host_hwnd
    };

    let Some(user_data) = webview_user_data_dir() else {
        fail_pending_init(state);
        return;
    };
    let h_user_data = HSTRING::from(user_data.to_string_lossy().as_ref());
    let state_env = Rc::clone(state);

    let env_handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |res, env_opt: Option<ICoreWebView2Environment>| {
            if res.is_err() || env_opt.is_none() {
                fail_pending_init(&state_env);
                return Ok(());
            }
            let env = env_opt.unwrap();
            let state_ctrl = Rc::clone(&state_env);

            let ctrl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                move |ctrl_res, ctrl_opt: Option<ICoreWebView2Controller>| {
                    if ctrl_res.is_err() || ctrl_opt.is_none() {
                        fail_pending_init(&state_ctrl);
                        return Ok(());
                    }
                    let ctrl = ctrl_opt.unwrap();
                    // SAFETY: Query `CoreWebView2` and attach `AcceleratorKeyPressed` on STA thread.
                    let webview_res = unsafe { ctrl.CoreWebView2() };
                    let Ok(webview) = webview_res else {
                        fail_pending_init(&state_ctrl);
                        return Ok(());
                    };

                    // SAFETY: Configure settings, dark background, navigation reveal, and accelerator handler.
                    unsafe {
                        if let Ok(ctrl2) = ctrl.cast::<ICoreWebView2Controller2>() {
                            let _ = ctrl2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                                A: 255,
                                R: 16,
                                G: 16,
                                B: 18,
                            });
                        }
                        if let Ok(settings) = webview.Settings() {
                            let _ = settings.SetAreDefaultContextMenusEnabled(true);
                            let _ = settings.SetIsStatusBarEnabled(false);
                            let _ = settings.SetAreDevToolsEnabled(false);
                            let _ = settings.SetIsWebMessageEnabled(true);
                            if let Ok(settings7) = settings.cast::<ICoreWebView2Settings7>() {
                                let hidden_pdf_items = COREWEBVIEW2_PDF_TOOLBAR_ITEMS(
                                    COREWEBVIEW2_PDF_TOOLBAR_ITEMS_SAVE.0
                                        | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_PRINT.0
                                        | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_SAVE_AS.0
                                        | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_ZOOM_IN.0
                                        | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_ZOOM_OUT.0
                                        | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_ROTATE.0
                                        | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_FIT_PAGE.0
                                        | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_PAGE_LAYOUT.0
                                        | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_BOOKMARKS.0
                                        | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_PAGE_SELECTOR.0
                                        | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_SEARCH.0
                                        | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_FULL_SCREEN.0
                                        | COREWEBVIEW2_PDF_TOOLBAR_ITEMS_MORE_SETTINGS.0,
                                );
                                let _ = settings7.SetHiddenPdfToolbarItems(hidden_pdf_items);
                            }
                        }

                        let mut msg_token = Default::default();
                        let msg_handler = WebMessageReceivedEventHandler::create(Box::new(
                            move |_sender, args_opt| {
                                if let Some(args) = args_opt {
                                    let mut msg_pwstr = PWSTR::null();
                                    if args.TryGetWebMessageAsString(&mut msg_pwstr).is_ok()
                                        && !msg_pwstr.is_null()
                                    {
                                        let text = msg_pwstr.to_string().unwrap_or_default();
                                        CoTaskMemFree(Some(msg_pwstr.0 as *const _));
                                        if text == "ql:close" && is_quicklook_open() {
                                            trigger_quicklook_close_from_window();
                                        }
                                    }
                                }
                                Ok(())
                            },
                        ));
                        let _ = webview.add_WebMessageReceived(&msg_handler, &mut msg_token);

                        let key_bridge_script = w!(
                            "(function(){if(window.__etQlKeysInstalled)return;window.__etQlKeysInstalled=true;window.addEventListener('keydown',function(e){if(e.code!=='Space'&&e.code!=='Escape')return;var el=document.activeElement;var tag=el&&el.tagName?el.tagName.toUpperCase():'';if(tag==='INPUT'||tag==='TEXTAREA'||tag==='SELECT'||(el&&el.isContentEditable))return;e.preventDefault();e.stopPropagation();if(window.chrome&&window.chrome.webview){window.chrome.webview.postMessage('ql:close');}},true);})();"
                        );
                        let script_done = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(
                            Box::new(|_, _| Ok(())),
                        );
                        let _ = webview.AddScriptToExecuteOnDocumentCreated(
                            key_bridge_script,
                            &script_done,
                        );
                        let mut nav_token = Default::default();
                        let state_nav = Rc::clone(&state_ctrl);
                        let nav_handler = NavigationCompletedEventHandler::create(Box::new(
                            move |_sender, _args| {
                                reveal_pending_webview(&state_nav);
                                Ok(())
                            },
                        ));
                        let _ = webview.add_NavigationCompleted(&nav_handler, &mut nav_token);

                        let mut token = Default::default();
                        let accel_handler = AcceleratorKeyPressedEventHandler::create(Box::new(
                            move |_sender, args_opt| {
                                if let Some(args) = args_opt {
                                    let mut kind = Default::default();
                                    let mut vk = 0u32;
                                    let ok_kind = args.KeyEventKind(&mut kind).is_ok();
                                    let ok_vk = args.VirtualKey(&mut vk).is_ok();
                                    let is_down = kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                                        || kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN;
                                    if ok_kind
                                        && ok_vk
                                        && is_down
                                        && (vk == VK_ESCAPE.0 as u32 || vk == VK_SPACE.0 as u32)
                                        && is_quicklook_open()
                                    {
                                        let _ = args.SetHandled(true);
                                        trigger_quicklook_close_from_window();
                                    }
                                }
                                Ok(())
                            },
                        ));
                        let _ = ctrl.add_AcceleratorKeyPressed(&accel_handler, &mut token);
                        let mut st = state_ctrl.borrow_mut();
                        st.accel_token = token.value;
                        st.controller = Some(ctrl);
                        st.webview = Some(webview);
                        st.initializing = false;
                        let tid = st.sta_tid;
                        drop(st);
                        if tid != 0 {
                            let _ = PostThreadMessageW(tid, WM_WV_INIT_PROGRESS, WPARAM(0), LPARAM(0));
                        }
                    }
                    Ok(())
                },
            ));

            // SAFETY: Create controller bound to our `host_hwnd` on STA thread.
            unsafe {
                if env
                    .CreateCoreWebView2Controller(host_hwnd, &ctrl_handler)
                    .is_err()
                {
                    fail_pending_init(&state_env);
                }
            }
            Ok(())
        },
    ));

    let env_opts: ICoreWebView2EnvironmentOptions = {
        let opts = CoreWebView2EnvironmentOptions::default();
        // SAFETY: Setting `--autoplay-policy=no-user-gesture-required` before creating environment.
        unsafe {
            opts.set_additional_browser_arguments(
                "--autoplay-policy=no-user-gesture-required".to_string(),
            );
        }
        opts.into()
    };

    // SAFETY: Initialize WebView2 environment asynchronously on STA thread with autoplay policy.
    unsafe {
        if CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &h_user_data,
            &env_opts,
            &env_handler,
        )
        .is_err()
        {
            fail_pending_init(state);
        }
    }
}

fn fail_pending_init(state: &Rc<RefCell<WvRuntimeState>>) {
    WEBVIEW_RUNTIME_FAILED.store(true, Ordering::Release);
    let pending = {
        let mut st = state.borrow_mut();
        st.initializing = false;
        st.pending_show.take()
    };
    if let Some(mut p) = pending {
        if p.gen == current_preview_gen() {
            if let Some(cb) = p.on_failed.take() {
                cb(p.gen, p.path);
            }
        }
    }
}

fn apply_pending_if_ready(state: &Rc<RefCell<WvRuntimeState>>) {
    let (host_hwnd, pending_opt, ctrl_opt, wv_opt) = {
        let mut st = state.borrow_mut();
        let pending = st.pending_show.take();
        (
            st.host_hwnd,
            pending,
            st.controller.clone(),
            st.webview.clone(),
        )
    };

    let Some(mut pending) = pending_opt else {
        return;
    };
    if pending.gen != current_preview_gen() {
        return;
    }
    let (Some(ctrl), Some(wv)) = (ctrl_opt, wv_opt) else {
        if let Some(cb) = pending.on_failed.take() {
            cb(pending.gen, pending.path);
        }
        return;
    };

    if pending.owner_hwnd != 0 {
        // SAFETY: Attach owned popup to the current `QUICKLOOK_HWND`.
        unsafe {
            let _ = SetWindowLongPtrW(host_hwnd, GWLP_HWNDPARENT, pending.owner_hwnd);
        }
    }

    ensure_wv_noactivate(host_hwnd);
    // Keep WebView2 hidden during navigation so the previous page never flashes briefly!
    WEBVIEW_HOST_VISIBLE.store(false, Ordering::Release);
    position_wv_window(host_hwnd, pending.screen_rect, false);

    let bounds = RECT {
        left: 0,
        top: 0,
        right: (pending.screen_rect.right - pending.screen_rect.left).max(1),
        bottom: (pending.screen_rect.bottom - pending.screen_rect.top).max(1),
    };

    {
        let mut st = state.borrow_mut();
        st.pending_reveal = Some((pending.gen, pending.screen_rect));
    }
    // SAFETY: 250ms safety reveal timer in case `NavigationCompleted` is delayed.
    unsafe {
        let _ = SetTimer(host_hwnd, REVEAL_TIMER_ID, REVEAL_SAFETY_MS, None);
    }

    // SAFETY: Configure WebView2 controller bounds, virtual host mapping, and navigate.
    let nav_ok = unsafe {
        let _ = ctrl.SetBounds(bounds);
        let _ = ctrl.SetIsVisible(false);

        match &pending.content {
            WebViewContent::Html {
                html,
                virtual_folder,
            } => {
                if let Some(folder) = virtual_folder {
                    if let Ok(wv3) = wv.cast::<ICoreWebView2_3>() {
                        let clean = folder.to_string_lossy();
                        let clean_dir = clean.strip_prefix(r"\\?\").unwrap_or(&clean);
                        let hdir = HSTRING::from(clean_dir);
                        let _ = wv3.SetVirtualHostNameToFolderMapping(
                            w!("ql-local.assets"),
                            &hdir,
                            COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
                        );
                    }
                }
                let h_html = HSTRING::from(html.as_str());
                wv.NavigateToString(&h_html).is_ok()
            }
            WebViewContent::VirtualFileUrl { folder, url_path } => {
                if let Ok(wv3) = wv.cast::<ICoreWebView2_3>() {
                    let clean = folder.to_string_lossy();
                    let clean_dir = clean.strip_prefix(r"\\?\").unwrap_or(&clean);
                    let hdir = HSTRING::from(clean_dir);
                    let _ = wv3.SetVirtualHostNameToFolderMapping(
                        w!("ql-local.assets"),
                        &hdir,
                        COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
                    );
                    let h_url = HSTRING::from(url_path.as_str());
                    wv.Navigate(&h_url).is_ok()
                } else {
                    false
                }
            }
        }
    };

    if !nav_ok {
        let mut st = state.borrow_mut();
        hide_wv_window(&mut st);
        drop(st);
        if let Some(cb) = pending.on_failed.take() {
            cb(pending.gen, pending.path);
        }
        return;
    }
}

fn reveal_pending_webview(state: &Rc<RefCell<WvRuntimeState>>) {
    let (host_hwnd, reveal_opt, ctrl_opt) = {
        let mut st = state.borrow_mut();
        (st.host_hwnd, st.pending_reveal.take(), st.controller.clone())
    };
    if !host_hwnd.0.is_null() {
        // SAFETY: Stop safety reveal timer on our own HWND.
        unsafe {
            let _ = KillTimer(host_hwnd, REVEAL_TIMER_ID);
        }
    }
    let Some((gen, rect)) = reveal_opt else {
        return;
    };
    if gen != current_preview_gen() || !is_quicklook_open() {
        return;
    }
    if let Some(ctrl) = ctrl_opt {
        position_wv_window(host_hwnd, rect, true);
        // SAFETY: Reveal controller on STA thread once navigation is ready.
        unsafe {
            let _ = ctrl.SetIsVisible(true);
        }
        clear_wv_noactivate(host_hwnd);
        WEBVIEW_HOST_VISIBLE.store(true, Ordering::Release);
    }
}

fn hide_wv_window(st: &mut WvRuntimeState) {
    WEBVIEW_HOST_VISIBLE.store(false, Ordering::Release);
    st.pending_reveal = None;
    if !st.host_hwnd.0.is_null() {
        // SAFETY: Cancel any pending reveal timer on our own HWND.
        unsafe {
            let _ = KillTimer(st.host_hwnd, REVEAL_TIMER_ID);
        }
    }
    if let Some(wv) = st.webview.as_ref() {
        // SAFETY: Navigate to `about:blank` to stop media playback and release decoded buffers.
        unsafe {
            let _ = wv.Navigate(w!("about:blank"));
        }
    }
    if let Some(ctrl) = st.controller.as_ref() {
        // SAFETY: Hide WebView2 controller cleanly.
        unsafe {
            let _ = ctrl.SetIsVisible(false);
        }
    }
    if !st.host_hwnd.0.is_null() {
        ensure_wv_noactivate(st.host_hwnd);
        // SAFETY: Hide our own host HWND.
        unsafe {
            let _ = ShowWindow(st.host_hwnd, SW_HIDE);
        }
    }
    if st.controller.is_some() {
        st.last_hidden_at = Some(Instant::now());
    }
}

fn ensure_wv_noactivate(hwnd: HWND) {
    // SAFETY: Add `WS_EX_NOACTIVATE` to our own host window.
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let flag = WS_EX_NOACTIVATE.0 as isize;
        if (ex_style & flag) == 0 {
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style | flag);
        }
    }
}

fn clear_wv_noactivate(hwnd: HWND) {
    // SAFETY: Remove `WS_EX_NOACTIVATE` after safe show for native TouchPad scrolling.
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let flag = WS_EX_NOACTIVATE.0 as isize;
        if (ex_style & flag) != 0 {
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style & !flag);
        }
    }
}

fn position_wv_window(host_hwnd: HWND, rect: RECT, show: bool) {
    let w = (rect.right - rect.left).max(1);
    let h = (rect.bottom - rect.top).max(1);
    let mut flags = SWP_NOACTIVATE;
    if show {
        flags |= SWP_SHOWWINDOW;
    }
    // SAFETY: Position our owned popup above `QuickLookWindow` without stealing focus.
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

fn create_wv_host_window() -> HWND {
    let class_name: Vec<u16> = "ExplorerTagsWebViewHostWnd\0".encode_utf16().collect();
    // SAFETY: Register class and create hidden owned popup window for WebView2.
    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let bg_brush = CreateSolidBrush(COLORREF(0x00121010));
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wv_host_wnd_proc),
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

unsafe extern "system" fn wv_host_wnd_proc(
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
    // SAFETY: Standard Win32 default message processing for WebView2 host window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
