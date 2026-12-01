use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use explorer_tags_core::ExplorerFxSnapshot;
use minhook::MinHook;
use windows::core::{w, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, S_OK, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmEnableBlurBehindWindow, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_BB_BLURREGION,
    DWM_BB_ENABLE, DWM_BB_TRANSITIONONMAXIMIZED, DWM_BLURBEHIND,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateRectRgn, DeleteObject, InvalidateRect, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HRGN,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ};
use windows::Win32::UI::Controls::{
    BeginBufferedPaint, EndBufferedPaint, GetThemeColor, BPBF_TOPDOWNDIB, BP_PAINTPARAMS, DTBGOPTS,
    DTTOPTS, DTT_CALCRECT, DTT_TEXTCOLOR, HTHEME, MARGINS, TMT_TEXTCOLOR,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetDesktopWindow, GetWindowThreadProcessId,
    IsWindow, GA_PARENT, WM_ACTIVATE, WM_ERASEBKGND, WM_NCPAINT, WM_PRINT, WM_PRINTCLIENT,
    WM_THEMECHANGED,
};

use crate::explorer_hooks::live_fx_snapshot;

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_STATE_DISABLED: i32 = 0;
const ACCENT_STATE_ENABLE_BLURBEHIND: i32 = 3;
const ACCENT_STATE_ENABLE_ACRYLICBLURBEHIND: i32 = 4;

const ROLE_SYSTEM_LISTITEM: i32 = 34;
const ROLE_SYSTEM_OUTLINEITEM: i32 = 35;

#[repr(C)]
struct AccentPolicy {
    accent_state: i32,
    accent_flags: i32,
    gradient_color: i32,
    animation_id: i32,
}

#[repr(C)]
struct WinCompAttrData {
    attrib: u32,
    pv_data: *mut c_void,
    cb_data: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct BlendFunction {
    blend_op: u8,
    blend_flags: u8,
    source_constant_alpha: u8,
    alpha_format: u8,
}

type SetWindowCompositionAttributeFn = unsafe extern "system" fn(HWND, *mut WinCompAttrData) -> BOOL;
type GetThemeClassFn = unsafe extern "system" fn(HTHEME, *mut u16, i32) -> HRESULT;
type AlphaBlendFn = unsafe extern "system" fn(
    HDC,
    i32,
    i32,
    i32,
    i32,
    HDC,
    i32,
    i32,
    i32,
    i32,
    BlendFunction,
) -> BOOL;

type DwmExtendFn = unsafe extern "system" fn(HWND, *const MARGINS) -> HRESULT;
type ShowWindowFn = unsafe extern "system" fn(HWND, i32) -> BOOL;
type DefWindowProcWFn = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;
type DrawThemeTextExFn = unsafe extern "system" fn(
    HTHEME,
    HDC,
    i32,
    i32,
    PCWSTR,
    i32,
    u32,
    *mut RECT,
    *const DTTOPTS,
) -> HRESULT;
type DrawThemeTextFn =
    unsafe extern "system" fn(HTHEME, HDC, i32, i32, PCWSTR, i32, u32, u32, *const RECT) -> HRESULT;
type DrawThemeBgFn =
    unsafe extern "system" fn(HTHEME, HDC, i32, i32, *const RECT, *const RECT) -> HRESULT;
type DrawThemeBgExFn =
    unsafe extern "system" fn(HTHEME, HDC, i32, i32, *const RECT, *const DTBGOPTS) -> HRESULT;

type DuiPaintBgFn = unsafe extern "C" fn(
    *mut c_void,
    HDC,
    *mut c_void,
    *const RECT,
    *const RECT,
    *const RECT,
    *const RECT,
);
type DuiIntFn = unsafe extern "C" fn(*mut c_void) -> i32;
type DuiParentFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;

static ORIG_DWM_EXTEND: AtomicUsize = AtomicUsize::new(0);
static ORIG_SHOW_WINDOW: AtomicUsize = AtomicUsize::new(0);
static ORIG_DEF_WND_PROC: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAW_THEME_TEXT_EX: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAW_THEME_TEXT: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAW_THEME_BG: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAW_THEME_BG_EX: AtomicUsize = AtomicUsize::new(0);
static ORIG_DUI_PAINT_BG: AtomicUsize = AtomicUsize::new(0);

static FN_SET_WCA: AtomicUsize = AtomicUsize::new(0);
static FN_GET_THEME_CLASS: AtomicUsize = AtomicUsize::new(0);
static FN_ALPHA_BLEND: AtomicUsize = AtomicUsize::new(0);
static FN_DUI_ROLE: AtomicUsize = AtomicUsize::new(0);
static FN_DUI_INDEX: AtomicUsize = AtomicUsize::new(0);
static FN_DUI_DPI: AtomicUsize = AtomicUsize::new(0);
static FN_DUI_PARENT: AtomicUsize = AtomicUsize::new(0);

static DARK_CACHE_TS_MS: AtomicU64 = AtomicU64::new(0);
static DARK_CACHE_VAL: AtomicUsize = AtomicUsize::new(1);

struct ZebraBrushSurface {
    mem_dc: HDC,
    bmp: HBITMAP,
    old_obj: HGDIOBJ,
    pixel_ptr: *mut u32,
    last_premul_argb: u32,
}

impl ZebraBrushSurface {
    unsafe fn ensure(&mut self, premul_bgra: u32) -> Option<HDC> {
        if self.mem_dc.0.is_null() {
            let dc = CreateCompatibleDC(HDC::default());
            if dc.0.is_null() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 1,
                    biHeight: -1,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            if bmp.0.is_null() || bits.is_null() {
                return None;
            }
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            self.mem_dc = dc;
            self.bmp = bmp;
            self.old_obj = old;
            self.pixel_ptr = bits as *mut u32;
        }
        if self.last_premul_argb != premul_bgra && !self.pixel_ptr.is_null() {
            *self.pixel_ptr = premul_bgra;
            self.last_premul_argb = premul_bgra;
        }
        Some(self.mem_dc)
    }
}

thread_local! {
    static ZEBRA_SURFACE: RefCell<ZebraBrushSurface> = RefCell::new(ZebraBrushSurface {
        mem_dc: HDC::default(),
        bmp: HBITMAP::default(),
        old_obj: HGDIOBJ::default(),
        pixel_ptr: std::ptr::null_mut(),
        last_premul_argb: 0,
    });
}

pub unsafe fn install_visual_hooks() {
    if let Ok(h_user32) = GetModuleHandleW(w!("user32.dll")) {
        if let Some(p) = GetProcAddress(h_user32, PCSTR(c"SetWindowCompositionAttribute".as_ptr() as _)) {
            FN_SET_WCA.store(p as usize, Ordering::SeqCst);
        }
    }
    if let Ok(h_ux) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
        if let Some(p) = GetProcAddress(h_ux, PCSTR(74usize as *const u8)) {
            FN_GET_THEME_CLASS.store(p as usize, Ordering::SeqCst);
        }
    }
    if let Ok(h_msimg) = LoadLibraryExW(w!("msimg32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
        if let Some(p) = GetProcAddress(h_msimg, PCSTR(c"AlphaBlend".as_ptr() as _)) {
            FN_ALPHA_BLEND.store(p as usize, Ordering::SeqCst);
        }
    }

    let _ = LoadLibraryExW(w!("dwmapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32);

    if let Ok(orig) = MinHook::create_hook_api(
        "dwmapi.dll",
        "DwmExtendFrameIntoClientArea",
        dwm_extend_frame_hook as _,
    ) {
        ORIG_DWM_EXTEND.store(orig as usize, Ordering::SeqCst);
    }
    if let Ok(orig) = MinHook::create_hook_api("user32.dll", "ShowWindow", show_window_hook as _) {
        ORIG_SHOW_WINDOW.store(orig as usize, Ordering::SeqCst);
    }
    if let Ok(orig) =
        MinHook::create_hook_api("user32.dll", "DefWindowProcW", def_window_proc_w_hook as _)
    {
        ORIG_DEF_WND_PROC.store(orig as usize, Ordering::SeqCst);
    }
    if let Ok(orig) = MinHook::create_hook_api(
        "uxtheme.dll",
        "DrawThemeTextEx",
        draw_theme_text_ex_hook as _,
    ) {
        ORIG_DRAW_THEME_TEXT_EX.store(orig as usize, Ordering::SeqCst);
    }
    if let Ok(orig) =
        MinHook::create_hook_api("uxtheme.dll", "DrawThemeText", draw_theme_text_hook as _)
    {
        ORIG_DRAW_THEME_TEXT.store(orig as usize, Ordering::SeqCst);
    }
    if let Ok(orig) = MinHook::create_hook_api(
        "uxtheme.dll",
        "DrawThemeBackground",
        draw_theme_bg_hook as _,
    ) {
        ORIG_DRAW_THEME_BG.store(orig as usize, Ordering::SeqCst);
    }
    if let Ok(orig) = MinHook::create_hook_api(
        "uxtheme.dll",
        "DrawThemeBackgroundEx",
        draw_theme_bg_ex_hook as _,
    ) {
        ORIG_DRAW_THEME_BG_EX.store(orig as usize, Ordering::SeqCst);
    }

    install_zebra_hooks();
}

unsafe fn install_zebra_hooks() {
    let Ok(h_dui) = LoadLibraryExW(w!("dui70.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
        return;
    };
    let Some(paint_bg) = GetProcAddress(
        h_dui,
        PCSTR(c"?PaintBackground@Element@DirectUI@@QEAAXPEAUHDC__@@PEAVValue@2@AEBUtagRECT@@222@Z"
            .as_ptr() as _),
    ) else {
        return;
    };
    let Some(role_fn) = GetProcAddress(h_dui, PCSTR(c"?GetAccRole@Element@DirectUI@@QEAAHXZ".as_ptr() as _)) else {
        return;
    };
    let Some(idx_fn) = GetProcAddress(h_dui, PCSTR(c"?GetIndex@Element@DirectUI@@QEAAHXZ".as_ptr() as _)) else {
        return;
    };
    let Some(dpi_fn) = GetProcAddress(h_dui, PCSTR(c"?GetDPI@Element@DirectUI@@QEAAHXZ".as_ptr() as _)) else {
        return;
    };
    let Some(parent_fn) = GetProcAddress(
        h_dui,
        PCSTR(c"?GetParent@Element@DirectUI@@QEAAPEAV12@XZ".as_ptr() as _),
    ) else {
        return;
    };

    FN_DUI_ROLE.store(role_fn as usize, Ordering::SeqCst);
    FN_DUI_INDEX.store(idx_fn as usize, Ordering::SeqCst);
    FN_DUI_DPI.store(dpi_fn as usize, Ordering::SeqCst);
    FN_DUI_PARENT.store(parent_fn as usize, Ordering::SeqCst);

    if let Ok(orig) = MinHook::create_hook(paint_bg as _, dui_paint_background_hook as _) {
        ORIG_DUI_PAINT_BG.store(orig as usize, Ordering::SeqCst);
    }
}

fn is_windows_apps_dark() -> bool {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let prev = DARK_CACHE_TS_MS.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < 2000 {
        return DARK_CACHE_VAL.load(Ordering::Relaxed) != 0;
    }

    let mut is_dark = true;
    unsafe {
        let mut hkey = HKEY::default();
        let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, 0, KEY_READ, &mut hkey).is_ok() {
            let mut val = 0u32;
            let mut size = std::mem::size_of::<u32>() as u32;
            if RegQueryValueExW(
                hkey,
                w!("AppsUseLightTheme"),
                None,
                None,
                Some(&mut val as *mut u32 as *mut u8),
                Some(&mut size),
            )
            .is_ok()
            {
                is_dark = val == 0;
            }
            let _ = RegCloseKey(hkey);
        }
    }

    DARK_CACHE_VAL.store(if is_dark { 1 } else { 0 }, Ordering::Relaxed);
    DARK_CACHE_TS_MS.store(now_ms, Ordering::Relaxed);
    is_dark
}

fn parse_argb_to_abgr(hex: &str) -> i32 {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() != 8 {
        return 0x3A242020_u32 as i32;
    }
    let a = u8::from_str_radix(&clean[0..2], 16).unwrap_or(0x3A);
    let r = u8::from_str_radix(&clean[2..4], 16).unwrap_or(0x20);
    let g = u8::from_str_radix(&clean[4..6], 16).unwrap_or(0x20);
    let b = u8::from_str_radix(&clean[6..8], 16).unwrap_or(0x24);
    let abgr = ((a as u32) << 24) | ((b as u32) << 16) | ((g as u32) << 8) | (r as u32);
    abgr as i32
}

unsafe fn window_class_name(hwnd: HWND) -> Option<String> {
    if hwnd.0.is_null() || !IsWindow(hwnd).as_bool() {
        return None;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != std::process::id() {
        return None;
    }
    let mut cls = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut cls);
    if len <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&cls[..len as usize]))
}

unsafe fn is_explorer_top_frame(hwnd: HWND) -> bool {
    let Some(name) = window_class_name(hwnd) else {
        return false;
    };
    if name != "CabinetWClass" && name != "ExploreWClass" {
        return false;
    }
    let parent = GetAncestor(hwnd, GA_PARENT);
    let desktop = GetDesktopWindow();
    parent.0.is_null() || parent == desktop
}

unsafe fn is_classic_popup_menu(hwnd: HWND) -> bool {
    window_class_name(hwnd).as_deref() == Some("#32768")
}

unsafe fn dwm_extend_orig(hwnd: HWND, margins: &MARGINS) {
    let orig_addr = ORIG_DWM_EXTEND.load(Ordering::Relaxed);
    if orig_addr != 0 {
        let orig: DwmExtendFn = std::mem::transmute(orig_addr);
        let _ = orig(hwnd, margins);
    } else {
        let _ = DwmExtendFrameIntoClientArea(hwnd, margins);
    }
}

unsafe fn apply_wca(hwnd: HWND, accent_state: i32, accent_flags: i32, abgr_tint: i32) {
    let wca_fn_addr = FN_SET_WCA.load(Ordering::Relaxed);
    if wca_fn_addr == 0 {
        return;
    }
    let set_wca: SetWindowCompositionAttributeFn = std::mem::transmute(wca_fn_addr);
    let mut policy = AccentPolicy {
        accent_state,
        accent_flags,
        gradient_color: abgr_tint,
        animation_id: 0,
    };
    let mut data = WinCompAttrData {
        attrib: WCA_ACCENT_POLICY,
        pv_data: &mut policy as *mut _ as *mut c_void,
        cb_data: std::mem::size_of::<AccentPolicy>(),
    };
    let _ = set_wca(hwnd, &mut data);
}

unsafe fn apply_backdrop_to_hwnd(hwnd: HWND, snap: &ExplorerFxSnapshot) {
    if !is_explorer_top_frame(hwnd) {
        return;
    }

    let mode = snap.backdrop_mode.as_str();
    if mode != "blur" && mode != "acrylic" {
        let bb = DWM_BLURBEHIND {
            dwFlags: DWM_BB_ENABLE,
            fEnable: BOOL(0),
            ..Default::default()
        };
        let _ = DwmEnableBlurBehindWindow(hwnd, &bb);
        apply_wca(hwnd, ACCENT_STATE_DISABLED, 0, 0);
        let zero_margins = MARGINS::default();
        dwm_extend_orig(hwnd, &zero_margins);
        let _ = InvalidateRect(hwnd, None, BOOL(1));
        return;
    }

    let full_margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    dwm_extend_orig(hwnd, &full_margins);

    let rgn: HRGN = CreateRectRgn(0, 0, -1, -1);
    let bb = DWM_BLURBEHIND {
        dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION | DWM_BB_TRANSITIONONMAXIMIZED,
        fEnable: BOOL(1),
        hRgnBlur: rgn,
        fTransitionOnMaximized: BOOL(1),
    };
    let _ = DwmEnableBlurBehindWindow(hwnd, &bb);
    if !rgn.0.is_null() {
        let _ = DeleteObject(rgn);
    }

    let tint = parse_argb_to_abgr(&snap.backdrop_tint_argb);
    if mode == "acrylic" {
        apply_wca(hwnd, ACCENT_STATE_ENABLE_ACRYLICBLURBEHIND, 0, tint);
    } else {
        apply_wca(hwnd, ACCENT_STATE_ENABLE_BLURBEHIND, 2, tint);
    }
    let _ = InvalidateRect(hwnd, None, BOOL(1));
}

unsafe fn apply_backdrop_to_popup_menu(hwnd: HWND, snap: &ExplorerFxSnapshot) {
    if !snap.translucent_menus || !is_classic_popup_menu(hwnd) {
        return;
    }
    let is_dark = is_windows_apps_dark();
    let dark_val: i32 = if is_dark { 1 } else { 0 };
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        &dark_val as *const _ as _,
        std::mem::size_of::<i32>() as u32,
    );
    let corner: i32 = DWMWCP_ROUND.0;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &corner as *const _ as _,
        std::mem::size_of::<i32>() as u32,
    );

    let full_margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    dwm_extend_orig(hwnd, &full_margins);

    // Адаптивное ABGR-тонирование под тёмную или светлую тему Windows
    let abgr_tint = if is_dark {
        0xB8202024_u32 as i32
    } else {
        0xCCF5F5F7_u32 as i32
    };
    let accent = if snap.backdrop_mode == "blur" {
        ACCENT_STATE_ENABLE_BLURBEHIND
    } else {
        ACCENT_STATE_ENABLE_ACRYLICBLURBEHIND
    };
    let flags = if accent == ACCENT_STATE_ENABLE_BLURBEHIND { 2 } else { 0 };
    apply_wca(hwnd, accent, flags, abgr_tint);
}

unsafe extern "system" fn enum_refresh_backdrop_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    let snap = live_fx_snapshot();
    apply_backdrop_to_hwnd(hwnd, &snap);
    BOOL(1)
}

pub fn refresh_all_explorer_windows() {
    unsafe {
        let _ = EnumWindows(Some(enum_refresh_backdrop_proc), LPARAM(0));
    }
}

unsafe extern "system" fn dwm_extend_frame_hook(hwnd: HWND, p_margins: *const MARGINS) -> HRESULT {
    let orig: DwmExtendFn = std::mem::transmute(ORIG_DWM_EXTEND.load(Ordering::Relaxed));
    let snap = live_fx_snapshot();
    if ((snap.backdrop_mode == "blur" || snap.backdrop_mode == "acrylic") && is_explorer_top_frame(hwnd))
        || (snap.translucent_menus && is_classic_popup_menu(hwnd))
    {
        let full = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        return orig(hwnd, &full);
    }
    orig(hwnd, p_margins)
}

unsafe extern "system" fn show_window_hook(hwnd: HWND, n_cmd_show: i32) -> BOOL {
    let orig: ShowWindowFn = std::mem::transmute(ORIG_SHOW_WINDOW.load(Ordering::Relaxed));
    let snap = live_fx_snapshot();
    if (snap.backdrop_mode == "blur" || snap.backdrop_mode == "acrylic") && is_explorer_top_frame(hwnd) {
        apply_backdrop_to_hwnd(hwnd, &snap);
    } else if snap.translucent_menus && is_classic_popup_menu(hwnd) {
        apply_backdrop_to_popup_menu(hwnd, &snap);
    }
    orig(hwnd, n_cmd_show)
}

unsafe extern "system" fn def_window_proc_w_hook(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let orig: DefWindowProcWFn = std::mem::transmute(ORIG_DEF_WND_PROC.load(Ordering::Relaxed));
    if (msg == WM_ACTIVATE || msg == WM_THEMECHANGED) && is_explorer_top_frame(hwnd) {
        let snap = live_fx_snapshot();
        if snap.backdrop_mode == "blur" || snap.backdrop_mode == "acrylic" {
            apply_backdrop_to_hwnd(hwnd, &snap);
        }
    } else if msg == WM_NCPAINT || msg == WM_ERASEBKGND || msg == WM_PRINT || msg == WM_PRINTCLIENT {
        let snap = live_fx_snapshot();
        if snap.translucent_menus && is_classic_popup_menu(hwnd) {
            apply_backdrop_to_popup_menu(hwnd, &snap);
        }
    }
    orig(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn draw_theme_text_ex_hook(
    h_theme: HTHEME,
    hdc: HDC,
    i_part_id: i32,
    i_state_id: i32,
    psz_text: PCWSTR,
    cch_text: i32,
    dw_text_flags: u32,
    p_rect: *mut RECT,
    p_options: *const DTTOPTS,
) -> HRESULT {
    let orig: DrawThemeTextExFn = std::mem::transmute(ORIG_DRAW_THEME_TEXT_EX.load(Ordering::Relaxed));
    let snap = live_fx_snapshot();
    let glass_active =
        snap.backdrop_mode == "blur" || snap.backdrop_mode == "acrylic" || snap.translucent_menus;
    if glass_active {
        if p_options.is_null() {
            let mut opts = DTTOPTS {
                dwSize: std::mem::size_of::<DTTOPTS>() as u32,
                ..Default::default()
            };
            if let Ok(mut cr) = GetThemeColor(h_theme, i_part_id, i_state_id, TMT_TEXTCOLOR) {
                if !is_windows_apps_dark() && cr.0 == 0x006D6D6D {
                    cr.0 = 0x00000000;
                }
                opts.crText = cr;
            }
            opts.dwFlags.0 |= DTT_TEXTCOLOR.0;
            return orig(h_theme, hdc, i_part_id, i_state_id, psz_text, cch_text, dw_text_flags, p_rect, &opts);
        }
        if ((*p_options).dwFlags.0 & DTT_CALCRECT.0) == 0 {
            let mut opts = *p_options;
            opts.dwSize = std::mem::size_of::<DTTOPTS>() as u32;
            if let Ok(mut cr) = GetThemeColor(h_theme, i_part_id, i_state_id, TMT_TEXTCOLOR) {
                if !is_windows_apps_dark() && cr.0 == 0x006D6D6D {
                    cr.0 = 0x00000000;
                }
                opts.crText = cr;
            }
            opts.dwFlags.0 |= DTT_TEXTCOLOR.0;
            return orig(h_theme, hdc, i_part_id, i_state_id, psz_text, cch_text, dw_text_flags, p_rect, &opts);
        }
    }
    orig(h_theme, hdc, i_part_id, i_state_id, psz_text, cch_text, dw_text_flags, p_rect, p_options)
}

unsafe extern "system" fn draw_theme_text_hook(
    h_theme: HTHEME,
    hdc: HDC,
    i_part_id: i32,
    i_state_id: i32,
    psz_text: PCWSTR,
    cch_text: i32,
    dw_text_flags: u32,
    dw_text_flags2: u32,
    p_rect: *const RECT,
) -> HRESULT {
    let snap = live_fx_snapshot();
    let glass_active =
        snap.backdrop_mode == "blur" || snap.backdrop_mode == "acrylic" || snap.translucent_menus;
    if glass_active && !p_rect.is_null() {
        let mut opts = DTTOPTS {
            dwSize: std::mem::size_of::<DTTOPTS>() as u32,
            ..Default::default()
        };
        let mut rc = *p_rect;
        if let Ok(cr) = GetThemeColor(h_theme, i_part_id, i_state_id, TMT_TEXTCOLOR) {
            opts.crText = cr;
        }
        opts.dwFlags.0 |= DTT_TEXTCOLOR.0;
        return draw_theme_text_ex_hook(
            h_theme,
            hdc,
            i_part_id,
            i_state_id,
            psz_text,
            cch_text,
            dw_text_flags,
            &mut rc,
            &opts,
        );
    }
    let orig: DrawThemeTextFn = std::mem::transmute(ORIG_DRAW_THEME_TEXT.load(Ordering::Relaxed));
    orig(h_theme, hdc, i_part_id, i_state_id, psz_text, cch_text, dw_text_flags, dw_text_flags2, p_rect)
}

unsafe fn get_theme_class_name(h_theme: HTHEME) -> Option<String> {
    let get_cls_addr = FN_GET_THEME_CLASS.load(Ordering::Relaxed);
    if get_cls_addr == 0 {
        return None;
    }
    let get_cls: GetThemeClassFn = std::mem::transmute(get_cls_addr);
    let mut buf = [0u16; 128];
    if get_cls(h_theme, buf.as_mut_ptr(), buf.len() as i32).is_err() {
        return None;
    }
    let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..nul]))
}

unsafe fn clear_rect_transparent_dib(hdc: HDC, rect: *const RECT) {
    if rect.is_null() {
        return;
    }
    let params = BP_PAINTPARAMS {
        cbSize: std::mem::size_of::<BP_PAINTPARAMS>() as u32,
        ..Default::default()
    };
    let mut mem_dc = HDC::default();
    let hpb = BeginBufferedPaint(hdc, rect, BPBF_TOPDOWNDIB, Some(&params), &mut mem_dc);
    if hpb != 0 {
        let _ = EndBufferedPaint(hpb, true);
    }
}

unsafe fn handle_theme_bg_override(
    h_theme: HTHEME,
    hdc: HDC,
    i_part_id: i32,
    i_state_id: i32,
    p_rect: *const RECT,
) -> Option<HRESULT> {
    let snap = live_fx_snapshot();
    let cls = get_theme_class_name(h_theme)?;

    // 1. Скрытие пунктирной рамки фокуса (ItemsView part 3, state 1)
    if snap.hide_focus_rect && i_part_id == 3 && i_state_id == 1 && cls.eq_ignore_ascii_case("ItemsView") {
        return Some(S_OK);
    }

    // 2. Прозрачный фон классических меню (#32768) для проявления Acrylic/Blur
    if snap.translucent_menus
        && cls.eq_ignore_ascii_case("Menu")
        && (i_part_id == 9 || i_part_id == 10 || i_part_id == 13)
    {
        clear_rect_transparent_dib(hdc, p_rect);
        return Some(S_OK);
    }

    // 3. Очистка сплошных фоновых заливок панелей Проводника при включённом стекле
    let glass_on = snap.backdrop_mode == "blur" || snap.backdrop_mode == "acrylic";
    if glass_on && snap.translucent_explorer_views {
        let strip = (cls.eq_ignore_ascii_case("ReBar") && (i_part_id == 0 || i_part_id == 3 || i_part_id == 6))
            || (cls.eq_ignore_ascii_case("CommandModule") && i_part_id == 1)
            || (cls.eq_ignore_ascii_case("PreviewPane") && i_part_id == 1)
            || (cls.eq_ignore_ascii_case("Navbar") && i_part_id == 0)
            || (cls.eq_ignore_ascii_case("NavbarComposited") && i_part_id == 0);
        if strip {
            clear_rect_transparent_dib(hdc, p_rect);
            return Some(S_OK);
        }
    }

    None
}

unsafe extern "system" fn draw_theme_bg_hook(
    h_theme: HTHEME,
    hdc: HDC,
    i_part_id: i32,
    i_state_id: i32,
    p_rect: *const RECT,
    p_clip: *const RECT,
) -> HRESULT {
    if let Some(hr) = handle_theme_bg_override(h_theme, hdc, i_part_id, i_state_id, p_rect) {
        return hr;
    }
    let orig: DrawThemeBgFn = std::mem::transmute(ORIG_DRAW_THEME_BG.load(Ordering::Relaxed));
    orig(h_theme, hdc, i_part_id, i_state_id, p_rect, p_clip)
}

unsafe extern "system" fn draw_theme_bg_ex_hook(
    h_theme: HTHEME,
    hdc: HDC,
    i_part_id: i32,
    i_state_id: i32,
    p_rect: *const RECT,
    p_opts: *const DTBGOPTS,
) -> HRESULT {
    if let Some(hr) = handle_theme_bg_override(h_theme, hdc, i_part_id, i_state_id, p_rect) {
        return hr;
    }
    let orig: DrawThemeBgExFn = std::mem::transmute(ORIG_DRAW_THEME_BG_EX.load(Ordering::Relaxed));
    orig(h_theme, hdc, i_part_id, i_state_id, p_rect, p_opts)
}

unsafe extern "C" fn dui_paint_background_hook(
    element: *mut c_void,
    dc: HDC,
    value: *mut c_void,
    rc: *const RECT,
    b: *const RECT,
    c: *const RECT,
    d: *const RECT,
) {
    let orig_addr = ORIG_DUI_PAINT_BG.load(Ordering::Relaxed);
    if orig_addr != 0 {
        let orig: DuiPaintBgFn = std::mem::transmute(orig_addr);
        orig(element, dc, value, rc, b, c, d);
    }

    let snap = live_fx_snapshot();
    if !snap.zebra_stripes || element.is_null() || dc.0.is_null() || rc.is_null() {
        return;
    }

    let role_addr = FN_DUI_ROLE.load(Ordering::Relaxed);
    let idx_addr = FN_DUI_INDEX.load(Ordering::Relaxed);
    let dpi_addr = FN_DUI_DPI.load(Ordering::Relaxed);
    let parent_addr = FN_DUI_PARENT.load(Ordering::Relaxed);
    let ab_addr = FN_ALPHA_BLEND.load(Ordering::Relaxed);
    if role_addr == 0 || idx_addr == 0 || dpi_addr == 0 || parent_addr == 0 || ab_addr == 0 {
        return;
    }

    let role_fn: DuiIntFn = std::mem::transmute(role_addr);
    let idx_fn: DuiIntFn = std::mem::transmute(idx_addr);
    let dpi_fn: DuiIntFn = std::mem::transmute(dpi_addr);
    let parent_fn: DuiParentFn = std::mem::transmute(parent_addr);
    let alpha_blend: AlphaBlendFn = std::mem::transmute(ab_addr);

    if role_fn(element) != ROLE_SYSTEM_LISTITEM {
        return;
    }

    let rect = *rc;
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    let dpi = dpi_fn(element).max(96);
    let max_compact_h = (56 * dpi + 95) / 96;
    if w <= 0 || h <= 10 || h > max_compact_h {
        return;
    }

    // Не красим элементы дерева навигации
    let mut cur = parent_fn(element);
    for _ in 0..3 {
        if cur.is_null() {
            break;
        }
        if role_fn(cur) == ROLE_SYSTEM_OUTLINEITEM {
            return;
        }
        cur = parent_fn(cur);
    }

    let index = idx_fn(element);
    if index < 0 || (index & 1) == 0 {
        return;
    }

    let alpha_pct = snap.zebra_opacity.clamp(2, 40) as u32;
    let alpha = ((alpha_pct * 255) / 100).clamp(4, 110);
    // В тёмной теме слегка осветляем чётные/нечётные строки, в светлой — слегка затемняем
    let channel = if is_windows_apps_dark() { alpha } else { 0u32 };
    let premul_bgra = (alpha << 24) | (channel << 16) | (channel << 8) | channel;

    let blend_w = w.min(16384);
    ZEBRA_SURFACE.with(|cell| {
        if let Some(src_dc) = cell.borrow_mut().ensure(premul_bgra) {
            let bf = BlendFunction {
                blend_op: 0, // AC_SRC_OVER
                blend_flags: 0,
                source_constant_alpha: 255,
                alpha_format: 1, // AC_SRC_ALPHA
            };
            let _ = alpha_blend(
                dc,
                rect.left,
                rect.top,
                blend_w,
                h,
                src_dc,
                0,
                0,
                1,
                1,
                bf,
            );
        }
    });
}
