use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{mpsc, Mutex};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetAncestor, GetMessageW, GetWindowRect, PostThreadMessageW,
    SetWindowPos, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WindowFromPoint,
    GA_ROOT, HHOOK, MSG, MSLLHOOKSTRUCT, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE,
    SWP_NOZORDER, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE,
    WM_QUIT, WM_RBUTTONDOWN,
};

use crate::explorer_fx::is_explorer_frame_hwnd;

use super::keyboard_hook::{is_quicklook_open, set_quicklook_open};
use super::preview_host::{is_preview_host_visible, preview_host_hwnd};
use super::webview_host::{is_webview_host_visible, webview_host_hwnd};

const WM_MOUSEWHEEL_MSG: u32 = 0x020A;
const WM_MOUSEHWHEEL_MSG: u32 = 0x020E;

static MOUSE_HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);
static MOUSE_HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static QUICKLOOK_HWND: AtomicIsize = AtomicIsize::new(0);
static IS_DRAGGING: AtomicBool = AtomicBool::new(false);
static FULL_BORDERLESS_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct DragState {
    hwnd: isize,
    start_cursor: POINT,
    start_rect: RECT,
}

static DRAG_STATE: Mutex<Option<DragState>> = Mutex::new(None);

type CloseCallback = Box<dyn Fn() + Send + Sync + 'static>;
static ON_MOUSE_CLOSE: Mutex<Option<CloseCallback>> = Mutex::new(None);

type WheelCallback = Box<dyn Fn(i16) + Send + Sync + 'static>;
static ON_MOUSE_WHEEL: Mutex<Option<WheelCallback>> = Mutex::new(None);

pub fn set_quicklook_hwnd_for_mouse(hwnd: HWND) {
    QUICKLOOK_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
}

pub fn set_full_borderless_active(active: bool) {
    FULL_BORDERLESS_ACTIVE.store(active, Ordering::Relaxed);
}

pub fn set_on_mouse_close<F>(cb: F)
where
    F: Fn() + Send + Sync + 'static,
{
    let mut lock = ON_MOUSE_CLOSE.lock().unwrap();
    *lock = Some(Box::new(cb));
}

pub fn set_on_mouse_wheel<F>(cb: F)
where
    F: Fn(i16) + Send + Sync + 'static,
{
    let mut lock = ON_MOUSE_WHEEL.lock().unwrap();
    *lock = Some(Box::new(cb));
}

pub fn dispatch_mouse_wheel(delta: i16) {
    if delta != 0 {
        if let Ok(lock) = ON_MOUSE_WHEEL.lock() {
            if let Some(cb) = lock.as_ref() {
                cb(delta);
            }
        }
    }
}

pub fn start_mouse_hook() -> Result<(), String> {
    if MOUSE_HOOK_THREAD_ID.load(Ordering::Acquire) != 0 {
        return Ok(());
    }

    let (tx, rx) = mpsc::sync_channel::<Result<(), String>>(1);
    std::thread::Builder::new()
        .name("ExplorerTags-MouseHook".to_string())
        .spawn(move || {
            // SAFETY: Установка глобального WH_MOUSE_LL хука на выделенном Win32-потоке.
            let hook = match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), None, 0) } {
                Ok(h) => h,
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    return;
                }
            };

            // SAFETY: `GetCurrentThreadId` не имеет предусловий.
            let tid = unsafe { GetCurrentThreadId() };
            MOUSE_HOOK_HANDLE.store(hook.0 as isize, Ordering::SeqCst);
            MOUSE_HOOK_THREAD_ID.store(tid, Ordering::SeqCst);
            let _ = tx.send(Ok(()));

            let mut msg = MSG::default();
            loop {
                // SAFETY: Стандартный цикл выборки сообщений выделенного Win32-потока хука.
                let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                if ret.0 <= 0 {
                    break;
                }
                // SAFETY: `msg` получен от `GetMessageW`.
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            MOUSE_HOOK_THREAD_ID.store(0, Ordering::SeqCst);
            let prev = MOUSE_HOOK_HANDLE.swap(0, Ordering::SeqCst);
            if prev != 0 {
                // SAFETY: `prev` — валидный HHOOK, установленный на этом потоке.
                unsafe {
                    let _ = UnhookWindowsHookEx(HHOOK(prev as *mut _));
                }
            }
        })
        .map_err(|e| e.to_string())?;

    rx.recv()
        .map_err(|e| format!("Mouse hook thread exited unexpectedly: {e}"))?
}

pub fn stop_mouse_hook() {
    let tid = MOUSE_HOOK_THREAD_ID.swap(0, Ordering::SeqCst);
    if tid != 0 {
        // SAFETY: `tid` — действующий Win32 thread ID выделенного потока хука.
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    let prev = MOUSE_HOOK_HANDLE.swap(0, Ordering::SeqCst);
    if prev != 0 {
        // SAFETY: `prev` — валидный HHOOK.
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(prev as *mut _));
        }
    }
}

#[inline]
fn point_in_rect(pt: POINT, rect: RECT) -> bool {
    pt.x >= rect.left && pt.x <= rect.right && pt.y >= rect.top && pt.y <= rect.bottom
}

#[inline]
fn is_point_inside_visible_hwnd(pt: POINT, visible: bool, hwnd: HWND) -> bool {
    if !visible || hwnd.0.is_null() {
        return false;
    }
    let mut hrect = RECT::default();
    // SAFETY: `hwnd` is checked non-null and `hrect` is a valid stack buffer.
    unsafe { GetWindowRect(hwnd, &mut hrect).is_ok() && point_in_rect(pt, hrect) }
}

#[inline]
fn pack_lparam(x: i32, y: i32) -> LPARAM {
    let lo = (x as i16) as u16 as usize;
    let hi = ((y as i16) as u16 as usize) << 16;
    LPARAM((hi | lo) as isize)
}

unsafe extern "system" fn ll_mouse_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode >= 0 {
        let msg = wparam.0 as u32;
        let ms = *(lparam.0 as *const MSLLHOOKSTRUCT);
        let pt = ms.pt;

        // 1. Alt + ЛКМ перетаскивание безрамочного окна Проводника (без мьютексов в hot path)
        if msg == WM_LBUTTONDOWN && FULL_BORDERLESS_ACTIVE.load(Ordering::Relaxed) {
            let alt_down = GetAsyncKeyState(VK_MENU.0 as i32) < 0;
            if alt_down {
                let under = WindowFromPoint(pt);
                if !under.0.is_null() {
                    let root = GetAncestor(under, GA_ROOT);
                    if !root.0.is_null() && is_explorer_frame_hwnd(root) {
                        let mut rect = RECT::default();
                        if GetWindowRect(root, &mut rect).is_ok() {
                            if let Ok(mut drag) = DRAG_STATE.lock() {
                                *drag = Some(DragState {
                                    hwnd: root.0 as isize,
                                    start_cursor: pt,
                                    start_rect: rect,
                                });
                                IS_DRAGGING.store(true, Ordering::Release);
                            }
                            return LRESULT(1);
                        }
                    }
                }
            }
        } else if msg == WM_MOUSEMOVE && IS_DRAGGING.load(Ordering::Acquire) {
            if let Ok(drag_opt) = DRAG_STATE.lock() {
                if let Some(drag) = *drag_opt {
                    let dx = pt.x - drag.start_cursor.x;
                    let dy = pt.y - drag.start_cursor.y;
                    let hwnd = HWND(drag.hwnd as *mut _);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        drag.start_rect.left + dx,
                        drag.start_rect.top + dy,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                    );
                }
            }
        } else if msg == WM_LBUTTONUP && IS_DRAGGING.load(Ordering::Acquire) {
            IS_DRAGGING.store(false, Ordering::Release);
            if let Ok(mut drag) = DRAG_STATE.lock() {
                if drag.take().is_some() {
                    return LRESULT(1);
                }
            }
        }

        // 2. Взаимодействие с открытым окном QuickLook
        if is_quicklook_open() {
            let is_click = msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN || msg == WM_MBUTTONDOWN;
            let is_wheel = msg == WM_MOUSEWHEEL_MSG || msg == WM_MOUSEHWHEEL_MSG;

            if is_click || is_wheel {
                let hwnd_val = QUICKLOOK_HWND.load(Ordering::Acquire);
                let ql_hwnd = HWND(hwnd_val as *mut _);

                if !ql_hwnd.0.is_null() {
                    let mut ql_rect = RECT::default();
                    if GetWindowRect(ql_hwnd, &mut ql_rect).is_ok() {
                        let inside_ql = point_in_rect(pt, ql_rect);

                        if is_click && !inside_ql {
                            // Также не закрываем окно при клике внутри дочернего PreviewHost или WebView2Host
                            let inside_host = is_point_inside_visible_hwnd(pt, is_preview_host_visible(), preview_host_hwnd());
                            let inside_webview = is_point_inside_visible_hwnd(pt, is_webview_host_visible(), webview_host_hwnd());

                            if !inside_host && !inside_webview {
                                set_quicklook_open(false);
                                if let Ok(lock) = ON_MOUSE_CLOSE.lock() {
                                    if let Some(cb) = lock.as_ref() {
                                        cb();
                                    }
                                }
                            }
                        } else if is_wheel && inside_ql {
                            // Если курсор над окном нативного Office-превью или WebView2 — пропускаем событие в систему,
                            // чтобы Windows и SynTPEnh нативно прокрутили документ/страницу Chromium.
                            if is_point_inside_visible_hwnd(pt, is_preview_host_visible(), preview_host_hwnd())
                                || is_point_inside_visible_hwnd(pt, is_webview_host_visible(), webview_host_hwnd())
                            {
                                return CallNextHookEx(None, ncode, wparam, lparam);
                            }

                            // Прямой callback в Slint UI для гарантированной прокрутки без потери событий winit,
                            // поглощая событие, чтобы Проводник за окном не прокручивался.
                            let delta = (ms.mouseData >> 16) as i16;
                            dispatch_mouse_wheel(delta);
                            return LRESULT(1);
                        }
                    }
                }
            }
        }
    }

    CallNextHookEx(None, ncode, wparam, lparam)
}
