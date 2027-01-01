use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, FindWindowExW, FindWindowW, GetClassNameW, GetWindowThreadProcessId, IsWindow,
};

/// Locates the SysListView32 that hosts desktop icons, without changing anything.
///
/// It sits inside a SHELLDLL_DefView, which belongs to Progman by default and on Windows 11 24H2+.
/// Older versions move it into a top-level WorkerW once something, such as Task View or an
/// animated wallpaper, asks Progman to draw behind the icons.
pub fn find_desktop_listview() -> Option<HWND> {
    // SAFETY: FindWindowW is a read-only query with constant class names.
    let progman = unsafe { FindWindowW(w!("Progman"), PCWSTR::null()) }.ok()?;
    if let Some(listview) = find_listview_under(progman) {
        return Some(listview);
    }

    let shell = window_pid(progman);
    let mut worker = None;
    loop {
        // SAFETY: Read-only query for the next top-level window of the class. It fails when there
        // is none, or when the previous one is gone.
        worker = Some(unsafe { FindWindowExW(None, worker, w!("WorkerW"), PCWSTR::null()) }.ok()?);
        let listview = worker
            .filter(|worker| window_pid(*worker) == shell)
            .and_then(find_listview_under);
        if listview.is_some() {
            return listview;
        }
    }
}

/// Finds a SysListView32 at any depth inside `host`.
fn find_listview_under(host: HWND) -> Option<HWND> {
    let mut result: Option<HWND> = None;
    // SAFETY: The callback runs synchronously and only writes to `result` through the pointer.
    let _ = unsafe {
        EnumChildWindows(
            Some(host),
            Some(enum_child_proc),
            LPARAM(&mut result as *mut Option<HWND> as isize),
        )
    };
    result
}

/// Returns the id of the process that created `hwnd`; 0 on failure.
pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: pid is a valid out-pointer for the duration of the call.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Whether the window still exists.
pub fn is_window(hwnd: HWND) -> bool {
    // SAFETY: IsWindow is a read-only query on a window handle.
    unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

/// Callback for EnumChildWindows that looks for SysListView32.
unsafe extern "system" fn enum_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let mut class_name = [0u16; 256];
    // SAFETY: hwnd is a valid window handle provided by the system enumeration.
    let len = unsafe { GetClassNameW(hwnd, &mut class_name) } as usize;
    if String::from_utf16_lossy(&class_name[..len]) == "SysListView32" {
        // SAFETY: lparam contains a pointer to Option<HWND> that we control.
        unsafe { *(lparam.0 as *mut Option<HWND>) = Some(hwnd) };
        return BOOL(0); // Stop enumeration
    }
    BOOL(1) // Continue enumeration
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW,
        WS_CHILD, WS_OVERLAPPEDWINDOW,
    };

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: Default handling for test windows.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// Creates a hidden window owned by this process.
    fn create_window(class: PCWSTR, parent: Option<HWND>) -> HWND {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            lpszClassName: class,
            ..Default::default()
        };
        let style = if parent.is_some() {
            WS_CHILD
        } else {
            WS_OVERLAPPEDWINDOW
        };
        // SAFETY: Valid class struct; registration fails harmlessly if the class already exists.
        unsafe {
            RegisterClassW(&wc);
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                PCWSTR::null(),
                style,
                0,
                0,
                100,
                100,
                parent,
                None,
                None,
                None,
            )
            .expect("create test window")
        }
    }

    #[test]
    fn listview_is_found_inside_the_view_that_hosts_it() {
        // The layout of Windows 10 after the icons have moved out of Progman.
        let worker = create_window(w!("WorkerW"), None);
        let view = create_window(w!("SHELLDLL_DefView"), Some(worker));
        let before = find_listview_under(worker);
        let listview = create_window(w!("SysListView32"), Some(view));
        let after = find_listview_under(worker);
        let desktop = find_desktop_listview();

        // SAFETY: Destroying a window created above on this thread; children go with it.
        let _ = unsafe { DestroyWindow(worker) };
        assert_eq!(before, None);
        assert_eq!(after, Some(listview));
        assert_ne!(desktop, Some(listview), "it does not belong to the shell");
    }
}
