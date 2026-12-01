#![windows_subsystem = "windows"]

slint::include_modules!();

mod autostart;
mod explorer_fx;
mod folder_size_service;
mod hook_injector;
mod quick_look;
mod tray;

use autostart::{is_autostart_enabled, set_autostart_enabled};
use explorer_fx::{BackdropMode, BorderMode, ExplorerFxConfig};
use explorer_tags_core::{
    detect_system_theme, format_size_human, get_or_create_tinted_icon, is_everything_ipc_available,
    read_item_tags, reset_item, resolve_folder_by_file_id, start_broker_server, BrokerRequest,
    BrokerResponse, FolderRegistry, FolderSizeOptions, IoLoadProfile, TagsStore,
};
use folder_size_service::FolderSizeService;
use quick_look::keyboard_hook::{
    is_quicklook_enabled, set_on_close, set_on_fx_hotkey, set_on_trigger, set_quicklook_enabled,
    set_quicklook_open, start_keyboard_hook, stop_keyboard_hook,
};
use quick_look::mouse_hook::{
    set_on_mouse_close, set_quicklook_hwnd_for_mouse, start_mouse_hook, stop_mouse_hook,
};
use quick_look::{filter_code_lines, ViewMode};
use slint::{ComponentHandle, ModelRc, SharedPixelBuffer, VecModel};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tray::{set_tray_action_callback, wake_existing_tray, TrayIcon};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, RECT,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, SetWindowLongPtrW,
    SetWindowPos, GWL_EXSTYLE, HWND_TOPMOST, SM_CXSCREEN, SM_CYSCREEN, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SW_SHOWNORMAL, WS_EX_NOACTIVATE,
};

struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    let handle = unsafe { CreateMutexW(None, false, w!("Local\\ExplorerTagsTraySingleInstance")) };
    match handle {
        Ok(h) if !h.0.is_null() => {
            let err = unsafe { GetLastError() };
            if err == ERROR_ALREADY_EXISTS {
                unsafe {
                    let _ = CloseHandle(h);
                }
                None
            } else {
                Some(SingleInstanceGuard(h))
            }
        }
        _ => None,
    }
}

fn log_app(msg: &str) {
    if let Ok(app_data) = std::env::var("APPDATA") {
        let p = PathBuf::from(app_data).join("ExplorerTags").join("tray_debug.log");
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .map(|mut f| {
                use std::io::Write;
                writeln!(f, "[{}] {}", chrono_or_simple(), msg).ok();
            });
    }
}

fn chrono_or_simple() -> String {
    format!("{:?}", std::time::SystemTime::now())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _instance_guard = match acquire_single_instance() {
        Some(g) => g,
        None => {
            let _ = wake_existing_tray();
            return Ok(());
        }
    };

    std::panic::set_hook(Box::new(|info| {
        log_app(&format!("PANIC: {}", info));
    }));

    log_app("--- Starting explorer-tags-tray ---");
    std::env::set_var("SLINT_BACKEND", "winit-software");

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let settings_win = match SettingsWindow::new() {
        Ok(w) => {
            log_app("SettingsWindow created successfully");
            w
        }
        Err(e) => {
            log_app(&format!("Failed to create SettingsWindow: {:?}", e));
            return Err(Box::new(e));
        }
    };
    let quicklook_win = match QuickLookWindow::new() {
        Ok(w) => {
            log_app("QuickLookWindow created successfully");
            w
        }
        Err(e) => {
            log_app(&format!("Failed to create QuickLookWindow: {:?}", e));
            return Err(Box::new(e));
        }
    };

    let icons_dir = find_icons_directory();
    let tray_icon_file = icons_dir.join("Blue 1 Folder.ico");
    let _tray_icon = match TrayIcon::new(if tray_icon_file.is_file() {
        Some(&tray_icon_file)
    } else {
        None
    }) {
        Ok(t) => {
            log_app("TrayIcon created successfully");
            Some(t)
        }
        Err(e) => {
            log_app(&format!("TrayIcon creation warning: {}", e));
            None
        }
    };

    // Реестр папок (+ автоматическое восстановление переименованных/перемещённых через NTFS File ID)
    let mut initial_reg = FolderRegistry::load();
    reconcile_registry_paths(&mut initial_reg);
    let registry_rc = Arc::new(Mutex::new(initial_reg));
    let tags_store_rc = Arc::new(Mutex::new(TagsStore::load()));

    // Конфиг Вида Проводника, сервис размеров папок и Named Pipe брокер
    let initial_fx = explorer_fx::get_config();
    let size_service = FolderSizeService::new(FolderSizeOptions {
        skip_system: initial_fx.skip_system_folders,
        skip_network: initial_fx.skip_network_drives,
        time_budget_ms: 0,
        io_load: initial_fx.io_load,
    });

    {
        let broker_sizes = Arc::clone(&size_service);
        start_broker_server(move |req| match req {
            BrokerRequest::Ping => BrokerResponse::Pong,
            BrokerRequest::GetFolderSize { path, allow_walk } => {
                let cfg = explorer_fx::get_config();
                if !cfg.folder_size_enabled || !cfg.folder_sizes_in_system_column {
                    return BrokerResponse::FolderSize {
                        found: false,
                        pending: false,
                        result: None,
                    };
                }
                let (res, pending) = broker_sizes.query_for_broker(Path::new(&path), allow_walk);
                BrokerResponse::FolderSize {
                    found: res.is_some(),
                    pending,
                    result: res,
                }
            }
            BrokerRequest::GetItemTags { path } => BrokerResponse::ItemTags {
                tags: read_item_tags(Path::new(&path)),
            },
            BrokerRequest::GetFxConfig => BrokerResponse::FxConfig {
                config: explorer_fx::get_config().to_snapshot(),
            },
        });
    }

    explorer_fx::start_explorer_fx_controller();

    {
        let set_weak_hooks = settings_win.as_weak();
        hook_injector::start_native_hooks_watcher(move || {
            let weak_inner = set_weak_hooks.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_inner.upgrade() {
                    let st = hook_injector::get_native_hooks_status();
                    ui.set_native_hooks_status_text(st.status_text.into());
                }
            });
        });
    }

    apply_theme_to_windows(&settings_win, &quicklook_win, &initial_fx.theme_mode);
    refresh_folders_in_settings(&settings_win, &registry_rc.lock().unwrap(), "", "");
    refresh_tags_in_settings(&settings_win, &tags_store_rc.lock().unwrap());
    settings_win.set_autostart_enabled(is_autostart_enabled());
    settings_win.set_quicklook_enabled(is_quicklook_enabled());
    sync_fx_to_settings_ui(&settings_win, &initial_fx);

    // QuickLook состояние текущего файла и исходного кода (для Ctrl+F поиска)
    let current_viewed_path = Arc::new(Mutex::new(None::<PathBuf>));
    let current_code_source = Arc::new(Mutex::new(None::<(String, String, String)>));

    let ql_weak = quicklook_win.as_weak();
    let ql_weak_for_close = quicklook_win.as_weak();

    quicklook_win.on_close_clicked(move || {
        set_quicklook_open(false);
        if let Some(ql) = ql_weak_for_close.upgrade() {
            ql.hide().ok();
        }
    });

    let curr_path_for_open = Arc::clone(&current_viewed_path);
    let ql_weak_for_open = quicklook_win.as_weak();
    quicklook_win.on_open_with_clicked(move || {
        if let Ok(lock) = curr_path_for_open.lock() {
            if let Some(p) = lock.as_ref() {
                let p_str = p.to_string_lossy().to_string();
                let p_hstring = HSTRING::from(p_str.as_str());
                unsafe {
                    let _ = ShellExecuteW(
                        None,
                        w!("open"),
                        &p_hstring,
                        None,
                        None,
                        SW_SHOWNORMAL,
                    );
                }
            }
        }
        set_quicklook_open(false);
        if let Some(ql) = ql_weak_for_open.upgrade() {
            ql.hide().ok();
        }
    });

    let code_src_for_search = Arc::clone(&current_code_source);
    let ql_weak_for_search = quicklook_win.as_weak();
    quicklook_win.on_code_search_changed(move |query| {
        let maybe_src = code_src_for_search.lock().unwrap().clone();
        if let (Some((raw_text, ext, file_name)), Some(ql)) = (maybe_src, ql_weak_for_search.upgrade()) {
            let filtered = filter_code_lines(&raw_text, &ext, &file_name, query.as_str(), 300);
            let match_count = filtered.len();
            ql.set_code_lines(to_slint_code_lines(filtered));
            if query.trim().is_empty() {
                let total = raw_text.lines().count().max(1);
                ql.set_code_stats(format!("{total} строк").into());
            } else {
                ql.set_code_stats(format!("Найдено строк: {match_count}").into());
            }
        }
    });

    let ql_weak_on_close = quicklook_win.as_weak();
    set_on_close(move || {
        let ql_weak_inner = ql_weak_on_close.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ql) = ql_weak_inner.upgrade() {
                ql.hide().ok();
            }
        });
    });

    let curr_path_for_trigger = Arc::clone(&current_viewed_path);
    let code_src_for_trigger = Arc::clone(&current_code_source);
    let size_svc_for_trigger = Arc::clone(&size_service);
    set_on_trigger(move |path| {
        let path_clone = path.clone();
        if let Ok(mut lock) = curr_path_for_trigger.lock() {
            *lock = Some(path_clone.clone());
        }
        let ql_weak_inner = ql_weak.clone();
        let code_src_inner = Arc::clone(&code_src_for_trigger);
        let size_svc_inner = Arc::clone(&size_svc_for_trigger);
        let _ = slint::invoke_from_event_loop(move || {
            let active_hwnd = unsafe { GetForegroundWindow() };
            if let Some(ql) = ql_weak_inner.upgrade() {
                let fx = explorer_fx::get_config();
                apply_theme_to_quicklook(&ql, &fx.theme_mode);

                let preview = quick_look::load_file_preview_with_service(&path_clone, Some(&size_svc_inner));

                if !preview.raw_text.is_empty() {
                    *code_src_inner.lock().unwrap() = Some((
                        preview.raw_text.clone(),
                        preview.code_ext.clone(),
                        preview.file_name.clone(),
                    ));
                } else {
                    *code_src_inner.lock().unwrap() = None;
                }

                ql.set_image_actual_size(false);
                ql.set_code_search_visible(false);
                ql.set_code_search_query("".into());

                ql.set_file_name(preview.file_name.into());
                ql.set_file_path(preview.file_path.into());
                ql.set_file_size(preview.file_size.into());
                ql.set_metadata_badge(preview.metadata_badge.into());
                ql.set_file_icon(preview.file_icon.into());
                ql.set_view_mode(preview.view_mode as i32);

                if let Some(img) = preview.image {
                    ql.set_image_preview(img);
                }
                ql.set_image_width(preview.image_width as i32);
                ql.set_image_height(preview.image_height as i32);
                ql.set_has_transparency(preview.has_transparency);

                ql.set_code_lines(to_slint_code_lines(preview.code_lines));
                ql.set_code_language(preview.code_language.into());
                ql.set_code_stats(preview.code_stats.into());

                ql.set_zip_summary(preview.zip_summary.into());
                let zip_items: Vec<ZipEntryItem> = preview
                    .zip_entries
                    .into_iter()
                    .map(|e| ZipEntryItem {
                        name: e.name.into(),
                        size: e.size_formatted.into(),
                        is_dir: e.is_dir,
                    })
                    .collect();
                ql.set_zip_entries(ModelRc::new(VecModel::from(zip_items)));

                ql.set_folder_items_count(preview.folder_items_count as i32);
                ql.set_folder_total_size(preview.folder_total_size.into());
                ql.set_folder_tag(preview.folder_tag.into());
                ql.set_folder_details(preview.folder_details.into());

                ql.set_media_title(preview.media_title.into());
                ql.set_media_info(preview.media_info.into());
                ql.set_action_button_text(preview.action_button_text.into());

                ql.show().ok();

                let work_rect = get_work_area_for_window(active_hwnd);
                let (target_w, target_h) = match preview.view_mode {
                    ViewMode::Image | ViewMode::Pdf if preview.image_width > 0 && preview.image_height > 0 => {
                        calculate_adaptive_window_size(preview.image_width, preview.image_height, work_rect)
                    }
                    ViewMode::Code => (840, 590),
                    ViewMode::Generic | ViewMode::Media => (640, 440),
                    _ => (780, 530),
                };

                if let Some(hwnd) = get_quicklook_hwnd() {
                    set_quicklook_hwnd_for_mouse(hwnd);
                    let is_dark = detect_system_theme(&fx.theme_mode).is_dark;
                    apply_window_styling_and_position(hwnd, target_w, target_h, work_rect, is_dark);
                }
            }
        });
    });

    {
        let set_weak_hotkey = settings_win.as_weak();
        set_on_fx_hotkey(move || {
            let weak_inner = set_weak_hotkey.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_inner.upgrade() {
                    let cfg = explorer_fx::get_config();
                    sync_fx_to_settings_ui(&ui, &cfg);
                }
            });
        });
    }

    log_app("Starting keyboard and mouse hooks");
    if let Err(e) = start_keyboard_hook() {
        log_app(&format!("Failed to start keyboard hook: {}", e));
    } else {
        log_app("Keyboard hook started successfully");
    }

    let ql_weak_mouse_close = quicklook_win.as_weak();
    set_on_mouse_close(move || {
        let ql_weak_inner = ql_weak_mouse_close.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ql) = ql_weak_inner.upgrade() {
                ql.hide().ok();
            }
        });
    });

    if let Err(e) = start_mouse_hook() {
        log_app(&format!("Failed to start mouse hook: {}", e));
    } else {
        log_app("Mouse hook started successfully");
    }

    // 6. Обработчики окна настроек
    {
        let reg_clone = Arc::clone(&registry_rc);
        let set_weak = settings_win.as_weak();
        settings_win.on_untag_folder_clicked(move |folder_path| {
            let p = PathBuf::from(folder_path.as_str());
            reset_item(&p).ok();
            let mut reg = reg_clone.lock().unwrap();
            reg.remove(&p);
            let _ = reg.save();
            if let Some(ui) = set_weak.upgrade() {
                let q = ui.get_folder_search_query().to_string();
                let tf = ui.get_folder_tag_filter().to_string();
                refresh_folders_in_settings(&ui, &reg, &q, &tf);
            }
        });
    }

    settings_win.on_open_folder_clicked(|folder_path| {
        let p = PathBuf::from(folder_path.as_str());
        if p.is_file() {
            let mut cmd = std::process::Command::new("explorer");
            use std::os::windows::process::CommandExt;
            cmd.raw_arg(format!("/select,\"{}\"", p.to_string_lossy()));
            let _ = cmd.spawn();
        } else {
            let _ = std::process::Command::new("explorer").arg(folder_path.as_str()).spawn();
        }
    });

    {
        let reg_clone = Arc::clone(&registry_rc);
        let set_weak = settings_win.as_weak();
        settings_win.on_folder_filter_changed(move |query, tag_filter| {
            if let Some(ui) = set_weak.upgrade() {
                let reg = reg_clone.lock().unwrap();
                refresh_folders_in_settings(&ui, &reg, query.as_str(), tag_filter.as_str());
            }
        });
    }

    {
        let reg_clone = Arc::clone(&registry_rc);
        let size_svc_refresh = Arc::clone(&size_service);
        let set_weak = settings_win.as_weak();
        settings_win.on_refresh_folders_clicked(move || {
            let reg_arc = Arc::clone(&reg_clone);
            let svc = Arc::clone(&size_svc_refresh);
            let weak = set_weak.clone();
            std::thread::spawn(move || {
                let paths: Vec<PathBuf> = {
                    let mut reg = reg_arc.lock().unwrap();
                    *reg = FolderRegistry::load();
                    reconcile_registry_paths(&mut reg);
                    reg.all().iter().map(|r| r.path.clone()).collect()
                };

                let mut updates: Vec<(PathBuf, u64)> = Vec::new();
                for p in paths {
                    if p.is_dir() {
                        let res = svc.get_or_compute(&p);
                        updates.push((p, res.bytes));
                    } else if p.is_file() {
                        let bytes = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                        updates.push((p, bytes));
                    }
                }

                {
                    let mut reg = reg_arc.lock().unwrap();
                    for rec in reg.all_mut() {
                        if let Some((_, bytes)) = updates.iter().find(|(p, _)| *p == rec.path) {
                            rec.cached_size_bytes = Some(*bytes);
                        }
                    }
                    let _ = reg.save();
                }

                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        let reg = reg_arc.lock().unwrap();
                        let q = ui.get_folder_search_query().to_string();
                        let tf = ui.get_folder_tag_filter().to_string();
                        refresh_folders_in_settings(&ui, &reg, &q, &tf);
                        sync_fx_to_settings_ui(&ui, &explorer_fx::get_config());
                    }
                });
            });
        });
    }

    {
        let tags_clone = Arc::clone(&tags_store_rc);
        let set_weak_tags = settings_win.as_weak();
        settings_win.on_add_tag_clicked(move |new_tag, color_hex| {
            let mut store = tags_clone.lock().unwrap();
            let normalized_color = normalize_color_hex(color_hex.as_str());
            if store.add_tag_with_color(new_tag.as_str(), normalized_color) {
                if let Some(ui) = set_weak_tags.upgrade() {
                    refresh_tags_in_settings(&ui, &store);
                }
            }
        });
    }

    {
        let tags_clone2 = Arc::clone(&tags_store_rc);
        let set_weak_tags2 = settings_win.as_weak();
        settings_win.on_delete_tag_clicked(move |tag_to_remove| {
            let mut store = tags_clone2.lock().unwrap();
            if store.remove_tag(tag_to_remove.as_str()) {
                if let Some(ui) = set_weak_tags2.upgrade() {
                    refresh_tags_in_settings(&ui, &store);
                }
            }
        });
    }

    settings_win.on_autostart_toggled(|enabled| {
        let _ = set_autostart_enabled(enabled);
    });

    settings_win.on_quicklook_toggled(|enabled| {
        set_quicklook_enabled(enabled);
    });

    settings_win.on_clear_icon_cache_clicked(|| {
        if let Ok(app_data) = std::env::var("APPDATA") {
            let cache_dir = PathBuf::from(app_data).join("ExplorerTags").join("CustomIcons");
            if cache_dir.is_dir() {
                let _ = std::fs::remove_dir_all(&cache_dir);
                let _ = std::fs::create_dir_all(&cache_dir);
            }
        }
    });

    {
        let set_weak_test = settings_win.as_weak();
        settings_win.on_generate_test_color(move |hex| {
            if let Some(rgb) = parse_hex_color(hex.as_str()) {
                if let Ok(icon_path) = get_or_create_tinted_icon(rgb) {
                    if let Some(img) = load_ico_as_slint_image(&icon_path) {
                        if let Some(ui) = set_weak_test.upgrade() {
                            ui.set_test_icon_preview(img);
                        }
                    }
                }
            }
        });
    }

    // Тема приложения
    {
        let set_weak_theme = settings_win.as_weak();
        let ql_weak_theme = quicklook_win.as_weak();
        settings_win.on_theme_mode_changed(move |mode_idx| {
            let mode_str = match mode_idx {
                1 => "dark",
                2 => "light",
                _ => "auto",
            };
            let mut cfg = explorer_fx::get_config();
            cfg.theme_mode = mode_str.to_string();
            explorer_fx::update_config(cfg);

            if let (Some(sw), Some(qw)) = (set_weak_theme.upgrade(), ql_weak_theme.upgrade()) {
                apply_theme_to_windows(&sw, &qw, mode_str);
            }
        });
    }

    // Управление Видом Проводника и размерами папок
    {
        let set_weak_fx = settings_win.as_weak();
        let size_svc_fx = Arc::clone(&size_service);
        settings_win.on_fx_config_changed(move || {
            if let Some(ui) = set_weak_fx.upgrade() {
                let mut cfg = explorer_fx::get_config();
                cfg.opacity_enabled = ui.get_fx_enabled();
                cfg.active_opacity = ui.get_fx_active_opacity().clamp(30, 100) as u8;
                cfg.inactive_opacity = ui.get_fx_inactive_opacity().clamp(30, 100) as u8;
                cfg.border_mode = BorderMode::from_index(ui.get_fx_border_mode());
                cfg.backdrop_mode = BackdropMode::from_index(ui.get_fx_backdrop_mode());
                cfg.always_on_top = ui.get_fx_always_on_top();
                cfg.hide_focus_rect = ui.get_fx_hide_focus_border();
                cfg.translucent_menus = ui.get_fx_translucent_menus();
                cfg.translucent_explorer_views = ui.get_fx_translucent_views();
                cfg.zebra_stripes = ui.get_fx_zebra_stripes();
                cfg.folder_size_enabled = ui.get_fx_folder_size_enabled();
                cfg.io_load = IoLoadProfile::from_index(ui.get_fx_io_load());
                cfg.skip_network_drives = !ui.get_fx_include_network();
                cfg.mix_folders_when_sorting = ui.get_fx_mix_sort();

                size_svc_fx.update_options(FolderSizeOptions {
                    skip_system: cfg.skip_system_folders,
                    skip_network: cfg.skip_network_drives,
                    time_budget_ms: 0,
                    io_load: cfg.io_load,
                });
                explorer_fx::update_config(cfg);
            }
        });
    }

    {
        let set_weak_reset = settings_win.as_weak();
        settings_win.on_reset_fx_defaults_clicked(move || {
            let mut cfg = explorer_fx::get_config();
            cfg.opacity_enabled = false;
            cfg.border_mode = BorderMode::Default;
            cfg.backdrop_mode = BackdropMode::None;
            cfg.always_on_top = false;
            cfg.hide_focus_rect = false;
            cfg.translucent_menus = false;
            cfg.translucent_explorer_views = true;
            cfg.zebra_stripes = false;
            explorer_fx::update_config(cfg.clone());
            explorer_fx::restore_all_windows();
            if let Some(ui) = set_weak_reset.upgrade() {
                sync_fx_to_settings_ui(&ui, &cfg);
            }
        });
    }

    {
        let size_svc_clear = Arc::clone(&size_service);
        settings_win.on_clear_size_cache_clicked(move || {
            size_svc_clear.clear_cache();
        });
    }

    {
        let set_weak_attach = settings_win.as_weak();
        settings_win.on_attach_explorer_hooks_clicked(move || {
            let weak = set_weak_attach.clone();
            std::thread::spawn(move || {
                let st = hook_injector::attach_to_all_explorers(true);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_native_hooks_status_text(st.status_text.into());
                    }
                });
            });
        });
    }

    // 7. Действия системного трея
    let set_weak_tray = settings_win.as_weak();
    let ql_weak_tray = quicklook_win.as_weak();
    let reg_for_show = Arc::clone(&registry_rc);
    let tags_for_show = Arc::clone(&tags_store_rc);

    set_tray_action_callback(move |cmd| {
        match cmd {
            1001 => {
                let set_weak_inner = set_weak_tray.clone();
                let ql_weak_inner = ql_weak_tray.clone();
                let reg_inner = Arc::clone(&reg_for_show);
                let tags_inner = Arc::clone(&tags_for_show);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = set_weak_inner.upgrade() {
                        let fx = explorer_fx::get_config();
                        if let Some(ql) = ql_weak_inner.upgrade() {
                            apply_theme_to_windows(&ui, &ql, &fx.theme_mode);
                        }

                        let mut reg = reg_inner.lock().unwrap();
                        *reg = FolderRegistry::load();
                        reconcile_registry_paths(&mut reg);

                        let mut store = tags_inner.lock().unwrap();
                        *store = TagsStore::load();

                        let q = ui.get_folder_search_query().to_string();
                        let tf = ui.get_folder_tag_filter().to_string();
                        refresh_folders_in_settings(&ui, &reg, &q, &tf);
                        refresh_tags_in_settings(&ui, &store);
                        sync_fx_to_settings_ui(&ui, &fx);
                        ui.show().ok();

                        if let Ok(hwnd) = unsafe { FindWindowW(None, w!("Параметры ExplorerTags")) } {
                            if !hwnd.0.is_null() {
                                let is_dark = detect_system_theme(&fx.theme_mode).is_dark;
                                apply_dwm_dark_flag(hwnd, is_dark);
                            }
                        }
                    }
                });
            }
            1002 => {
                let icons = find_icons_directory();
                let _ = std::process::Command::new("explorer").arg(icons).spawn();
            }
            1003 => {
                let _ = slint::invoke_from_event_loop(|| {
                    stop_keyboard_hook();
                    stop_mouse_hook();
                    explorer_fx::stop_explorer_fx_controller();
                    let _ = slint::quit_event_loop();
                });
            }
            _ => {}
        }
    });

    log_app("Entering slint::run_event_loop_until_quit");
    let res = slint::run_event_loop_until_quit();
    log_app(&format!("slint::run_event_loop_until_quit returned: {:?}", res));
    size_service.flush_to_disk();
    stop_keyboard_hook();
    stop_mouse_hook();
    explorer_fx::stop_explorer_fx_controller();

    res.map_err(|e| Box::new(e) as Box<dyn std::error::Error>)
}

fn reconcile_registry_paths(registry: &mut FolderRegistry) -> bool {
    let mut changed = false;
    for rec in registry.all_mut() {
        if !rec.path.exists() {
            if let (Some(vol), Some(fid)) = (rec.volume_serial, rec.file_id.as_deref()) {
                if let Some(resolved) = resolve_folder_by_file_id(vol, fid) {
                    if resolved != rec.path {
                        rec.path = resolved;
                        changed = true;
                    }
                }
            }
        }
    }
    if changed {
        let _ = registry.save();
    }
    changed
}

fn to_slint_code_lines(lines: Vec<quick_look::HighlightLineData>) -> ModelRc<HighlightLine> {
    let code_models: Vec<HighlightLine> = lines
        .into_iter()
        .map(|l| {
            let spans: Vec<HighlightSpan> = l
                .spans
                .into_iter()
                .map(|s| HighlightSpan {
                    text: s.text.into(),
                    color: slint::Color::from_rgb_u8(s.color_rgb[0], s.color_rgb[1], s.color_rgb[2]),
                })
                .collect();
            HighlightLine {
                line_number: l.line_number as i32,
                spans: ModelRc::new(VecModel::from(spans)),
            }
        })
        .collect();
    ModelRc::new(VecModel::from(code_models))
}

fn apply_theme_to_windows(settings: &SettingsWindow, ql: &QuickLookWindow, theme_mode: &str) {
    let theme = detect_system_theme(theme_mode);
    let accent = slint::Color::from_rgb_u8(theme.accent_rgb[0], theme.accent_rgb[1], theme.accent_rgb[2]);
    settings.set_dark_mode(theme.is_dark);
    settings.set_accent_color(accent);
    apply_theme_to_quicklook(ql, theme_mode);
}

fn apply_theme_to_quicklook(ql: &QuickLookWindow, theme_mode: &str) {
    let theme = detect_system_theme(theme_mode);
    let accent = slint::Color::from_rgb_u8(theme.accent_rgb[0], theme.accent_rgb[1], theme.accent_rgb[2]);
    ql.set_dark_mode(theme.is_dark);
    ql.set_accent_color(accent);
}

fn sync_fx_to_settings_ui(ui: &SettingsWindow, cfg: &ExplorerFxConfig) {
    ui.set_fx_enabled(cfg.opacity_enabled);
    ui.set_fx_active_opacity(cfg.active_opacity as i32);
    ui.set_fx_inactive_opacity(cfg.inactive_opacity as i32);
    ui.set_fx_border_mode(cfg.border_mode.as_index());
    ui.set_fx_backdrop_mode(cfg.backdrop_mode.as_index());
    ui.set_fx_always_on_top(cfg.always_on_top);
    ui.set_fx_hide_focus_border(cfg.hide_focus_rect);
    ui.set_fx_translucent_menus(cfg.translucent_menus);
    ui.set_fx_translucent_views(cfg.translucent_explorer_views);
    ui.set_fx_zebra_stripes(cfg.zebra_stripes);
    ui.set_fx_folder_size_enabled(cfg.folder_size_enabled);
    ui.set_fx_io_load(cfg.io_load.as_index());
    ui.set_fx_include_network(!cfg.skip_network_drives);
    ui.set_fx_mix_sort(cfg.mix_folders_when_sorting);
    ui.set_theme_mode(match cfg.theme_mode.as_str() {
        "dark" => 1,
        "light" => 2,
        _ => 0,
    });

    let ev_status = if is_everything_ipc_available() {
        "Voidtools Everything: подключён (мгновенные размеры папок)"
    } else {
        "Everything не обнаружен: постоянный кэш на диске и точечное отслеживание ФС"
    };
    ui.set_everything_status_text(ev_status.into());

    let hooks_status = hook_injector::get_native_hooks_status();
    ui.set_native_hooks_status_text(hooks_status.status_text.into());
}

fn refresh_folders_in_settings(
    ui: &SettingsWindow,
    registry: &FolderRegistry,
    search_query: &str,
    tag_filter: &str,
) {
    let q = search_query.trim().to_lowercase();
    let tf = tag_filter.trim();
    let mut entries = Vec::new();

    for r in registry.all() {
        let tags_display = r.display_tags();
        let path_str = r.path.to_string_lossy().to_string();

        if !tf.is_empty() && !r.effective_tags().iter().any(|t| t == tf) {
            continue;
        }
        if !q.is_empty()
            && !path_str.to_lowercase().contains(&q)
            && !tags_display.to_lowercase().contains(&q)
        {
            continue;
        }

        let size_text = r
            .cached_size_bytes
            .map(format_size_human)
            .unwrap_or_default();

        let date_str = if r.updated_at > 0 {
            format!("ID: {}", r.updated_at)
        } else {
            String::new()
        };

        entries.push(FolderEntry {
            path: path_str.into(),
            tag: tags_display.into(),
            updated_at: date_str.into(),
            size_text: size_text.into(),
        });
    }
    ui.set_folders_list(ModelRc::new(VecModel::from(entries)));
}

fn refresh_tags_in_settings(ui: &SettingsWindow, store: &TagsStore) {
    let slint_strings: Vec<slint::SharedString> = store
        .tags()
        .iter()
        .map(|s| slint::SharedString::from(s.as_str()))
        .collect();
    ui.set_tags_list(ModelRc::new(VecModel::from(slint_strings)));

    let tag_items: Vec<TagEntryItem> = store
        .items()
        .iter()
        .map(|t| TagEntryItem {
            name: t.name.as_str().into(),
            color_hex: t.color_hex.clone().unwrap_or_default().into(),
        })
        .collect();
    ui.set_tag_entries(ModelRc::new(VecModel::from(tag_items)));
}

fn normalize_color_hex(raw: &str) -> Option<String> {
    let clean = raw.trim().trim_start_matches('#');
    if clean.len() == 6 && clean.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(format!("#{}", clean.to_uppercase()))
    } else {
        None
    }
}

fn find_icons_directory() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join("Icons");
            if candidate.is_dir() {
                return candidate;
            }
        }
    }

    if let Ok(app_data) = std::env::var("APPDATA") {
        let candidate = PathBuf::from(app_data).join("ExplorerTags").join("Icons");
        if candidate.is_dir() {
            return candidate;
        }
    }

    PathBuf::from("Icons")
}

fn parse_hex_color(hex: &str) -> Option<[u8; 3]> {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
    Some([r, g, b])
}

fn load_ico_as_slint_image(ico_path: &Path) -> Option<slint::Image> {
    if let Ok(img) = slint::Image::load_from_path(ico_path) {
        return Some(img);
    }
    let dyn_img = image::open(ico_path).ok()?;
    let rgba = dyn_img.into_rgba8();
    let (width, height) = rgba.dimensions();

    let buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        rgba.as_raw(),
        width,
        height,
    );

    Some(slint::Image::from_rgba8(buffer))
}

fn get_quicklook_hwnd() -> Option<HWND> {
    unsafe {
        if let Ok(hwnd) = FindWindowW(None, w!("ExplorerTags QuickLook")) {
            if !hwnd.0.is_null() {
                return Some(hwnd);
            }
        }
        None
    }
}

fn get_work_area_for_window(reference_hwnd: HWND) -> RECT {
    unsafe {
        let hmon = MonitorFromWindow(reference_hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return mi.rcWork;
        }
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        }
    }
}

fn calculate_adaptive_window_size(img_w: u32, img_h: u32, work_rect: RECT) -> (i32, i32) {
    let screen_w = (work_rect.right - work_rect.left).max(640);
    let screen_h = (work_rect.bottom - work_rect.top).max(480);

    let max_w = (screen_w * 75 / 100).min(1400);
    let max_h = (screen_h * 80 / 100).min(900);
    let header_h = 42;
    let max_content_h = max_h - header_h;

    let aspect = img_w as f32 / img_h.max(1) as f32;

    let mut content_w = img_w as f32;
    let mut content_h = img_h as f32;

    if content_w > max_w as f32 {
        content_w = max_w as f32;
        content_h = content_w / aspect;
    }

    if content_h > max_content_h as f32 {
        content_h = max_content_h as f32;
        content_w = content_h * aspect;
    }

    let target_w = (content_w.round() as i32).max(580);
    let target_h = (content_h.round() as i32 + header_h).max(380);

    (target_w, target_h)
}

fn apply_dwm_dark_flag(hwnd: HWND, is_dark: bool) {
    unsafe {
        let dark: i32 = if is_dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

fn apply_window_styling_and_position(
    hwnd: HWND,
    width: i32,
    height: i32,
    work_rect: RECT,
    is_dark: bool,
) {
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style | (WS_EX_NOACTIVATE.0 as isize));

        apply_dwm_dark_flag(hwnd, is_dark);

        let corner: i32 = DWMWCP_ROUND.0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as _,
            std::mem::size_of::<i32>() as u32,
        );

        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
        let work_w = (work_rect.right - work_rect.left).max(400);
        let work_h = (work_rect.bottom - work_rect.top).max(320);

        let scaled_w = ((width as f32) * scale).round() as i32;
        let scaled_h = ((height as f32) * scale).round() as i32;
        let final_w = scaled_w.min((work_w * 92) / 100);
        let final_h = scaled_h.min((work_h * 92) / 100);

        let x = work_rect.left + (work_w - final_w) / 2;
        let y = work_rect.top + (work_h - final_h) / 2;

        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            final_w,
            final_h,
            SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}
