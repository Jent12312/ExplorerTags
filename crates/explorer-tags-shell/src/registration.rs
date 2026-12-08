use std::path::PathBuf;
use windows::core::{PCWSTR, Result, HRESULT};
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, HMODULE, S_OK};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    KEY_ALL_ACCESS, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    PSRegisterPropertySchema, PSUnregisterPropertySchema,
};

const MENU_CLSID_STR: &str = "{A1B2C3D4-1111-4444-8888-E5F6A7B8C9D0}";
const PROP_CLSID_STR: &str = "{A1B2C3D4-2222-4444-8888-E5F6A7B8C9D1}";

const FILE_PREVIEW_DETAILS: &str = "prop:*ExplorerTags.ProjectTag;System.DateModified;System.Size;System.DateCreated;*System.StorageProviderState;*System.OfflineAvailability;*System.OfflineStatus;*System.SharedWith";
const FILE_FULL_DETAILS: &str = "prop:System.PropGroup.FileSystem;System.ItemNameDisplay;*ExplorerTags.ProjectTag;System.ItemTypeText;System.ItemFolderPathDisplay;System.Size;System.DateCreated;System.DateModified;System.FileAttributes;*System.StorageProviderState;*System.OfflineAvailability;*System.OfflineStatus;*System.SharedWith;*System.FileOwner;*System.ComputerName";
const FILE_INFO_TIP: &str = "prop:System.ItemTypeText;*ExplorerTags.ProjectTag;System.Size;System.DateModified";

const FOLDER_TYPE_GUIDS: &[&str] = &[
    "{5c4f28b5-f869-4e84-8e60-f11db97c5cc7}", // Generic
    "{7d49d726-3c21-4f05-99aa-fdc2c9474656}", // Documents
    "{885a186e-a440-4ada-812b-db871b942259}", // Downloads
    "{b3690e58-e961-423b-b687-386ebfd83239}", // Pictures
    "{94d6ddcc-4a68-4175-a374-bd584a510b78}", // Music
    "{5fa96407-7e77-483c-ac93-691d05850de8}", // Videos
    "{4F01EBC5-2385-41f2-A28E-2C5C91FB56E0}", // StorageProviderGeneric
    "{DD61BD66-70E8-48dd-9655-65C5E1AAC2D1}", // StorageProviderDocuments
    "{da3f6866-35fe-4229-821a-26553a67fc18}", // Generic.LibraryFolder
    "{3f98a740-839c-4af7-8c36-5badfb33d5fd}", // Documents.LibraryFolder
];

/// Устаревшие статические shell-глаголы прошлых версий (v1.x / ранняя v2.0),
/// указывавшие на %APPDATA%\ExplorerTags\ExplorerTagsUI.exe и вызывавшие
/// ошибку «Приложение не найдено» при переезде в %LOCALAPPDATA%\Programs\ExplorerTags.
const LEGACY_SHELL_VERB_KEYS: &[&str] = &[
    "Software\\Classes\\Directory\\shell\\ExplorerTagsMenu",
    "Software\\Classes\\Directory\\shell\\ExplorerTags\\command",
    "Software\\Classes\\Folder\\shell\\ExplorerTags",
    "Software\\Classes\\Folder\\shell\\ExplorerTagsMenu",
    "Software\\Classes\\*\\shell\\ExplorerTags\\command",
];

fn cleanup_legacy_shell_verbs(root: HKEY) {
    for key in LEGACY_SHELL_VERB_KEYS {
        let _ = reg_delete_tree(root, key);
    }
}

pub fn register_server(hmodule: HMODULE) -> HRESULT {
    let dll_path = match get_module_path(hmodule) {
        Some(p) => p,
        None => return windows::Win32::Foundation::E_FAIL,
    };

    let dll_path_str = dll_path.to_string_lossy().to_string();

    // 1. Регистрируем схему свойств (тихо, без всплывающих окон)
    if let Some(schema_path) = find_schema_path(&dll_path) {
        let schema_wide: Vec<u16> = schema_path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            PSRegisterPropertySchema(PCWSTR(schema_wide.as_ptr())).ok();
        }
    }

    // 2. Регистрируем COM-классы в HKCU\Software\Classes
    let root = HKEY_CURRENT_USER;
    let _ = reg_set_string(
        root,
        &format!("Software\\Classes\\CLSID\\{MENU_CLSID_STR}"),
        "",
        "ExplorerTags Context Menu",
    );
    let _ = reg_set_string(
        root,
        &format!("Software\\Classes\\CLSID\\{MENU_CLSID_STR}\\InProcServer32"),
        "",
        &dll_path_str,
    );
    let _ = reg_set_string(
        root,
        &format!("Software\\Classes\\CLSID\\{MENU_CLSID_STR}\\InProcServer32"),
        "ThreadingModel",
        "Apartment",
    );

    let _ = reg_set_string(
        root,
        &format!("Software\\Classes\\CLSID\\{PROP_CLSID_STR}"),
        "",
        "ExplorerTags Property Handler",
    );
    let _ = reg_set_string(
        root,
        &format!("Software\\Classes\\CLSID\\{PROP_CLSID_STR}\\InProcServer32"),
        "",
        &dll_path_str,
    );
    let _ = reg_set_string(
        root,
        &format!("Software\\Classes\\CLSID\\{PROP_CLSID_STR}\\InProcServer32"),
        "ThreadingModel",
        "Apartment",
    );

    // 3. Регистрируем пункт контекстного меню
    // Очищаем устаревшие статические ключи от прошлых версий, чтобы не было дубликатов и битых путей
    cleanup_legacy_shell_verbs(root);
    cleanup_legacy_shell_verbs(windows::Win32::System::Registry::HKEY_LOCAL_MACHINE);

    let _ = reg_set_string(
        root,
        "Software\\Classes\\Directory\\shell\\ExplorerTags",
        "ExplorerCommandHandler",
        MENU_CLSID_STR,
    );
    let _ = reg_set_string(
        root,
        "Software\\Classes\\*\\shell\\ExplorerTags",
        "ExplorerCommandHandler",
        MENU_CLSID_STR,
    );

    let icon_val = crate::menu_command::find_menu_icon_spec();
    let _ = reg_set_string(
        root,
        "Software\\Classes\\Directory\\shell\\ExplorerTags",
        "Icon",
        &icon_val,
    );
    let _ = reg_set_string(
        root,
        "Software\\Classes\\*\\shell\\ExplorerTags",
        "Icon",
        &icon_val,
    );

    // 4. Регистрируем Property Handler для каталогов
    let _ = reg_set_string(
        root,
        "Software\\Classes\\Directory\\PropertyHandler",
        "",
        PROP_CLSID_STR,
    );
    let _ = reg_set_string(
        root,
        "Software\\Classes\\Folder\\PropertyHandler",
        "",
        PROP_CLSID_STR,
    );

    // 5. Подключаем свойство ExplorerTags.ProjectTag к панели подробностей папок и файлов
    let full_details = "prop:System.ItemNameDisplay;ExplorerTags.ProjectTag;System.ItemDateModified;System.ItemType;System.Size";
    let _ = reg_set_string(root, "Software\\Classes\\Directory", "FullDetails", full_details);
    let _ = reg_set_string(root, "Software\\Classes\\Directory", "PreviewDetails", full_details);
    let _ = reg_set_string(root, "Software\\Classes\\Folder", "FullDetails", full_details);

    let _ = reg_set_string(root, "Software\\Classes\\*", "PreviewDetails", FILE_PREVIEW_DETAILS);
    let _ = reg_set_string(root, "Software\\Classes\\*", "FullDetails", FILE_FULL_DETAILS);
    let _ = reg_set_string(root, "Software\\Classes\\*", "InfoTip", FILE_INFO_TIP);

    // 6. Включаем колонку "Теги" (System.Keywords) по умолчанию в шаблонах папок Проводника
    enable_tags_column_in_folder_types();

    S_OK
}

pub fn unregister_server(hmodule: HMODULE) -> HRESULT {
    let dll_path = get_module_path(hmodule);

    // 1. Снимаем регистрацию схемы свойств
    if let Some(dll_p) = &dll_path {
        if let Some(schema_path) = find_schema_path(dll_p) {
            let schema_wide: Vec<u16> = schema_path
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                PSUnregisterPropertySchema(PCWSTR(schema_wide.as_ptr())).ok();
            }
        }
    }

    // 2. Удаляем ключи из HKCU
    let root = HKEY_CURRENT_USER;
    let _ = reg_delete_tree(root, &format!("Software\\Classes\\CLSID\\{MENU_CLSID_STR}"));
    let _ = reg_delete_tree(root, &format!("Software\\Classes\\CLSID\\{PROP_CLSID_STR}"));
    let _ = reg_delete_tree(root, "Software\\Classes\\Directory\\shell\\ExplorerTags");
    let _ = reg_delete_tree(root, "Software\\Classes\\*\\shell\\ExplorerTags");
    cleanup_legacy_shell_verbs(root);
    let _ = reg_delete_tree(root, "Software\\Classes\\Directory\\PropertyHandler");
    let _ = reg_delete_tree(root, "Software\\Classes\\Folder\\PropertyHandler");
    let _ = reg_delete_value(root, "Software\\Classes\\*", "PreviewDetails");
    let _ = reg_delete_value(root, "Software\\Classes\\*", "FullDetails");
    let _ = reg_delete_value(root, "Software\\Classes\\*", "InfoTip");

    for guid in FOLDER_TYPE_GUIDS {
        let _ = reg_delete_tree(
            root,
            &format!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FolderTypes\\{guid}"),
        );
    }

    S_OK
}

fn get_module_path(hmodule: HMODULE) -> Option<PathBuf> {
    unsafe {
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(hmodule, &mut buf);
        if len > 0 {
            Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
        } else {
            None
        }
    }
}

fn find_schema_path(dll_path: &std::path::Path) -> Option<PathBuf> {
    let mut current = dll_path.parent();
    while let Some(dir) = current {
        let candidate1 = dir.join("PropertySchema.propdesc");
        if candidate1.is_file() {
            return Some(candidate1);
        }
        let candidate2 = dir.join("res").join("PropertySchema.propdesc");
        if candidate2.is_file() {
            return Some(candidate2);
        }
        current = dir.parent();
    }
    None
}

fn reg_set_string(root: HKEY, subkey: &str, value_name: &str, data: &str) -> Result<()> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_name_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    let data_w: Vec<u16> = data.encode_utf16().chain(std::iter::once(0)).collect();

    let mut hkey = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_ALL_ACCESS,
            None,
            &mut hkey,
            None,
        ).ok()?;

        let bytes = std::slice::from_raw_parts(
            data_w.as_ptr() as *const u8,
            data_w.len() * std::mem::size_of::<u16>(),
        );

        RegSetValueExW(
            hkey,
            if value_name.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(val_name_w.as_ptr())
            },
            0,
            REG_SZ,
            Some(bytes),
        ).ok()?;

        let _ = RegCloseKey(hkey);
    }

    Ok(())
}

fn reg_delete_tree(root: HKEY, subkey: &str) -> Result<()> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = RegDeleteTreeW(root, PCWSTR(subkey_w.as_ptr()));
    }
    Ok(())
}

fn is_keywords_column_token(token: &str) -> bool {
    let trimmed = token.trim();
    if trimmed.eq_ignore_ascii_case("System.Keywords") {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix('0').or_else(|| trimmed.strip_prefix('1')) {
        if rest.eq_ignore_ascii_case("System.Keywords") {
            return true;
        }
        if rest.starts_with('(') {
            if let Some(after_paren) = rest.split_once(')').map(|(_, tail)| tail) {
                return after_paren.eq_ignore_ascii_case("System.Keywords");
            }
        }
    }
    false
}

pub(crate) fn enable_keywords_column_in_list(col_list: &str) -> String {
    let Some(body) = col_list.strip_prefix("prop:") else {
        return col_list.to_string();
    };

    let mut items: Vec<&str> = body
        .split(';')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !is_keywords_column_token(s))
        .collect();

    let insert_idx = items
        .iter()
        .rposition(|s| s.starts_with('0'))
        .map(|pos| pos + 1)
        .unwrap_or(0);

    items.insert(insert_idx, "0System.Keywords");
    format!("prop:{}", items.join(";"))
}

unsafe fn copy_reg_tree_read_only(src: HKEY, dst: HKEY) {
    let mut val_idx = 0u32;
    loop {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;
        let mut val_type = 0u32;
        let mut data_len = 0u32;

        let probe = RegEnumValueW(
            src,
            val_idx,
            windows::core::PWSTR(name_buf.as_mut_ptr()),
            &mut name_len,
            None,
            Some(&mut val_type),
            None,
            Some(&mut data_len),
        );
        if probe.0 == ERROR_NO_MORE_ITEMS.0 {
            break;
        }
        if probe.is_ok() {
            let mut data = vec![0u8; data_len as usize];
            name_len = name_buf.len() as u32;
            let read_res = RegEnumValueW(
                src,
                val_idx,
                windows::core::PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                Some(&mut val_type),
                if data_len > 0 { Some(data.as_mut_ptr()) } else { None },
                Some(&mut data_len),
            );
            if read_res.is_ok() {
                let val_name = if name_len == 0 {
                    PCWSTR::null()
                } else {
                    PCWSTR(name_buf.as_ptr())
                };
                let _ = RegSetValueExW(
                    dst,
                    val_name,
                    0,
                    REG_VALUE_TYPE(val_type),
                    if data_len > 0 {
                        Some(&data[..data_len as usize])
                    } else {
                        None
                    },
                );
            }
        }
        val_idx += 1;
    }

    let mut key_idx = 0u32;
    loop {
        let mut sub_buf = [0u16; 256];
        let mut sub_len = sub_buf.len() as u32;
        let res = RegEnumKeyExW(
            src,
            key_idx,
            windows::core::PWSTR(sub_buf.as_mut_ptr()),
            &mut sub_len,
            None,
            windows::core::PWSTR::null(),
            None,
            None,
        );
        if res.0 == ERROR_NO_MORE_ITEMS.0 || res.is_err() {
            break;
        }
        let mut sub_src = HKEY::default();
        if RegOpenKeyExW(src, PCWSTR(sub_buf.as_ptr()), 0, KEY_READ, &mut sub_src).is_ok() {
            let mut sub_dst = HKEY::default();
            if RegCreateKeyExW(
                dst,
                PCWSTR(sub_buf.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                None,
                &mut sub_dst,
                None,
            )
            .is_ok()
            {
                copy_reg_tree_read_only(sub_src, sub_dst);
                let _ = RegCloseKey(sub_dst);
            }
            let _ = RegCloseKey(sub_src);
        }
        key_idx += 1;
    }
}

fn enable_tags_column_in_folder_types() {
    for guid in FOLDER_TYPE_GUIDS {
        let ft_subkey = format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FolderTypes\\{guid}"
        );
        let ft_w: Vec<u16> = ft_subkey.encode_utf16().chain(std::iter::once(0)).collect();

        unsafe {
            let mut hklm_key = HKEY::default();
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(ft_w.as_ptr()), 0, KEY_READ, &mut hklm_key)
                .is_err()
            {
                continue;
            }

            let mut hkcu_key = HKEY::default();
            let created = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(ft_w.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                None,
                &mut hkcu_key,
                None,
            );

            if created.is_ok() {
                copy_reg_tree_read_only(hklm_key, hkcu_key);
                let _ = RegCloseKey(hkcu_key);
                let _ = RegCloseKey(hklm_key);
            } else {
                let _ = RegCloseKey(hklm_key);
                continue;
            }

            let tv_subkey = format!("{ft_subkey}\\TopViews");
            let tv_w: Vec<u16> = tv_subkey.encode_utf16().chain(std::iter::once(0)).collect();
            let mut tv_key = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(tv_w.as_ptr()),
                0,
                KEY_READ,
                &mut tv_key,
            )
            .is_err()
            {
                continue;
            }

            let mut subkeys = Vec::new();
            let mut idx = 0u32;
            loop {
                let mut name_buf = [0u16; 256];
                let mut name_len = name_buf.len() as u32;
                let res = RegEnumKeyExW(
                    tv_key,
                    idx,
                    windows::core::PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    windows::core::PWSTR::null(),
                    None,
                    None,
                );
                if res.0 == ERROR_NO_MORE_ITEMS.0 || res.is_err() {
                    break;
                }
                subkeys.push(String::from_utf16_lossy(&name_buf[..name_len as usize]));
                idx += 1;
            }
            let _ = RegCloseKey(tv_key);

            for tv_name in subkeys {
                let leaf_subkey = format!("{tv_subkey}\\{tv_name}");
                if let Some(col_list) = reg_get_string(HKEY_CURRENT_USER, &leaf_subkey, "ColumnList")
                {
                    let updated = enable_keywords_column_in_list(&col_list);
                    if updated != col_list {
                        let _ = reg_set_string(
                            HKEY_CURRENT_USER,
                            &leaf_subkey,
                            "ColumnList",
                            &updated,
                        );
                    }
                }
            }
        }
    }
}

fn reg_get_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(subkey_w.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut val_type = REG_VALUE_TYPE::default();
        let mut byte_len = 0u32;
        if RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut val_type),
            None,
            Some(&mut byte_len),
        )
        .is_err()
            || byte_len == 0
            || val_type != REG_SZ
        {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut byte_len),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok {
            return None;
        }
        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..nul]))
    }
}

fn reg_delete_value(root: HKEY, subkey: &str, value_name: &str) -> Result<()> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(subkey_w.as_ptr()), 0, KEY_SET_VALUE, &mut hkey).is_ok() {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_registry_helpers() {
        let test_key = "Software\\Classes\\ExplorerTagsTestKey";
        let res = reg_set_string(HKEY_CURRENT_USER, test_key, "TestVal", "Hello");
        assert!(res.is_ok());
        let del = reg_delete_tree(HKEY_CURRENT_USER, test_key);
        assert!(del.is_ok());
    }

    #[test]
    fn test_legacy_shell_verbs_include_folder_and_static_command() {
        assert!(LEGACY_SHELL_VERB_KEYS.contains(&"Software\\Classes\\Folder\\shell\\ExplorerTags"));
        assert!(LEGACY_SHELL_VERB_KEYS.contains(&"Software\\Classes\\Folder\\shell\\ExplorerTagsMenu"));
        assert!(LEGACY_SHELL_VERB_KEYS.contains(&"Software\\Classes\\Directory\\shell\\ExplorerTags\\command"));
    }

    #[test]
    fn test_enable_keywords_column_promotes_hidden_keywords_after_visible_columns() {
        let generic = "prop:0(34)System.ItemNameDisplay;0System.DateModified;0System.ItemTypeText;0System.Size;1System.DateCreated;1System.Author;1System.Keywords;1System.Title";
        assert_eq!(
            enable_keywords_column_in_list(generic),
            "prop:0(34)System.ItemNameDisplay;0System.DateModified;0System.ItemTypeText;0System.Size;0System.Keywords;1System.DateCreated;1System.Author;1System.Title"
        );
    }

    #[test]
    fn test_enable_keywords_column_inserts_when_absent() {
        let videos = "prop:0System.ItemNameDisplay;0System.ItemDate;0System.ItemTypeText;0System.Size;0System.Media.Duration;1System.DateCreated";
        assert_eq!(
            enable_keywords_column_in_list(videos),
            "prop:0System.ItemNameDisplay;0System.ItemDate;0System.ItemTypeText;0System.Size;0System.Media.Duration;0System.Keywords;1System.DateCreated"
        );
    }

    #[test]
    fn test_enable_keywords_column_idempotent() {
        let pictures = "prop:0System.ItemNameDisplay;0System.ItemDate;0System.ItemTypeText;0System.Size;0System.Keywords;1System.DateCreated";
        assert_eq!(enable_keywords_column_in_list(pictures), pictures);
    }

    #[test]
    fn test_copy_generic_folder_type_from_hklm_populates_topviews() {
        let test_dst = "Software\\Classes\\ExplorerTagsFolderTypeTest";
        let _ = reg_delete_tree(HKEY_CURRENT_USER, test_dst);
        let src_w: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FolderTypes\\{5c4f28b5-f869-4e84-8e60-f11db97c5cc7}\0"
            .encode_utf16()
            .collect();
        let dst_w: Vec<u16> = format!("{test_dst}\0").encode_utf16().collect();
        unsafe {
            let mut h_src = HKEY::default();
            RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(src_w.as_ptr()), 0, KEY_READ, &mut h_src)
                .ok()
                .expect("open HKLM Generic FolderType");
            let mut h_dst = HKEY::default();
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(dst_w.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                None,
                &mut h_dst,
                None,
            )
            .ok()
            .expect("create test dst");
            copy_reg_tree_read_only(h_src, h_dst);
            let _ = RegCloseKey(h_dst);
            let _ = RegCloseKey(h_src);
        }
        let col = reg_get_string(
            HKEY_CURRENT_USER,
            &format!("{test_dst}\\TopViews\\{{00000000-0000-0000-0000-000000000000}}"),
            "ColumnList",
        );
        let _ = reg_delete_tree(HKEY_CURRENT_USER, test_dst);
        assert!(col.is_some(), "TopViews\\{{0000...}}\\ColumnList must be copied from HKLM");
    }
}
