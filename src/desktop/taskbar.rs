use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::Shell::{SHAppBarMessage, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;

const ABM_GETSTATE: u32 = 4;
const ABM_SETSTATE: u32 = 10;
pub const ABS_AUTOHIDE: u32 = 0x01;
pub const ABS_ALWAYSONTOP: u32 = 0x02;

/// Returns the current taskbar auto-hide bitmask via ABM_GETSTATE.
pub fn get_taskbar_state() -> u32 {
    let mut abd = make_appbardata();
    // SAFETY: SHAppBarMessage with ABM_GETSTATE is a read-only query on the taskbar state.
    // The APPBARDATA struct is fully initialized with cbSize and a valid taskbar hWnd.
    let result = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd) };
    result as u32
}

/// Whether there is a taskbar at all. While Explorer restarts there is not, and its state then
/// reads as if auto-hide had been turned off.
pub fn exists() -> bool {
    // SAFETY: FindWindowW is a read-only query with a constant class name.
    unsafe { FindWindowW(windows::core::w!("Shell_TrayWnd"), None) }.is_ok()
}

/// Returns true if the taskbar is currently in auto-hide mode (ABS_AUTOHIDE set).
/// This is an authoritative read of the live OS state, but note it cannot tell you
/// *who* enabled auto-hide (us vs. the user's own preference).
pub fn is_autohide_active() -> bool {
    (get_taskbar_state() & ABS_AUTOHIDE) != 0
}

/// Access to the system-wide taskbar state, replaceable in tests.
pub trait Taskbar {
    /// The current `ABS_*` flags.
    fn state(&mut self) -> u32;
    fn set_state(&mut self, flags: u32);
}

/// The real Windows taskbar.
pub struct WindowsTaskbar;

impl Taskbar for WindowsTaskbar {
    fn state(&mut self) -> u32 {
        get_taskbar_state()
    }

    fn set_state(&mut self, flags: u32) {
        let mut abd = make_appbardata();
        abd.lParam = LPARAM(flags as isize);
        // SAFETY: ABM_SETSTATE modifies the taskbar auto-hide setting system-wide.
        // The APPBARDATA struct has a valid taskbar hWnd and lParam set to the desired flags.
        unsafe { SHAppBarMessage(ABM_SETSTATE, &mut abd) };
    }
}

/// Constructs an APPBARDATA struct with the taskbar window handle.
fn make_appbardata() -> APPBARDATA {
    let class_name = windows::core::HSTRING::from("Shell_TrayWnd");
    // SAFETY: FindWindowW with "Shell_TrayWnd" locates the primary taskbar window.
    // This is a read-only operation that always succeeds on a running Windows desktop.
    let taskbar_hwnd = unsafe { FindWindowW(&class_name, None) }.unwrap_or(HWND::default());

    APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: taskbar_hwnd,
        uCallbackMessage: 0,
        uEdge: 0,
        rc: RECT::default(),
        lParam: LPARAM(0),
    }
}
