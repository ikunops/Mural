//! 开机自启：HKCU\Software\Microsoft\Windows\CurrentVersion\Run

use anyhow::Result;
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE};
use winreg::RegKey;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "Mural";

/// 写入自启项（指向当前 exe 路径）
pub fn enable() -> Result<()> {
    let exe = std::env::current_exe()?;
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hk.create_subkey(RUN_KEY)?;
    key.set_value(VALUE_NAME, &format!("{}", exe.display()))?;
    Ok(())
}

/// 删除自启项
pub fn disable() -> Result<()> {
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    let key = hk.open_subkey_with_flags(RUN_KEY, KEY_READ | KEY_SET_VALUE)?;
    match key.delete_value(VALUE_NAME) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()), // 本来就没有
        Err(e) => Err(e.into()),
    }
}

/// 是否已启用（与当前 exe 路径一致才算，避免旧路径残留）
pub fn is_enabled() -> bool {
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(key) = hk.open_subkey(RUN_KEY) {
        if let Ok(v) = key.get_value::<String, _>(VALUE_NAME) {
            if let Ok(exe) = std::env::current_exe() {
                return v == exe.display().to_string();
            }
        }
    }
    false
}
