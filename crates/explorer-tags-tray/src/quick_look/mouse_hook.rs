use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetAncestor, GetWindowRect, SetWindowPos, WindowFromPoint, GA_ROOT, HHOOK,
    MSLLHOOKSTRUCT, SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL, SWP_ASYNCWINDOWPOS,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MOUSEMOVE, WM_RBUTTONDOWN,
};

use crate::explorer_fx::{is_explorer_frame_hwnd, is_full_borderless_enabled};
use super::keyboard_hook::{is_quicklook_open, set_quicklook_open};

static MOUSE_HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);
static QUICKLOOK_HWND: AtomicIsize = AtomicIsize::new(0);

#[derive(Clone, Copy)]
struct DragState {
    hwnd: isize,
    start_cursor: POINT,
    start_rect: RECT,
}

static DRAG_STATE: std::sync::Mutex<Option<DragState>> = std::sync::Mutex::new(None);

type CloseCallback = Box<dyn Fn() + Send + Sync + 'static>;
static ON_MOUSE_CLOSE: std::sync::Mutex<Option<CloseCallback>> = std::sync::Mutex::new(None);

pub fn set_quicklook_hwnd_for_mouse(hwnd: HWND) {
    QUICKLOOK_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
}

pub fn set_on_mouse_close<F>(cb: F)
where
    F: Fn() + Send + Sync + 'static,
{
    let mut lock = ON_MOUSE_CLOSE.lock().unwrap();
    *lock = Some(Box::new(cb));
}

pub fn start_mouse_hook() -> Result<(), String> {
    let hook = unsafe {
        SetWindowsHookExW(
            WH_MOUSE_LL,
            Some(ll_mouse_proc),
            None,
            0,
        )
    }
    .map_err(|e| e.to_string())?;

    MOUSE_HOOK_HANDLE.store(hook.0 as isize, Ordering::SeqCst);
    Ok(())
}

pub fn stop_mouse_hook() {
    let prev = MOUSE_HOOK_HANDLE.swap(0, Ordering::SeqCst);
    if prev != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(prev as *mut _));
        }
    }
}

unsafe extern "system" fn ll_mouse_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if ncode >= 0 {
        let msg = wparam.0 as u32;
        let ms = *(lparam.0 as *const MSLLHOOKSTRUCT);
        let pt = ms.pt;

        // 1. Alt + ЛКМ перетаскивание безрамочного окна Проводника (FullBorderless)
        if msg == WM_LBUTTONDOWN && is_full_borderless_enabled() {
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
                            }
                            return LRESULT(1);
                        }
                    }
                }
            }
        } else if msg == WM_MOUSEMOVE {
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
        } else if msg == WM_LBUTTONUP {
            if let Ok(mut drag) = DRAG_STATE.lock() {
                if drag.take().is_some() {
                    return LRESULT(1);
                }
            }
        }

        // 2. Закрытие QuickLook по клику снаружи окна (light dismiss)
        if is_quicklook_open() {
            let hwnd_val = QUICKLOOK_HWND.load(Ordering::SeqCst);
            let hwnd = HWND(hwnd_val as *mut _);

            if !hwnd.0.is_null() {
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_ok() {
                    let is_inside = pt.x >= rect.left
                        && pt.x <= rect.right
                        && pt.y >= rect.top
                        && pt.y <= rect.bottom;

                    if (msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN || msg == WM_MBUTTONDOWN)
                        && !is_inside
                    {
                        set_quicklook_open(false);
                        let lock = ON_MOUSE_CLOSE.lock().unwrap();
                        if let Some(cb) = lock.as_ref() {
                            cb();
                        }
                    }
                }
            }
        }
    }

    CallNextHookEx(None, ncode, wparam, lparam)
}
