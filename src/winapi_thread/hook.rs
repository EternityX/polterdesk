use crate::app_state::SharedState;
use std::cell::UnsafeCell;
use std::sync::OnceLock;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetAncestor, GetClassNameW, GetShellWindow, GetSystemMetrics,
    GetWindowThreadProcessId, SetWindowsHookExW, UnhookWindowsHookEx, WindowFromPoint, GA_ROOT,
    HHOOK, MSLLHOOKSTRUCT, SM_CXDOUBLECLK, SM_CYDOUBLECLK, WH_MOUSE_LL, WM_LBUTTONDOWN,
};

static HOOK_STATE: OnceLock<SharedState> = OnceLock::new();

struct ClickTracker {
    last_point: POINT,
    last_time: std::time::Instant,
    has_previous: bool,
}

struct SyncClickTracker(UnsafeCell<ClickTracker>);

// SAFETY: CLICK_TRACKER is only accessed from the hook thread (single-threaded access
// via the WH_MOUSE_LL callback, which always runs on the thread that installed the hook).
unsafe impl Sync for SyncClickTracker {}

static CLICK_TRACKER: SyncClickTracker = SyncClickTracker(UnsafeCell::new(ClickTracker {
    last_point: POINT { x: 0, y: 0 },
    // SAFETY: Instant is repr(transparent) over a platform Duration; zero-init is safe
    // because has_previous starts false, so last_time is never read before being written.
    last_time: unsafe { std::mem::MaybeUninit::zeroed().assume_init() },
    has_previous: false,
}));

/// Returns true if the current click forms a double-click with the previous click.
fn is_double_click(pt: POINT) -> bool {
    // SAFETY: GetDoubleClickTime and GetSystemMetrics are read-only system queries.
    let dblclick_time = unsafe { GetDoubleClickTime() };
    let cx = unsafe { GetSystemMetrics(SM_CXDOUBLECLK) };
    let cy = unsafe { GetSystemMetrics(SM_CYDOUBLECLK) };

    // SAFETY: CLICK_TRACKER is only accessed from the hook thread (single-threaded access).
    let tracker = unsafe { &mut *CLICK_TRACKER.0.get() };

    if !tracker.has_previous {
        tracker.last_point = pt;
        tracker.last_time = std::time::Instant::now();
        tracker.has_previous = true;
        return false;
    }

    let elapsed = tracker.last_time.elapsed().as_millis() as u32;
    let dx = (pt.x - tracker.last_point.x).abs();
    let dy = (pt.y - tracker.last_point.y).abs();

    let is_dblclick = elapsed < dblclick_time && dx <= cx && dy <= cy;

    tracker.last_point = pt;
    tracker.last_time = std::time::Instant::now();
    tracker.has_previous = !is_dblclick; // Reset after double-click

    is_dblclick
}

/// Window classes that receive clicks on empty desktop space. SHELLDLL_DefView is the
/// parent container of SysListView32 and receives hits when the listview is hidden.
const DESKTOP_HIT_CLASSES: [&str; 4] = ["Progman", "WorkerW", "SysListView32", "SHELLDLL_DefView"];

/// Returns true if the point is over the desktop.
fn is_click_on_desktop(pt: POINT) -> bool {
    // SAFETY: WindowFromPoint is a read-only query.
    let hwnd = unsafe { WindowFromPoint(pt) };
    !hwnd.is_invalid() && is_desktop_window(hwnd)
}

/// Returns true if `hwnd` belongs to the shell's desktop.
///
/// The class name alone is not enough: other applications host the same controls
/// (e.g. Everything's result list is a SysListView32), and Explorer windows and file
/// dialogs embed SHELLDLL_DefView. The top-level ancestor must be the desktop too.
fn is_desktop_window(hwnd: HWND) -> bool {
    let mut buf = [0u16; 256];
    let name = class_name(hwnd, &mut buf);
    if !DESKTOP_HIT_CLASSES
        .iter()
        .any(|class| utf16_eq(name, class))
    {
        return false;
    }

    // SAFETY: GetAncestor and GetShellWindow are read-only queries; invalid handles
    // yield a null HWND.
    let (root, shell) = unsafe { (GetAncestor(hwnd, GA_ROOT), GetShellWindow()) };
    if root.is_invalid() || shell.is_invalid() {
        return false;
    }
    if root == shell {
        // Progman hosts the icons (default layout, and Windows 11 24H2+).
        return true;
    }
    // Windows 10 after Progman receives 0x052C: the icons move into a top-level
    // WorkerW owned by the shell process.
    let shell_pid = window_pid(shell);
    shell_pid != 0
        && utf16_eq(class_name(root, &mut buf), "WorkerW")
        && window_pid(root) == shell_pid
}

/// Writes `hwnd`'s class name into `buf` and returns it; empty on failure.
fn class_name(hwnd: HWND, buf: &mut [u16; 256]) -> &[u16] {
    // SAFETY: GetClassNameW writes at most buf.len() UTF-16 units into buf.
    let len = unsafe { GetClassNameW(hwnd, buf) } as usize;
    &buf[..len]
}

fn utf16_eq(wide: &[u16], s: &str) -> bool {
    wide.iter().copied().eq(s.encode_utf16())
}

/// Returns the id of the process that created `hwnd`; 0 on failure.
fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: pid is a valid out-pointer for the duration of the call.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Installs the WH_MOUSE_LL hook. Must be called from the thread that pumps messages.
pub fn install(state: SharedState) -> Option<HHOOK> {
    let _ = HOOK_STATE.set(state);

    // SAFETY: SetWindowsHookExW installs a low-level mouse hook. The callback
    // runs on this thread's message pump. hmod=None and thread_id=0 means global.
    let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), None, 0) };
    match hook {
        Ok(h) => Some(h),
        Err(e) => {
            eprintln!("Failed to install mouse hook: {e}");
            None
        }
    }
}

/// Uninstalls the WH_MOUSE_LL hook.
pub fn uninstall(hook: HHOOK) {
    // SAFETY: UnhookWindowsHookEx removes a previously installed hook.
    let _ = unsafe { UnhookWindowsHookEx(hook) };
}

/// Low-level mouse hook callback.
unsafe extern "system" fn mouse_hook_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode < 0 {
        // SAFETY: Negative ncode means we must pass to next hook.
        return unsafe { CallNextHookEx(None, ncode, wparam, lparam) };
    }

    let Some(state) = HOOK_STATE.get() else {
        return unsafe { CallNextHookEx(None, ncode, wparam, lparam) };
    };

    // SAFETY: lparam points to a valid MSLLHOOKSTRUCT provided by the system.
    let mouse_info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
    let pt = mouse_info.pt;
    let msg = wparam.0 as u32;

    // Only handle left button down on the desktop
    if msg == WM_LBUTTONDOWN && is_click_on_desktop(pt) && is_double_click(pt) {
        // Check if the click hit an actual icon - if so, let the system handle it
        // (e.g. open the program). Only toggle when clicking empty desktop space.
        let hit_icon = {
            let guard = state.lock().unwrap();
            if guard.toggle_state == crate::app_state::ToggleState::Visible {
                if let Some(raw_hwnd) = guard.listview_hwnd {
                    let listview = windows::Win32::Foundation::HWND(raw_hwnd as *mut _);
                    crate::desktop::positions::hit_test_icon(listview, (pt.x, pt.y))
                } else {
                    false
                }
            } else {
                false
            }
        };

        if !hit_icon {
            // perform_toggle handles taskbar too when hide_taskbar_with_icons is on
            crate::app_state::perform_toggle(state);
            // Refresh the tray tooltip so it reflects the new state. The double-click
            // path mutates state exactly like the hotkey/menu handlers (which refresh);
            // without this the tooltip goes stale, e.g. shows "Visible" after a hide.
            let tray_hwnd = state.lock().unwrap().winapi_hwnd;
            if let Some(raw) = tray_hwnd {
                super::update_tray_tooltip(windows::Win32::Foundation::HWND(raw as *mut _), state);
            }
            return LRESULT(1); // Swallow the double-click
        }
    }

    // SAFETY: Pass unhandled messages to the next hook.
    unsafe { CallNextHookEx(None, ncode, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetParent, RegisterClassW, WINDOW_EX_STYLE,
        WNDCLASSW, WS_CHILD, WS_OVERLAPPEDWINDOW,
    };

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: Default handling for test windows.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// Creates a hidden window of `class` owned by this process. Registration fails
    /// harmlessly if the class already exists (earlier test, or a loaded comctl32).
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
        // SAFETY: Valid class struct; the created window is destroyed by the caller.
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
    fn desktop_class_names_in_other_apps_are_not_desktop() {
        // Mirrors Everything (SysListView32 result list) and Explorer windows / file
        // dialogs (SHELLDLL_DefView) hosted under a non-desktop top-level window.
        let host = create_window(w!("PolterdeskTestHost"), None);
        let listview = create_window(w!("SysListView32"), Some(host));
        let defview = create_window(w!("SHELLDLL_DefView"), Some(host));
        // Top-level WorkerW that is not owned by the shell process.
        let worker = create_window(w!("WorkerW"), None);

        let results = [listview, defview, worker].map(is_desktop_window);

        // SAFETY: Destroying windows created above on this thread; children go with host.
        unsafe {
            let _ = DestroyWindow(worker);
            let _ = DestroyWindow(host);
        }
        assert_eq!(results, [false; 3]);
    }

    #[test]
    fn real_desktop_windows_are_desktop() {
        // Requires a running Explorer desktop; absent in service sessions (e.g. CI).
        let Some(listview) = crate::desktop::finder::find_desktop_listview() else {
            return;
        };
        // SAFETY: GetParent is a read-only query on a live window.
        let defview = unsafe { GetParent(listview) }.expect("listview parent");

        assert!(is_desktop_window(listview));
        assert!(is_desktop_window(defview));
    }
}
