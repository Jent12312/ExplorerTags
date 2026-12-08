use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_BINARY, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE,
};

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const STARTUP_APPROVED_RUN_SUBKEY: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
const VALUE_NAME: &str = "ExplorerTagsTray";
const STARTUP_APPROVED_ENABLED_BYTES: [u8; 12] = [0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

fn is_startup_approved_bytes(bytes: &[u8]) -> bool {
    bytes.first().map(|b| (b & 0x01) == 0).unwrap_or(true)
}

fn is_startup_approved() -> bool {
    let subkey_w: Vec<u16> = STARTUP_APPROVED_RUN_SUBKEY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let val_name_w: Vec<u16> = VALUE_NAME.encode_utf16().chain(std::iter::once(0)).collect();

    let mut hkey = windows::Win32::System::Registry::HKEY::default();
    let open_res = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
    };

    if open_res.is_err() {
        return true;
    }

    let mut buffer = [0u8; 64];
    let mut size = buffer.len() as u32;
    let mut val_type = REG_VALUE_TYPE::default();
    let query_res = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_name_w.as_ptr()),
            None,
            Some(&mut val_type),
            Some(buffer.as_mut_ptr()),
            Some(&mut size),
        )
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if query_res.is_err() {
        return true;
    }

    if val_type == REG_BINARY {
        let len = (size as usize).min(buffer.len());
        is_startup_approved_bytes(&buffer[..len])
    } else {
        true
    }
}

pub fn is_autostart_enabled() -> bool {
    let subkey_w: Vec<u16> = RUN_SUBKEY.encode_utf16().chain(std::iter::once(0)).collect();
    let val_name_w: Vec<u16> = VALUE_NAME.encode_utf16().chain(std::iter::once(0)).collect();

    let mut hkey = windows::Win32::System::Registry::HKEY::default();
    let open_res = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
    };

    if open_res.is_err() {
        return false;
    }

    let mut buffer = [0u16; 512];
    let mut size = (buffer.len() * 2) as u32;
    let query_res = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_name_w.as_ptr()),
            None,
            None,
            Some(buffer.as_mut_ptr() as _),
            Some(&mut size),
        )
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }

    query_res.is_ok() && is_startup_approved()
}

pub fn set_autostart_enabled(enable: bool) -> Result<(), String> {
    let subkey_w: Vec<u16> = RUN_SUBKEY.encode_utf16().chain(std::iter::once(0)).collect();
    let approved_subkey_w: Vec<u16> = STARTUP_APPROVED_RUN_SUBKEY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let val_name_w: Vec<u16> = VALUE_NAME.encode_utf16().chain(std::iter::once(0)).collect();

    let mut hkey = windows::Win32::System::Registry::HKEY::default();

    if enable {
        let exe_path = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe_str = format!("\"{}\"", exe_path.to_string_lossy());
        let exe_w: Vec<u16> = exe_str.encode_utf16().chain(std::iter::once(0)).collect();

        unsafe {
            let res = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            );
            if res.is_err() {
                return Err(format!("RegCreateKeyExW failed: {:?}", res));
            }

            let set_res = RegSetValueExW(
                hkey,
                PCWSTR(val_name_w.as_ptr()),
                0,
                REG_SZ,
                Some(std::slice::from_raw_parts(
                    exe_w.as_ptr() as *const u8,
                    exe_w.len() * 2,
                )),
            );
            let _ = RegCloseKey(hkey);

            if set_res.is_err() {
                return Err(format!("RegSetValueExW failed: {:?}", set_res));
            }

            let mut approved_hkey = windows::Win32::System::Registry::HKEY::default();
            let approved_res = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(approved_subkey_w.as_ptr()),
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut approved_hkey,
                None,
            );
            if approved_res.is_err() {
                return Err(format!(
                    "RegCreateKeyExW (StartupApproved) failed: {:?}",
                    approved_res
                ));
            }

            let set_approved_res = RegSetValueExW(
                approved_hkey,
                PCWSTR(val_name_w.as_ptr()),
                0,
                REG_BINARY,
                Some(&STARTUP_APPROVED_ENABLED_BYTES),
            );
            let _ = RegCloseKey(approved_hkey);

            if set_approved_res.is_err() {
                return Err(format!(
                    "RegSetValueExW (StartupApproved) failed: {:?}",
                    set_approved_res
                ));
            }
        }
    } else {
        unsafe {
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                KEY_WRITE,
                &mut hkey,
            )
            .is_ok()
            {
                let _ = RegDeleteValueW(hkey, PCWSTR(val_name_w.as_ptr()));
                let _ = RegCloseKey(hkey);
            }

            let mut approved_hkey = windows::Win32::System::Registry::HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(approved_subkey_w.as_ptr()),
                0,
                KEY_WRITE,
                &mut approved_hkey,
            )
            .is_ok()
            {
                let _ = RegDeleteValueW(approved_hkey, PCWSTR(val_name_w.as_ptr()));
                let _ = RegCloseKey(approved_hkey);
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_startup_approved_bytes;

    #[test]
    fn startup_approved_bytes_parsing() {
        assert!(is_startup_approved_bytes(&[]));
        assert!(is_startup_approved_bytes(&[
            0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(is_startup_approved_bytes(&[
            0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(!is_startup_approved_bytes(&[
            0x03, 0, 0, 0, 0xA0, 0xFA, 0xEC, 0x04, 0xA6, 0x84, 0xDD, 0x01
        ]));
        assert!(!is_startup_approved_bytes(&[
            0x07, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(!is_startup_approved_bytes(&[0x01]));
    }
}
