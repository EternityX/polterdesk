use crate::app_state::SharedState;
use crate::desktop::finder::window_pid;
use std::cell::UnsafeCell;
use std::sync::{mpsc, OnceLock};
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetAncestor, GetClassNameW, GetMessageW, GetShellWindow, GetSystemMetrics,
    PeekMessageW, PostMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
    WindowFromPoint, GA_ROOT, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, SM_CXDOUBLECLK, SM_CYDOUBLECLK,
    WH_MOUSE_LL, WM_LBUTTONDOWN, WM_QUIT,
};

struct HookContext {
    state: SharedState,
    /// The notification window, which performs the toggle on its own thread.
    target: isize,
}

static HOOK_CONTEXT: OnceLock<HookContext> = OnceLock::new();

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

/// The low-level mouse hook on a thread of its own.
///
/// Every mouse event in the system waits for this thread, and Windows silently removes the hook if
/// it is too slow. Nothing else may run here, least of all calls that wait for Explorer.
pub struct MouseHook {
    thread_id: u32,
    join: JoinHandle<()>,
}

impl MouseHook {
    /// Installs the hook. Double-clicks on the desktop post `WM_TOGGLE_DESKTOP` to `target`.
    pub fn install(state: SharedState, target: HWND) -> Option<Self> {
        let _ = HOOK_CONTEXT.set(HookContext {
            state,
            target: target.0 as isize,
        });
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let join = thread::Builder::new()
            .name("mouse-hook".into())
            .spawn(move || run(ready_tx))
            .ok()?;
        match ready_rx.recv() {
            Ok(thread_id) => Some(Self { thread_id, join }),
            Err(_) => {
                let _ = join.join();
                None
            }
        }
    }

    pub fn uninstall(self) {
        // SAFETY: The thread reported readiness only after creating its message queue.
        let posted = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if posted.is_ok() || self.join.is_finished() {
            let _ = self.join.join();
        }
    }
}

/// Runs the hook until `WM_QUIT`. Sends the thread id once ready, or drops the sender on failure.
fn run(ready: mpsc::SyncSender<u32>) {
    let mut msg = MSG::default();
    // SAFETY: PeekMessageW creates this thread's message queue. The hook callback runs on this
    // thread while GetMessageW waits. hmod=None and thread_id=0 makes the hook global.
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let hook = match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), None, 0) {
            Ok(hook) => hook,
            Err(error) => {
                eprintln!("Failed to install mouse hook: {error}");
                return;
            }
        };
        let _ = ready.send(GetCurrentThreadId());
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
        let _ = UnhookWindowsHookEx(hook);
    }
}

/// Whether the double-click is ours: on empty desktop space, or anywhere on it while the icons are
/// hidden. On an icon the system has to handle it, for example to open the program.
fn toggles_desktop(state: &SharedState, pt: POINT) -> bool {
    // The state is locked for as long as a toggle takes, and this must not wait for Explorer.
    let Ok(guard) = state.try_lock() else {
        return false;
    };
    let listview = match guard.toggle_state {
        crate::app_state::ToggleState::Visible => guard.listview_hwnd,
        crate::app_state::ToggleState::Hidden => None,
    };
    drop(guard);
    !listview.is_some_and(|raw| {
        crate::desktop::positions::hit_test_icon(HWND(raw as *mut _), (pt.x, pt.y))
    })
}

/// Low-level mouse hook callback.
unsafe extern "system" fn mouse_hook_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode < 0 {
        // SAFETY: Negative ncode means we must pass to next hook.
        return unsafe { CallNextHookEx(None, ncode, wparam, lparam) };
    }

    let Some(context) = HOOK_CONTEXT.get() else {
        return unsafe { CallNextHookEx(None, ncode, wparam, lparam) };
    };

    // SAFETY: lparam points to a valid MSLLHOOKSTRUCT provided by the system.
    let mouse_info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
    let pt = mouse_info.pt;
    let msg = wparam.0 as u32;

    // Only handle left button down on the desktop
    if msg == WM_LBUTTONDOWN
        && is_click_on_desktop(pt)
        && is_double_click(pt)
        && toggles_desktop(&context.state, pt)
    {
        // SAFETY: Posting a payload-free message; it fails harmlessly if the window is gone.
        let posted = unsafe {
            PostMessageW(
                Some(HWND(context.target as *mut _)),
                super::WM_TOGGLE_DESKTOP,
                WPARAM(0),
                LPARAM(0),
            )
        };
        if posted.is_ok() {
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
