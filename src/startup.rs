use std::path::Path;
use windows::Win32::System::Registry::{
    RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "Polterdesk";

/// Returns the Run-key command that launches `exe` at logon, or None for debug builds.
///
/// Debug builds of GPUI compile their shaders at launch from the Cargo registry
/// sources. Cargo's automatic cleanup deletes those, after which the exe fails at logon
/// with "Error creating DirectWriteTextSystem".
///
/// The path is quoted so Explorer launches it correctly even when it contains
/// spaces (e.g. "...\app (1).exe"). An unquoted REG_SZ makes CreateProcess
/// token-search on spaces, which can launch the wrong exe or fail to start.
pub fn run_command(exe: &Path, debug_build: bool) -> Option<String> {
    if debug_build {
        return None;
    }
    Some(format!("\"{}\"", exe.display()))
}

/// Sets or removes the application from Windows startup (HKCU\...\Run).
///
/// Enabling is a no-op in debug builds, leaving any existing entry as it is.
pub fn set_startup(enabled: bool) {
    unsafe {
        let subkey = windows::core::HSTRING::from(RUN_KEY);
        let mut hkey = windows::Win32::System::Registry::HKEY::default();

        // SAFETY: Opening a well-known registry key path with write access.
        let result = RegOpenKeyExW(HKEY_CURRENT_USER, &subkey, None, KEY_SET_VALUE, &mut hkey);
        if result.is_err() {
            eprintln!("Failed to open registry key: {:?}", result);
            return;
        }

        let value_name = windows::core::HSTRING::from(VALUE_NAME);

        if enabled {
            let exe_path = match std::env::current_exe() {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("Failed to get exe path: {e}");
                    let _ = windows::Win32::Foundation::CloseHandle(
                        windows::Win32::Foundation::HANDLE(hkey.0),
                    );
                    return;
                }
            };

            let Some(command) = run_command(&exe_path, cfg!(debug_assertions)) else {
                eprintln!("Debug build: not registering for Windows startup");
                let _ = windows::Win32::Foundation::CloseHandle(
                    windows::Win32::Foundation::HANDLE(hkey.0),
                );
                return;
            };
            let wide: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
            let data = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);

            // SAFETY: Writing a REG_SZ value with valid data to an open registry key.
            let _ = RegSetValueExW(hkey, &value_name, None, REG_SZ, Some(data));
        } else {
            // SAFETY: Deleting a registry value from an open key.
            let _ = RegDeleteValueW(hkey, &value_name);
        }

        let _ = windows::Win32::Foundation::CloseHandle(windows::Win32::Foundation::HANDLE(hkey.0));
    }
}
