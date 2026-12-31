use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, ShowWindow, SW_HIDE, SW_SHOWNA};

/// Hides the desktop icon listview.
pub fn hide_icons(listview: HWND) {
    // SAFETY: listview is a valid HWND obtained from find_desktop_listview().
    // SW_HIDE makes the window invisible without changing ownership or Z-order.
    unsafe {
        let _ = ShowWindow(listview, SW_HIDE);
    }
}

/// Shows the desktop icon listview without activating it.
pub fn show_icons(listview: HWND) {
    // SAFETY: listview is a valid HWND obtained from find_desktop_listview().
    // SW_SHOWNA displays the window without activating it, preserving focus.
    unsafe {
        let _ = ShowWindow(listview, SW_SHOWNA);
    }
}

/// Returns true if the desktop icon listview is currently visible.
pub fn is_visible(listview: HWND) -> bool {
    // SAFETY: listview is a valid HWND. IsWindowVisible is a read-only query.
    unsafe { IsWindowVisible(listview).as_bool() }
}

/// Returns true if "Show desktop icons" is turned off in Windows itself. Explorer keeps that
/// setting in the registry, and hiding the listview does not change it.
pub fn hidden_in_windows() -> bool {
    let mut value = 0u32;
    let mut size = std::mem::size_of_val(&value) as u32;
    // SAFETY: Read-only query. The value and its size in bytes are valid for the whole call.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"),
            w!("HideIcons"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    // The value does not exist until the setting is first changed; icons are shown by default.
    result.is_ok() && value != 0
}
