use std::path::Path;
use windows::core::HSTRING;
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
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
    let result = if enabled {
        let exe_path = match std::env::current_exe() {
            Ok(path) => path,
            Err(error) => {
                eprintln!("Failed to get exe path: {error}");
                return;
            }
        };
        let Some(command) = run_command(&exe_path, cfg!(debug_assertions)) else {
            eprintln!("Debug build: not registering for Windows startup");
            return;
        };
        write_user_value(RUN_KEY, VALUE_NAME, &command)
    } else {
        delete_user_value(RUN_KEY, VALUE_NAME)
    };
    if let Err(error) = result {
        eprintln!("Failed to change Windows startup: {error}");
    }
}

/// Writes a string value below HKEY_CURRENT_USER.
pub fn write_user_value(key: &str, name: &str, value: &str) -> windows::core::Result<()> {
    let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: The strings are null-terminated and `wide` holds exactly the given number of bytes.
    // The function opens and closes the key itself.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            REG_SZ.0,
            Some(wide.as_ptr().cast()),
            std::mem::size_of_val(wide.as_slice()) as u32,
        )
    }
    .ok()
}

/// Deletes a value below HKEY_CURRENT_USER. A value that does not exist is not an error.
pub fn delete_user_value(key: &str, name: &str) -> windows::core::Result<()> {
    // SAFETY: The strings are null-terminated. The function opens and closes the key itself.
    match unsafe {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name))
    } {
        ERROR_FILE_NOT_FOUND => Ok(()),
        result => result.ok(),
    }
}
