//! "Start with Windows" via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//! Per-user key, so no administrator rights are needed.

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::core::w;

const RUN_KEY: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE_NAME: windows::core::PCWSTR = w!("NoTab");

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn open(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Result<Key, String> {
    let mut hkey = HKEY::default();
    let err = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, access, &mut hkey) };
    if err != ERROR_SUCCESS {
        return Err(format!("open Run key: {err:?}"));
    }
    Ok(Key(hkey))
}

pub fn is_enabled() -> bool {
    let Ok(key) = open(KEY_QUERY_VALUE) else { return false };
    unsafe { RegQueryValueExW(key.0, VALUE_NAME, None, None, None, None) == ERROR_SUCCESS }
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let key = open(KEY_SET_VALUE)?;
    let err = if enabled {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let value = format!("\"{}\"", exe.display());
        let bytes: Vec<u8> = value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        unsafe { RegSetValueExW(key.0, VALUE_NAME, None, REG_SZ, Some(&bytes)) }
    } else {
        if !is_enabled() {
            return Ok(());
        }
        unsafe { RegDeleteValueW(key.0, VALUE_NAME) }
    };
    if err != ERROR_SUCCESS {
        return Err(format!("update Run key: {err:?}"));
    }
    Ok(())
}
