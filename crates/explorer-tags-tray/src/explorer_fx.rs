use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use explorer_tags_core::{
    atomic_write_bytes, ExplorerFxSnapshot, IoLoadProfile, NamedMutexGuard, TagsStore,
};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, RedrawWindow, RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowLongPtrW, IsWindow, IsWindowVisible,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, EVENT_OBJECT_DESTROY,
    EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE, GWL_STYLE, HWND_NOTOPMOST,
    HWND_TOPMOST, LWA_ALPHA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_BORDER, WS_CAPTION,
    WS_EX_LAYERED, WS_THICKFRAME,
};

const FX_MUTEX_NAME: &str = "Local\\ExplorerTagsFxConfigMutex";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BorderMode {
    Default,
    BorderlessFrame,
    FullBorderless,
}

impl BorderMode {
    pub fn as_index(self) -> i32 {
        match self {
            BorderMode::Default => 0,
            BorderMode::BorderlessFrame => 1,
            BorderMode::FullBorderless => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => BorderMode::BorderlessFrame,
            2 => BorderMode::FullBorderless,
            _ => BorderMode::Default,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BackdropMode {
    None,
    BlurBehind,
    Acrylic,
}

impl BackdropMode {
    pub fn as_index(self) -> i32 {
        match self {
            BackdropMode::None => 0,
            BackdropMode::BlurBehind => 1,
            BackdropMode::Acrylic => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => BackdropMode::BlurBehind,
            2 => BackdropMode::Acrylic,
            _ => BackdropMode::None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            BackdropMode::None => "none",
            BackdropMode::BlurBehind => "blur",
            BackdropMode::Acrylic => "acrylic",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ExplorerFxConfig {
    pub opacity_enabled: bool,
    pub active_opacity: u8,
    pub inactive_opacity: u8,
    pub border_mode: BorderMode,
    pub always_on_top: bool,
    pub hotkeys_enabled: bool,
    pub folder_size_enabled: bool,
    pub skip_system_folders: bool,
    pub skip_network_drives: bool,
    pub backdrop_mode: BackdropMode,
    pub backdrop_tint_argb: String,
    pub hide_focus_rect: bool,
    pub translucent_menus: bool,
    pub translucent_explorer_views: bool,
    pub zebra_stripes: bool,
    pub zebra_opacity: u8,
    pub io_load: IoLoadProfile,
    pub folder_sizes_in_system_column: bool,
    pub mix_folders_when_sorting: bool,
    pub theme_mode: String, // "auto" | "dark" | "light"
}

impl Default for ExplorerFxConfig {
    fn default() -> Self {
        Self {
            opacity_enabled: false,
            active_opacity: 92,
            inactive_opacity: 84,
            border_mode: BorderMode::Default,
            always_on_top: false,
            hotkeys_enabled: true,
            folder_size_enabled: true,
            skip_system_folders: true,
            skip_network_drives: true,
            backdrop_mode: BackdropMode::None,
            backdrop_tint_argb: "3A202024".to_string(),
            hide_focus_rect: false,
            translucent_menus: false,
            translucent_explorer_views: true,
            zebra_stripes: false,
            zebra_opacity: 8,
            io_load: IoLoadProfile::Low,
            folder_sizes_in_system_column: true,
            mix_folders_when_sorting: false,
            theme_mode: "auto".to_string(),
        }
    }
}

impl ExplorerFxConfig {
    pub fn storage_path() -> PathBuf {
        TagsStore::app_data_dir().join("explorer_fx.json")
    }

    pub fn load() -> Self {
        let path = Self::storage_path();
        let _guard = NamedMutexGuard::acquire(FX_MUTEX_NAME, 3000);
        if path.is_file() {
            if let Ok(text) = fs::read_to_string(&path) {
                if let Ok(mut cfg) = serde_json::from_str::<ExplorerFxConfig>(&text) {
                    cfg.active_opacity = cfg.active_opacity.clamp(30, 100);
                    cfg.inactive_opacity = cfg.inactive_opacity.clamp(30, 100);
                    return cfg;
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) -> Result<(), String> {
        let _guard = NamedMutexGuard::acquire(FX_MUTEX_NAME, 5000);
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        atomic_write_bytes(&Self::storage_path(), json.as_bytes())
    }

    pub fn to_snapshot(&self) -> ExplorerFxSnapshot {
        ExplorerFxSnapshot {
            backdrop_mode: self.backdrop_mode.as_str().to_string(),
            backdrop_tint_argb: self.backdrop_tint_argb.clone(),
            hide_focus_rect: self.hide_focus_rect,
            translucent_menus: self.translucent_menus,
            translucent_explorer_views: self.translucent_explorer_views,
            zebra_stripes: self.zebra_stripes,
            zebra_opacity: self.zebra_opacity.clamp(2, 40),
            folder_sizes_in_system_column: self.folder_size_enabled && self.folder_sizes_in_system_column,
            mix_folders_when_sorting: self.mix_folders_when_sorting,
            skip_system_folders: self.skip_system_folders,
            skip_network_drives: self.skip_network_drives,
        }
    }
}

#[derive(Clone, Copy)]
struct SavedWindowState {
    orig_style: isize,
    orig_ex_style: isize,
    was_topmost: bool,
}

struct FxRuntime {
    config: ExplorerFxConfig,
    saved: HashMap<isize, SavedWindowState>,
    hooks: Vec<isize>,
}

static FX_RUNTIME: OnceLock<Mutex<FxRuntime>> = OnceLock::new();

fn runtime() -> &'static Mutex<FxRuntime> {
    FX_RUNTIME.get_or_init(|| {
        Mutex::new(FxRuntime {
            config: ExplorerFxConfig::load(),
            saved: HashMap::new(),
            hooks: Vec::new(),
        })
    })
}

pub fn get_config() -> ExplorerFxConfig {
    runtime().lock().unwrap().config.clone()
}

pub fn update_config(mut new_cfg: ExplorerFxConfig) {
    new_cfg.active_opacity = new_cfg.active_opacity.clamp(30, 100);
    new_cfg.inactive_opacity = new_cfg.inactive_opacity.clamp(30, 100);
    let _ = new_cfg.save();

    {
        let mut rt = runtime().lock().unwrap();
        rt.config = new_cfg;
    }

    apply_to_all_explorer_windows();
}

pub fn cycle_border_mode() -> ExplorerFxConfig {
    let mut cfg = get_config();
    cfg.border_mode = match cfg.border_mode {
        BorderMode::Default => BorderMode::BorderlessFrame,
        BorderMode::BorderlessFrame => BorderMode::FullBorderless,
        BorderMode::FullBorderless => BorderMode::Default,
    };
    update_config(cfg.clone());
    cfg
}

pub fn toggle_opacity() -> ExplorerFxConfig {
    let mut cfg = get_config();
    cfg.opacity_enabled = !cfg.opacity_enabled;
    update_config(cfg.clone());
    cfg
}

pub fn is_full_borderless_enabled() -> bool {
    runtime().lock().unwrap().config.border_mode == BorderMode::FullBorderless
}

pub fn is_hotkeys_enabled() -> bool {
    runtime().lock().unwrap().config.hotkeys_enabled
}

pub fn is_explorer_frame_hwnd(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return false;
        }
        let mut buf = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut buf);
        if len <= 0 {
            return false;
        }
        let cls = String::from_utf16_lossy(&buf[..len as usize]);
        cls == "CabinetWClass" || cls == "ExploreWClass"
    }
}

pub fn start_explorer_fx_controller() {
    apply_to_all_explorer_windows();

    unsafe {
        let h1 = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        let h2 = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        let h3 = SetWinEventHook(
            EVENT_OBJECT_DESTROY,
            EVENT_OBJECT_DESTROY,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );

        let mut rt = runtime().lock().unwrap();
        for h in [h1, h2, h3] {
            if !h.0.is_null() {
                rt.hooks.push(h.0 as isize);
            }
        }
    }
}

pub fn stop_explorer_fx_controller() {
    let hooks: Vec<isize> = {
        let mut rt = runtime().lock().unwrap();
        std::mem::take(&mut rt.hooks)
    };
    unsafe {
        for h in hooks {
            if h != 0 {
                let _ = UnhookWinEvent(HWINEVENTHOOK(h as *mut _));
            }
        }
    }
    restore_all_windows();
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    if id_object != 0 || hwnd.0.is_null() {
        return;
    }

    if event == EVENT_OBJECT_DESTROY {
        if let Ok(mut rt) = runtime().lock() {
            rt.saved.remove(&(hwnd.0 as isize));
        }
        return;
    }

    if event == EVENT_SYSTEM_FOREGROUND {
        apply_to_all_explorer_windows();
        return;
    }

    if event == EVENT_OBJECT_SHOW && is_explorer_frame_hwnd(hwnd) && IsWindowVisible(hwnd).as_bool() {
        let fg = GetForegroundWindow();
        let cfg = get_config();
        apply_to_single_window(hwnd, hwnd == fg, &cfg);
    }
}

pub fn apply_to_all_explorer_windows() {
    let cfg = get_config();
    let fg = unsafe { GetForegroundWindow() };
    let hwnds = collect_explorer_windows();
    for hwnd in hwnds {
        apply_to_single_window(hwnd, hwnd == fg, &cfg);
    }
}

fn collect_explorer_windows() -> Vec<HWND> {
    let mut list: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(
            Some(enum_windows_cb),
            LPARAM(&mut list as *mut Vec<HWND> as isize),
        );
    }
    list
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if is_explorer_frame_hwnd(hwnd) && IsWindowVisible(hwnd).as_bool() {
        let list = &mut *(lparam.0 as *mut Vec<HWND>);
        list.push(hwnd);
    }
    BOOL(1)
}

fn apply_to_single_window(hwnd: HWND, is_active: bool, cfg: &ExplorerFxConfig) {
    let key = hwnd.0 as isize;
    let should_manage = cfg.opacity_enabled
        || cfg.border_mode != BorderMode::Default
        || cfg.always_on_top;

    let saved_state = {
        let mut rt = runtime().lock().unwrap();
        if !should_manage {
            rt.saved.remove(&key)
        } else {
            let entry = rt.saved.entry(key).or_insert_with(|| unsafe {
                let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                const WS_EX_TOPMOST_VAL: isize = 0x0000_0008;
                SavedWindowState {
                    orig_style: style,
                    orig_ex_style: ex_style,
                    was_topmost: (ex_style & WS_EX_TOPMOST_VAL) != 0,
                }
            });
            Some(*entry)
        }
    };

    let Some(saved) = saved_state else {
        return;
    };

    if !should_manage {
        restore_single_window(hwnd, saved);
        return;
    }

    unsafe {
        // 1. Режим рамки
        let curr_style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let new_style = match cfg.border_mode {
            BorderMode::Default => saved.orig_style,
            BorderMode::BorderlessFrame => {
                // Убираем внешнюю рамку (WS_THICKFRAME и WS_BORDER), сохраняя заголовок и кнопки
                (saved.orig_style) & !(WS_THICKFRAME.0 as isize)
            }
            BorderMode::FullBorderless => {
                // Полностью убираем заголовок и рамку
                (saved.orig_style) & !((WS_CAPTION.0 | WS_THICKFRAME.0 | WS_BORDER.0) as isize)
            }
        };

        let style_changed = curr_style != new_style;
        if style_changed {
            let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);
        }

        // 2. Прозрачность (WS_EX_LAYERED + LWA_ALPHA)
        let curr_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let layered_flag = WS_EX_LAYERED.0 as isize;
        if cfg.opacity_enabled {
            let target_ex = saved.orig_ex_style | layered_flag;
            if curr_ex != target_ex {
                let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, target_ex);
            }
            let pct = if is_active {
                cfg.active_opacity
            } else {
                cfg.inactive_opacity
            };
            let alpha = ((pct as u16 * 255) / 100).clamp(75, 255) as u8;
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
        } else if (curr_ex & layered_flag) != (saved.orig_ex_style & layered_flag) {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, saved.orig_ex_style);
        }

        // 3. Always on Top + перерисовка рамки
        let z_insert = if cfg.always_on_top {
            HWND_TOPMOST
        } else if saved.was_topmost {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };

        let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        if style_changed {
            flags |= SWP_FRAMECHANGED;
        }
        let _ = SetWindowPos(hwnd, z_insert, 0, 0, 0, 0, flags);

        if style_changed {
            let _ = RedrawWindow(hwnd, None, None, RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN);
        } else {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

pub fn restore_all_windows() {
    let entries: Vec<(isize, SavedWindowState)> = {
        let mut rt = runtime().lock().unwrap();
        rt.saved.drain().collect()
    };

    for (raw_hwnd, saved) in entries {
        let hwnd = HWND(raw_hwnd as *mut _);
        if unsafe { IsWindow(hwnd).as_bool() } {
            restore_single_window(hwnd, saved);
        }
    }
}

fn restore_single_window(hwnd: HWND, saved: SavedWindowState) {
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, saved.orig_style);
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, saved.orig_ex_style);
        let z_insert = if saved.was_topmost {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        let _ = SetWindowPos(
            hwnd,
            z_insert,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        let _ = RedrawWindow(hwnd, None, None, RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN);
    }
}
