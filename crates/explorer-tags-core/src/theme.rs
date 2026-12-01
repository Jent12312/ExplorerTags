use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemTheme {
    pub is_dark: bool,
    pub accent_rgb: [u8; 3],
}

impl Default for SystemTheme {
    fn default() -> Self {
        Self {
            is_dark: true,
            accent_rgb: [0x00, 0x78, 0xD4],
        }
    }
}

fn read_hkcu_dword(subkey: &str, value_name: &str) -> Option<u32> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();

    let mut hkey = windows::Win32::System::Registry::HKEY::default();
    // SAFETY: `subkey_w` валидная NUL-терминированная UTF-16 строка.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_ok()
    };
    if !opened {
        return None;
    }

    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let mut reg_type = REG_DWORD;
    // SAFETY: `hkey` открыт, `data` имеет размер 4 байта.
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut reg_type),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut size),
        )
        .is_ok()
    };
    // SAFETY: Закрываем открытый дескриптор реестра.
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if ok && reg_type == REG_DWORD && size == 4 {
        Some(data)
    } else {
        None
    }
}

/// Читает тему приложений Windows (`AppsUseLightTheme`) и акцентный цвет DWM.
pub fn detect_system_theme(override_mode: &str) -> SystemTheme {
    let is_dark = match override_mode {
        "dark" => true,
        "light" => false,
        _ => read_hkcu_dword(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
            "AppsUseLightTheme",
        )
        .map(|v| v == 0)
        .unwrap_or(true),
    };

    let accent_rgb = read_hkcu_dword("Software\\Microsoft\\Windows\\DWM", "AccentColor")
        .map(|abgr| [
            (abgr & 0xFF) as u8,
            ((abgr >> 8) & 0xFF) as u8,
            ((abgr >> 16) & 0xFF) as u8,
        ])
        .unwrap_or([0x00, 0x78, 0xD4]);

    SystemTheme {
        is_dark,
        accent_rgb,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_theme_override_modes() {
        assert!(detect_system_theme("dark").is_dark);
        assert!(!detect_system_theme("light").is_dark);
    }
}
