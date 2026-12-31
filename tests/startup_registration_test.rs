use polterdesk::startup::{delete_user_value, run_command, write_user_value};
use std::path::Path;
use windows::core::{w, HSTRING};
use windows::Win32::System::Registry::{
    RegDeleteKeyW, RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ,
};

// Debug builds of GPUI compile shaders at launch from the Cargo registry sources,
// which Cargo's automatic cleanup deletes. A debug exe in the Run key therefore
// stops launching at logon weeks later, so it must never be registered.

#[test]
fn debug_builds_are_not_registered() {
    let exe = Path::new(r"E:\polterdesk\target\debug\polterdesk.exe");
    assert_eq!(run_command(exe, true), None);
}

#[test]
fn release_builds_are_registered_with_a_quoted_path() {
    let exe = Path::new(r"C:\Program Files\Polterdesk\polterdesk (1).exe");
    assert_eq!(
        run_command(exe, false).as_deref(),
        Some(r#""C:\Program Files\Polterdesk\polterdesk (1).exe""#)
    );
}

#[test]
fn user_values_are_written_replaced_and_deleted() {
    // A key of its own, never the real Run key.
    let key = format!(r"Software\PolterdeskTest-{}", std::process::id());
    let read = || {
        let mut buffer = [0u16; 64];
        let mut size = std::mem::size_of_val(&buffer) as u32;
        // SAFETY: The buffer and its size in bytes are valid for the duration of the call.
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key.as_str()),
                w!("Value"),
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        result
            .is_ok()
            .then(|| String::from_utf16_lossy(&buffer[..size as usize / 2 - 1]))
    };

    let results = (
        write_user_value(&key, "Value", "\"C:\\old.exe\""),
        write_user_value(&key, "Value", "\"C:\\new é.exe\""),
        read(),
        delete_user_value(&key, "Value"),
        read(),
        delete_user_value(&key, "Value"),
    );
    // SAFETY: Deletes only the key created above.
    let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, &HSTRING::from(key.as_str())) };

    let (first, second, written, deleted, after, deleted_again) = results;
    assert!(first.is_ok() && second.is_ok());
    assert_eq!(written.as_deref(), Some("\"C:\\new é.exe\""));
    assert!(deleted.is_ok());
    assert_eq!(after, None);
    assert!(deleted_again.is_ok(), "a missing value is not an error");
}
