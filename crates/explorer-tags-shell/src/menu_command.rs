use std::path::PathBuf;
use windows::core::{implement, PCWSTR, PWSTR, Result, GUID};
use windows::Win32::Foundation::{BOOL, E_INVALIDARG, E_OUTOFMEMORY};
use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree, IBindCtx};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Threading::{
    CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTF_USESHOWWINDOW,
    STARTUPINFOW,
};
use windows::Win32::System::SystemServices::SFGAO_FOLDER;
use windows::Win32::UI::Shell::{
    IEnumExplorerCommand, IExplorerCommand, IExplorerCommand_Impl, IShellItemArray,
    SIGDN_FILESYSPATH,
};

const ECS_ENABLED: u32 = 0;
const ECF_DEFAULT: u32 = 0;

enum SelectionKind {
    FoldersOnly,
    FilesOnly,
    MixedOrUnknown,
}

fn classify_selection(psiitemarray: Option<&IShellItemArray>) -> SelectionKind {
    let Some(items) = psiitemarray else {
        return SelectionKind::FoldersOnly;
    };
    let Ok(count) = (unsafe { items.GetCount() }) else {
        return SelectionKind::FoldersOnly;
    };
    if count == 0 {
        return SelectionKind::FoldersOnly;
    }

    let mut has_dir = false;
    let mut has_file = false;
    for i in 0..count {
        if let Ok(item) = unsafe { items.GetItemAt(i) } {
            if let Ok(attrs) = unsafe { item.GetAttributes(SFGAO_FOLDER) } {
                if (attrs.0 & SFGAO_FOLDER.0) != 0 {
                    has_dir = true;
                } else {
                    has_file = true;
                }
            }
        }
    }

    match (has_dir, has_file) {
        (true, false) => SelectionKind::FoldersOnly,
        (false, true) => SelectionKind::FilesOnly,
        _ => SelectionKind::MixedOrUnknown,
    }
}

#[implement(IExplorerCommand)]
pub struct MainMenuCommand;

impl MainMenuCommand {
    pub fn new() -> Self {
        crate::dll_add_ref();
        Self
    }
}

impl Drop for MainMenuCommand {
    fn drop(&mut self) {
        crate::dll_release();
    }
}

fn alloc_pwstr(s: &str) -> Result<PWSTR> {
    let wide: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let bytes_len = wide.len() * std::mem::size_of::<u16>();
        let mem = CoTaskMemAlloc(bytes_len) as *mut u16;
        if mem.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), mem, wide.len());
        Ok(PWSTR(mem))
    }
}

impl IExplorerCommand_Impl for MainMenuCommand_Impl {
    fn GetTitle(&self, psiitemarray: Option<&IShellItemArray>) -> Result<PWSTR> {
        let title = match classify_selection(psiitemarray) {
            SelectionKind::FoldersOnly => "Настроить папку...",
            SelectionKind::FilesOnly => "Настроить теги файла...",
            SelectionKind::MixedOrUnknown => "Настроить теги...",
        };
        alloc_pwstr(title)
    }

    fn GetIcon(&self, _psiitemarray: Option<&IShellItemArray>) -> Result<PWSTR> {
        let icon_spec = find_menu_icon_spec();
        alloc_pwstr(&icon_spec)
    }

    fn GetToolTip(&self, psiitemarray: Option<&IShellItemArray>) -> Result<PWSTR> {
        let tip = match classify_selection(psiitemarray) {
            SelectionKind::FoldersOnly => "Изменить цвет, иконку и теги папки",
            SelectionKind::FilesOnly => "Назначить теги файлу",
            SelectionKind::MixedOrUnknown => "Назначить теги выбранным объектам",
        };
        alloc_pwstr(tip)
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(GUID::zeroed())
    }

    fn GetState(&self, _psiitemarray: Option<&IShellItemArray>, _foktobeslow: BOOL) -> Result<u32> {
        Ok(ECS_ENABLED)
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_DEFAULT)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        // Одиночный пункт меню без выпадающих подпунктов
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }

    fn Invoke(
        &self,
        psiitemarray: Option<&IShellItemArray>,
        _pbc: Option<&IBindCtx>,
    ) -> Result<()> {
        let Some(items) = psiitemarray else {
            return Err(E_INVALIDARG.into());
        };

        let count = unsafe { items.GetCount()? };
        let mut paths = Vec::new();

        for i in 0..count {
            unsafe {
                if let Ok(item) = items.GetItemAt(i) {
                    if let Ok(name_pwstr) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                        if let Ok(path_str) = name_pwstr.to_string() {
                            paths.push(path_str);
                        }
                        CoTaskMemFree(Some(name_pwstr.0 as _));
                    }
                }
            }
        }

        if paths.is_empty() {
            return Ok(());
        }

        let exe_path = find_ui_executable();
        if !exe_path.exists() {
            return Ok(());
        }

        let mut cmd_line = format!("\"{}\"", exe_path.to_string_lossy());
        for p in &paths {
            cmd_line.push(' ');
            cmd_line.push('"');
            cmd_line.push_str(p);
            cmd_line.push('"');
        }

        let mut cmd_wide: Vec<u16> = cmd_line.encode_utf16().chain(std::iter::once(0)).collect();

        unsafe {
            let si = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                dwFlags: STARTF_USESHOWWINDOW,
                wShowWindow: 1, // SW_SHOWNORMAL
                ..Default::default()
            };
            let mut pi = PROCESS_INFORMATION::default();

            let success = CreateProcessW(
                PCWSTR::null(),
                PWSTR(cmd_wide.as_mut_ptr()),
                None,
                None,
                false,
                PROCESS_CREATION_FLAGS(0),
                None,
                PCWSTR::null(),
                &si,
                &mut pi,
            );

            if success.is_ok() {
                windows::Win32::Foundation::CloseHandle(pi.hProcess).ok();
                windows::Win32::Foundation::CloseHandle(pi.hThread).ok();
            }
        }

        Ok(())
    }
}

fn find_ui_executable() -> PathBuf {
    unsafe {
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(crate::get_hinstance(), &mut buf);
        if len > 0 {
            let dll_path = String::from_utf16_lossy(&buf[..len as usize]);
            let p = PathBuf::from(dll_path);
            if let Some(parent) = p.parent() {
                let candidate = parent.join("ExplorerTagsUI.exe");
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }

    if let Ok(app_data) = std::env::var("APPDATA") {
        let candidate = PathBuf::from(app_data)
            .join("ExplorerTags")
            .join("ExplorerTagsUI.exe");
        if candidate.is_file() {
            return candidate;
        }
    }

    PathBuf::from("ExplorerTagsUI.exe")
}

/// Возвращает путь к фирменной иконке для пункта контекстного меню
/// (`assets\brand\explorertags.ico` рядом с DLL или встроенный ресурс `ExplorerTags.dll,0`).
pub fn find_menu_icon_spec() -> String {
    unsafe {
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(crate::get_hinstance(), &mut buf);
        if len > 0 {
            let dll_path = String::from_utf16_lossy(&buf[..len as usize]);
            let p = PathBuf::from(&dll_path);
            if let Some(parent) = p.parent() {
                let brand_ico = parent.join("assets").join("brand").join("explorertags.ico");
                if brand_ico.is_file() {
                    return brand_ico.to_string_lossy().to_string();
                }
            }
            return format!("{dll_path},0");
        }
    }

    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let ico_path = PathBuf::from(local_app_data)
            .join("Programs")
            .join("ExplorerTags")
            .join("assets")
            .join("brand")
            .join("explorertags.ico");
        if ico_path.is_file() {
            return ico_path.to_string_lossy().to_string();
        }
    }

    "shell32.dll,3".to_string()
}
