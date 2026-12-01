use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, GUITHREADINFO, HHOOK,
    KBDLLHOOKSTRUCT, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_SYSKEYDOWN,
};

use crate::explorer_fx;
use super::selection::{get_explorer_selected_path, is_explorer_window};

static HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);
static QUICKLOOK_ENABLED: AtomicBool = AtomicBool::new(true);
static IS_QUICKLOOK_OPEN: AtomicBool = AtomicBool::new(false);
static CURRENT_PATH: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);
static NAV_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

type TriggerCallback = Box<dyn Fn(std::path::PathBuf) + Send + Sync + 'static>;
static ON_TRIGGER: std::sync::Mutex<Option<TriggerCallback>> = std::sync::Mutex::new(None);

type CloseCallback = Box<dyn Fn() + Send + Sync + 'static>;
static ON_CLOSE: std::sync::Mutex<Option<CloseCallback>> = std::sync::Mutex::new(None);

type FxHotkeyCallback = Box<dyn Fn() + Send + Sync + 'static>;
static ON_FX_HOTKEY: std::sync::Mutex<Option<FxHotkeyCallback>> = std::sync::Mutex::new(None);

pub fn set_quicklook_enabled(enabled: bool) {
    QUICKLOOK_ENABLED.store(enabled, Ordering::SeqCst);
}

pub fn is_quicklook_enabled() -> bool {
    QUICKLOOK_ENABLED.load(Ordering::SeqCst)
}

pub fn set_quicklook_open(open: bool) {
    IS_QUICKLOOK_OPEN.store(open, Ordering::SeqCst);
    if !open {
        if let Ok(mut lock) = CURRENT_PATH.lock() {
            *lock = None;
        }
    }
}

pub fn is_quicklook_open() -> bool {
    IS_QUICKLOOK_OPEN.load(Ordering::SeqCst)
}

pub fn set_on_trigger<F>(callback: F)
where
    F: Fn(std::path::PathBuf) + Send + Sync + 'static,
{
    let mut lock = ON_TRIGGER.lock().unwrap();
    *lock = Some(Box::new(callback));
}

pub fn set_on_close<F>(callback: F)
where
    F: Fn() + Send + Sync + 'static,
{
    let mut lock = ON_CLOSE.lock().unwrap();
    *lock = Some(Box::new(callback));
}

pub fn set_on_fx_hotkey<F>(callback: F)
where
    F: Fn() + Send + Sync + 'static,
{
    let mut lock = ON_FX_HOTKEY.lock().unwrap();
    *lock = Some(Box::new(callback));
}

pub fn start_keyboard_hook() -> Result<(), String> {
    let hook = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(ll_keyboard_proc),
            None,
            0,
        )
    }
    .map_err(|e| e.to_string())?;

    HOOK_HANDLE.store(hook.0 as isize, Ordering::SeqCst);
    Ok(())
}

pub fn stop_keyboard_hook() {
    let prev = HOOK_HANDLE.swap(0, Ordering::SeqCst);
    if prev != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(prev as *mut _));
        }
    }
}

unsafe extern "system" fn ll_keyboard_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let msg = wparam.0 as u32;
    if ncode >= 0 && (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) {
        let kbd = *(lparam.0 as *const KBDLLHOOKSTRUCT);

        // Глобальные горячие клавиши Вида Проводника: Ctrl+Alt+B (рамка) и Ctrl+Alt+T (прозрачность)
        if explorer_fx::is_hotkeys_enabled() {
            let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) < 0;
            let alt = GetAsyncKeyState(VK_MENU.0 as i32) < 0;
            if ctrl && alt && (kbd.vkCode == 0x42 /* 'B' */ || kbd.vkCode == 0x54 /* 'T' */) {
                let vk = kbd.vkCode;
                std::thread::spawn(move || {
                    if vk == 0x42 {
                        explorer_fx::cycle_border_mode();
                    } else {
                        explorer_fx::toggle_opacity();
                    }
                    if let Ok(lock) = ON_FX_HOTKEY.lock() {
                        if let Some(cb) = lock.as_ref() {
                            cb();
                        }
                    }
                });
                return LRESULT(1);
            }
        }

        if msg == WM_KEYDOWN && is_quicklook_enabled() {
            if kbd.vkCode == VK_ESCAPE.0 as u32 && is_quicklook_open() {
                set_quicklook_open(false);
                *CURRENT_PATH.lock().unwrap() = None;
                let lock = ON_CLOSE.lock().unwrap();
                if let Some(cb) = lock.as_ref() {
                    cb();
                }
                return LRESULT(1);
            } else if kbd.vkCode == 0x0D /* VK_RETURN */ && is_quicklook_open() {
                let fg = GetForegroundWindow();
                let is_exp = !fg.0.is_null() && is_explorer_window(fg);
                let is_edit = !fg.0.is_null() && is_user_editing_text(fg);
                if is_exp && !is_edit {
                    set_quicklook_open(false);
                    *CURRENT_PATH.lock().unwrap() = None;
                    let lock = ON_CLOSE.lock().unwrap();
                    if let Some(cb) = lock.as_ref() {
                        cb();
                    }
                }
            } else if (kbd.vkCode >= 0x25 && kbd.vkCode <= 0x28) && is_quicklook_open() {
                let fg = GetForegroundWindow();
                let is_exp = !fg.0.is_null() && is_explorer_window(fg);
                let is_edit = !fg.0.is_null() && is_user_editing_text(fg);

                if is_exp && !is_edit {
                    let gen = NAV_GEN.fetch_add(1, Ordering::SeqCst) + 1;
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(30));
                        if NAV_GEN.load(Ordering::SeqCst) != gen {
                            return;
                        }

                        unsafe {
                            let _ = windows::Win32::System::Com::CoInitializeEx(
                                None,
                                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                            );
                        }

                        if let Some(selected_path) = get_explorer_selected_path() {
                            let mut curr = CURRENT_PATH.lock().unwrap();
                            if curr.as_ref() != Some(&selected_path) {
                                *curr = Some(selected_path.clone());
                                drop(curr);
                                let lock = ON_TRIGGER.lock().unwrap();
                                if let Some(cb) = lock.as_ref() {
                                    cb(selected_path);
                                }
                            }
                        }

                        unsafe {
                            windows::Win32::System::Com::CoUninitialize();
                        }
                    });
                }
            } else if kbd.vkCode == VK_SPACE.0 as u32 {
                let fg = GetForegroundWindow();
                let is_exp = !fg.0.is_null() && is_explorer_window(fg);
                let is_edit = !fg.0.is_null() && is_user_editing_text(fg);

                if is_quicklook_open() && !is_exp {
                    set_quicklook_open(false);
                    *CURRENT_PATH.lock().unwrap() = None;
                    let lock = ON_CLOSE.lock().unwrap();
                    if let Some(cb) = lock.as_ref() {
                        cb();
                    }
                    return LRESULT(1);
                }

                if is_exp && !is_edit {
                    std::thread::spawn(move || {
                        unsafe {
                            let _ = windows::Win32::System::Com::CoInitializeEx(
                                None,
                                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                            );
                        }

                        if let Some(selected_path) = get_explorer_selected_path() {
                            let curr = CURRENT_PATH.lock().unwrap().clone();
                            if is_quicklook_open() && curr.as_ref() == Some(&selected_path) {
                                set_quicklook_open(false);
                                *CURRENT_PATH.lock().unwrap() = None;
                                let lock = ON_CLOSE.lock().unwrap();
                                if let Some(cb) = lock.as_ref() {
                                    cb();
                                }
                            } else {
                                set_quicklook_open(true);
                                *CURRENT_PATH.lock().unwrap() = Some(selected_path.clone());
                                let lock = ON_TRIGGER.lock().unwrap();
                                if let Some(cb) = lock.as_ref() {
                                    cb(selected_path);
                                }
                            }
                        } else if is_quicklook_open() {
                            set_quicklook_open(false);
                            *CURRENT_PATH.lock().unwrap() = None;
                            let lock = ON_CLOSE.lock().unwrap();
                            if let Some(cb) = lock.as_ref() {
                                cb();
                            }
                        }

                        unsafe {
                            windows::Win32::System::Com::CoUninitialize();
                        }
                    });

                    return LRESULT(1);
                }
            }
        }
    }

    CallNextHookEx(None, ncode, wparam, lparam)
}

fn is_user_editing_text(fg: HWND) -> bool {
    unsafe {
        let mut gui_info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };

        let thread_id =
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(fg, None);
        if GetGUIThreadInfo(thread_id, &mut gui_info).is_ok() && !gui_info.hwndFocus.0.is_null() {
            let mut class_buf = [0u16; 96];
            let len = GetClassNameW(gui_info.hwndFocus, &mut class_buf);
            if len > 0 {
                let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
                if class_name.eq_ignore_ascii_case("Edit")
                    || class_name.eq_ignore_ascii_case("RichEdit")
                    || class_name.eq_ignore_ascii_case("RICHEDIT50W")
                    || class_name.eq_ignore_ascii_case("RichEditD2DPT")
                    || class_name.eq_ignore_ascii_case("ComboBox")
                    || class_name.eq_ignore_ascii_case("ComboBoxEx32")
                    || class_name.contains("InputSite")
                    || class_name.eq_ignore_ascii_case("TextBox")
                {
                    return true;
                }
            }
        }
    }
    false
}
