use polterdesk::startup::run_command;
use std::path::Path;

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
