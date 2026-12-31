pub mod hook;
pub mod hotkey;
pub mod tray;

use crate::app_state::{refresh_listview, AppEvent, SharedState, ToggleState};
use crate::desktop::toggle;
use crate::layout::service::{LayoutCommand, LayoutCommandSender};
use hotkey::{HotkeySlot, WindowHotkeys};
use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use windows::core::{w, PCWSTR};
use windows::Win32::Devices::Display::GUID_DEVINTERFACE_MONITOR;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    PostMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassW, RegisterDeviceNotificationW,
    RegisterWindowMessageW, SetTimer, SetWindowLongPtrW, TranslateMessage,
    UnregisterDeviceNotification, DEVICE_NOTIFY_WINDOW_HANDLE, DEV_BROADCAST_DEVICEINTERFACE_W,
    DEV_BROADCAST_HDR, GWLP_USERDATA, HDEVNOTIFY, HICON, MSG, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_COMMAND, WM_DEVICECHANGE, WM_HOTKEY, WM_QUIT, WM_TIMER, WNDCLASSW,
};

/// Pure policy for deciding which broadcast notifications represent monitor topology changes.
pub fn should_enqueue_topology(
    message: u32,
    device_event: u32,
    device_type: Option<u32>,
    is_monitor_interface: bool,
) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, DBT_DEVTYP_DEVICEINTERFACE, WM_DEVICECHANGE,
        WM_DISPLAYCHANGE,
    };

    message == WM_DISPLAYCHANGE
        || (message == WM_DEVICECHANGE
            && matches!(device_event, DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE)
            && device_type == Some(DBT_DEVTYP_DEVICEINTERFACE.0)
            && is_monitor_interface)
}

pub fn should_shutdown_winapi(message: u32) -> bool {
    message == WM_SHUTDOWN
}

pub fn shutdown_allows_join(
    startup_failed: bool,
    window_posted: bool,
    thread_posted: bool,
    thread_finished: bool,
) -> bool {
    startup_failed || window_posted || thread_posted || thread_finished
}

const TIMER_NATIVE_CHECK: usize = 100;
const NATIVE_CHECK_INTERVAL_MS: u32 = 250;
/// Custom message posted by the GPUI thread to trigger hotkey re-registration.
pub const WM_REREGISTER_HOTKEY: u32 = 0x0402; // WM_APP + 2
/// Custom message posted by the GPUI thread to stop the background message loop.
pub const WM_SHUTDOWN: u32 = 0x0403; // WM_APP + 3
/// Posted by the mouse hook after a double-click on empty desktop space.
pub const WM_TOGGLE_DESKTOP: u32 = 0x0404;
/// Posted to ourselves when Explorer has created a new taskbar.
const WM_RESTORE_TRAY_ICON: u32 = 0x0405;

struct WindowContext {
    state: SharedState,
    layout_tx: Option<LayoutCommandSender>,
    tray_icon: HICON,
    /// Identifier of the broadcast that Explorer sends for every new taskbar.
    taskbar_created: u32,
    hotkeys: RefCell<Hotkeys>,
}

struct Hotkeys {
    icons: HotkeySlot,
    taskbar: HotkeySlot,
}

enum WinapiReady {
    Window { hwnd: isize, thread_id: u32 },
    Failed,
}

pub struct WinapiThreadHandle {
    join: thread::JoinHandle<()>,
    ready: WinapiReady,
}

impl WinapiThreadHandle {
    pub fn shutdown_and_join(self) -> io::Result<()> {
        let (startup_failed, window_posted, thread_posted) = match self.ready {
            WinapiReady::Window { hwnd, thread_id } => {
                // SAFETY: Readiness is sent only after the owning thread creates its window and
                // message queue. The thread-message fallback cannot be lost before that point.
                let window_posted = unsafe {
                    PostMessageW(
                        Some(HWND(hwnd as *mut _)),
                        WM_SHUTDOWN,
                        WPARAM(0),
                        LPARAM(0),
                    )
                    .is_ok()
                };
                let thread_posted = !window_posted
                    && unsafe {
                        PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0)).is_ok()
                    };
                (false, window_posted, thread_posted)
            }
            WinapiReady::Failed => (true, false, false),
        };
        if !shutdown_allows_join(
            startup_failed,
            window_posted,
            thread_posted,
            self.join.is_finished(),
        ) {
            return Err(io::Error::other(
                "could not signal the WinAPI background thread",
            ));
        }
        self.join
            .join()
            .map_err(|_| io::Error::other("WinAPI background thread panicked"))
    }
}

/// Spawns the WinAPI background thread with its own message pump.
pub fn spawn(state: SharedState) -> WinapiThreadHandle {
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let join = thread::spawn(move || {
        run_message_loop(state, ready_tx);
    });
    let ready = ready_rx.recv().unwrap_or(WinapiReady::Failed);
    WinapiThreadHandle { join, ready }
}

fn run_message_loop(state: SharedState, ready_tx: SyncSender<WinapiReady>) {
    unsafe {
        let class_name = windows::core::HSTRING::from("PolterdeskMsgWnd");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        // SAFETY: Registering a window class with valid function pointer and class name.
        RegisterClassW(&wc);

        // SAFETY: A null parent and no WS_VISIBLE bit create an unshown top-level window.
        // Unlike HWND_MESSAGE, it receives broadcast display-change messages.
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            &class_name,
            PCWSTR::null(),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        );
        if hwnd.is_err() {
            let _ = ready_tx.send(WinapiReady::Failed);
            eprintln!("Failed to create WinAPI notification window");
            return;
        }
        let hwnd = hwnd.unwrap();

        // Load the application icon from the embedded resource for the tray
        let hicon = {
            use windows::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows::Win32::UI::WindowsAndMessaging::{
                LoadImageW, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED,
            };

            // SAFETY: GetModuleHandleW(None) returns the HINSTANCE of the current exe.
            let hinstance = GetModuleHandleW(None).ok();
            let icon = hinstance.and_then(|h| {
                // SAFETY: LoadImageW loads the icon embedded by winres (resource ID 1).
                // LR_SHARED avoids needing to manually destroy the icon.
                LoadImageW(
                    Some(h.into()),
                    // MAKEINTRESOURCE(1) - resource ID as a pointer
                    #[allow(clippy::manual_dangling_ptr)]
                    windows::core::PCWSTR::from_raw(1 as *const u16),
                    IMAGE_ICON,
                    0,
                    0,
                    LR_DEFAULTSIZE | LR_SHARED,
                )
                .ok()
            });
            match icon {
                Some(h) => HICON(h.0),
                None => {
                    // Fallback to system application icon
                    windows::Win32::UI::WindowsAndMessaging::LoadIconW(
                        None,
                        windows::Win32::UI::WindowsAndMessaging::IDI_APPLICATION,
                    )
                    .unwrap_or_default()
                }
            }
        };

        // Store the shared app state and a dedicated layout sender in window user data.
        // The topology-notification path uses only the sender and never locks AppState.
        let layout_tx = state.lock().unwrap().layout_tx.clone();
        let context_ptr = Box::into_raw(Box::new(WindowContext {
            state: state.clone(),
            layout_tx,
            tray_icon: hicon,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            hotkeys: RefCell::new(Hotkeys {
                icons: HotkeySlot::icons(),
                taskbar: HotkeySlot::taskbar(),
            }),
        }));
        // SAFETY: The context is freed only at the end of this function.
        let context = &*context_ptr;
        // SAFETY: Setting user data on our own valid window.
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, context_ptr as isize);

        // Store the notification window HWND so the GPUI thread can post messages.
        {
            let mut guard = state.lock().unwrap();
            guard.winapi_hwnd = Some(hwnd.0 as isize);
        }

        let monitor_notification = register_monitor_notifications(hwnd);
        let _ = ready_tx.send(WinapiReady::Window {
            hwnd: hwnd.0 as isize,
            thread_id: windows::Win32::System::Threading::GetCurrentThreadId(),
        });

        apply_hotkeys(hwnd, context);

        tray::add(hwnd, hicon);
        // Reflect the startup-detected state (icons/taskbar) in the tooltip immediately,
        // rather than leaving the default "Icons visible" until the first toggle.
        update_tray_tooltip(hwnd, &state);

        // Install the low-level mouse hook for desktop double-click detection
        let mouse_hook = hook::MouseHook::install(state.clone(), hwnd);

        // Start a 250ms timer to detect native "Show Desktop Icons" toggle
        // SAFETY: SetTimer with a message-only window; WM_TIMER fires in the message loop.
        SetTimer(
            Some(hwnd),
            TIMER_NATIVE_CHECK,
            NATIVE_CHECK_INTERVAL_MS,
            None,
        );

        let mut msg = MSG::default();
        // SAFETY: Standard Win32 message loop. GetMessageW blocks until a message arrives.
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            match msg.message {
                WM_HOTKEY => {
                    let hotkey_id = msg.wParam.0 as i32;
                    if hotkey::is_taskbar_hotkey(hotkey_id) {
                        crate::app_state::perform_taskbar_toggle(&state);
                    } else {
                        crate::app_state::perform_toggle(&state);
                    }
                    update_tray_tooltip(hwnd, &state);
                }
                WM_TIMER if msg.wParam.0 == TIMER_NATIVE_CHECK => {
                    // If a native icon toggle or external taskbar change was detected,
                    // the internal state moved — refresh the tooltip to match. Bind the
                    // result first so this side-effecting check (it can save settings to
                    // disk) is not lifted into the match guard.
                    let state_changed = check_native_toggle(&state);
                    if state_changed {
                        update_tray_tooltip(hwnd, &state);
                    }
                }
                _ => {}
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Cleanup
        if let Some(h) = mouse_hook {
            h.uninstall();
        }
        {
            let mut hotkeys = context.hotkeys.borrow_mut();
            let _ = hotkeys.icons.set(&mut WindowHotkeys(hwnd), None);
            let _ = hotkeys.taskbar.set(&mut WindowHotkeys(hwnd), None);
        }
        tray::remove(hwnd);
        if let Some(notification) = monitor_notification {
            if let Err(error) = UnregisterDeviceNotification(notification) {
                eprintln!("Failed to unregister monitor notifications: {error}");
            }
        }

        // Free the context pointer we stored in user data.
        let _ = Box::from_raw(context_ptr);
    }
}

unsafe fn register_monitor_notifications(hwnd: HWND) -> Option<HDEVNOTIFY> {
    let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
        dbcc_size: size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
        dbcc_devicetype: windows::Win32::UI::WindowsAndMessaging::DBT_DEVTYP_DEVICEINTERFACE.0,
        dbcc_classguid: GUID_DEVINTERFACE_MONITOR,
        ..Default::default()
    };
    // SAFETY: The filter has the documented device-interface layout and remains valid for the call.
    match unsafe {
        RegisterDeviceNotificationW(
            HANDLE(hwnd.0),
            (&raw const filter).cast::<c_void>(),
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
    } {
        Ok(notification) => Some(notification),
        Err(error) => {
            // Older/restricted systems may reject registration; WM_DISPLAYCHANGE remains active.
            eprintln!("Monitor device notifications are unavailable: {error}");
            None
        }
    }
}

fn device_change_metadata(lparam: LPARAM) -> (Option<u32>, bool) {
    if lparam.0 == 0 {
        return (None, false);
    }
    // SAFETY: WM_DEVICECHANGE documents lParam as a DEV_BROADCAST_HDR pointer for the
    // arrival/removal events considered by should_enqueue_topology.
    let header = unsafe { &*(lparam.0 as *const DEV_BROADCAST_HDR) };
    let device_type = header.dbch_devicetype.0;
    let is_monitor_interface = device_type
        == windows::Win32::UI::WindowsAndMessaging::DBT_DEVTYP_DEVICEINTERFACE.0
        && usize::try_from(header.dbch_size)
            .is_ok_and(|size| size >= size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>())
        && unsafe {
            (*(lparam.0 as *const DEV_BROADCAST_DEVICEINTERFACE_W)).dbcc_classguid
                == GUID_DEVINTERFACE_MONITOR
        };
    (Some(device_type), is_monitor_interface)
}

pub fn enqueue_topology_changed(sender: Option<&LayoutCommandSender>) {
    if let Some(sender) = sender {
        let _ = sender.send(LayoutCommand::TopologyChanged);
    }
}

/// Registers the hotkeys from the settings. One that is unavailable is reported, and the setting
/// goes back to the hotkey that still works, if there is one.
fn apply_hotkeys(hwnd: HWND, context: &WindowContext) {
    let (icons, taskbar) = {
        let guard = context.state.lock().unwrap();
        let settings = &guard.settings;
        // The taskbar has its own hotkey only when it is not toggled along with the icons.
        let taskbar = settings
            .taskbar_hotkey
            .clone()
            .filter(|_| !settings.hide_taskbar_with_icons);
        (settings.hotkey.clone(), taskbar)
    };
    let mut registry = WindowHotkeys(hwnd);
    let mut hotkeys = context.hotkeys.borrow_mut();

    if taskbar.is_none() {
        let _ = hotkeys.taskbar.set(&mut registry, None);
    }
    if let Err(error) = hotkeys.icons.set(&mut registry, icons.as_ref()) {
        eprintln!("Failed to register hotkey: {error:?}");
        let mut guard = context.state.lock().unwrap();
        if let Some(active) = hotkeys.icons.active() {
            guard.settings.hotkey = Some(active.clone());
            guard.save_settings();
        }
        let _ = guard.gpui_tx.send(AppEvent::HotkeyConflict);
    }
    if let Err(error) = hotkeys.taskbar.set(&mut registry, taskbar.as_ref()) {
        eprintln!("Failed to register taskbar hotkey: {error:?}");
        let mut guard = context.state.lock().unwrap();
        if let Some(active) = hotkeys.taskbar.active() {
            guard.settings.taskbar_hotkey = Some(active.clone());
            guard.save_settings();
        }
        let _ = guard.gpui_tx.send(AppEvent::TaskbarHotkeyConflict);
    }
}

/// Checks if the desktop icons were shown externally while we think they are hidden, or if Explorer
/// restarted and replaced them. Also checks if the taskbar auto-hide state was changed externally.
///
/// Returns true if the internal state was changed as a result, so the caller can
/// refresh anything derived from it (e.g. the tray tooltip).
fn check_native_toggle(state: &SharedState) -> bool {
    let mut guard = state.lock().unwrap();
    let previous = guard.toggle_state;

    let listview = refresh_listview(&mut guard);
    if guard.toggle_state == ToggleState::Hidden && listview.is_some_and(toggle::is_visible) {
        guard.toggle_state = ToggleState::Visible;
    }
    let mut changed = guard.toggle_state != previous;
    if changed {
        let _ = guard.gpui_tx.send(AppEvent::NativeToggleDetected);
    }

    // Check taskbar external state change
    if guard.taskbar_hidden && crate::desktop::taskbar::exists() {
        let current_state = crate::desktop::taskbar::get_taskbar_state();
        // We expect ABS_AUTOHIDE to be set (bit 0). If it's gone, user changed it externally.
        let autohide_active = (current_state & 0x01) != 0;
        if !autohide_active {
            // External change detected - sync internal state
            guard.taskbar_hidden = false;
            guard.taskbar_original_state = None;
            guard.settings.taskbar_original_state = None;
            guard.save_settings();
            changed = true;
        }
    }

    changed
}

fn update_tray_tooltip(hwnd: HWND, state: &SharedState) {
    let guard = state.lock().unwrap();
    let icons_visible = guard.toggle_state == ToggleState::Visible;
    let taskbar_hidden = guard.taskbar_hidden;
    drop(guard);
    tray::update_tooltip(hwnd, icons_visible, taskbar_hidden);
}

fn handle_tray_message(lparam: LPARAM, hwnd: HWND, state: &SharedState) {
    let event = (lparam.0 & 0xFFFF) as u32;
    match event {
        // WM_RBUTTONUP - show context menu
        0x0205 => {
            let guard = state.lock().unwrap();
            let toggle_state = guard.toggle_state;
            let start_with_windows = guard.settings.start_with_windows;
            let show_taskbar_toggle = !guard.settings.hide_taskbar_with_icons;
            let taskbar_hidden = guard.taskbar_hidden;
            drop(guard);
            tray::show_context_menu(
                hwnd,
                toggle_state,
                start_with_windows,
                show_taskbar_toggle,
                taskbar_hidden,
            );
        }
        // WM_LBUTTONUP - single click opens settings window
        0x0202 => {
            let guard = state.lock().unwrap();
            let _ = guard.gpui_tx.send(AppEvent::SettingsWindowRequested);
        }
        // WM_LBUTTONDBLCLK - double click also opens settings window
        0x0203 => {
            let guard = state.lock().unwrap();
            let _ = guard.gpui_tx.send(AppEvent::SettingsWindowRequested);
        }
        _ => {}
    }
}

fn handle_command(wparam: WPARAM, state: &SharedState, hwnd: HWND) {
    let id = (wparam.0 & 0xFFFF) as u32;
    match id {
        tray::IDM_OPEN => {
            let guard = state.lock().unwrap();
            let _ = guard.gpui_tx.send(AppEvent::SettingsWindowRequested);
        }
        tray::IDM_TOGGLE => {
            crate::app_state::perform_toggle(state);
            update_tray_tooltip(hwnd, state);
        }
        tray::IDM_TOGGLE_TASKBAR => {
            crate::app_state::perform_taskbar_toggle(state);
            update_tray_tooltip(hwnd, state);
        }
        tray::IDM_STARTUP => {
            let settings = crate::app_state::change_settings(state, |settings| {
                settings.start_with_windows = !settings.start_with_windows;
            });
            crate::startup::set_startup(settings.start_with_windows);
            let _ = state
                .lock()
                .unwrap()
                .gpui_tx
                .send(AppEvent::SettingsChanged);
        }
        tray::IDM_CLOSE => {
            perform_exit(state, hwnd);
        }
        _ => {}
    }
}

/// Sends ExitRequested to the GPUI thread. The GPUI handler does all restoration.
/// PostQuitMessage breaks the WinAPI message loop after the GPUI thread signals quit.
pub fn perform_exit(state: &SharedState, _hwnd: HWND) {
    let guard = state.lock().unwrap();
    let _ = guard.gpui_tx.send(AppEvent::ExitRequested);
    drop(guard);
    // SAFETY: PostQuitMessage sends WM_QUIT to break the message loop.
    unsafe { PostQuitMessage(0) };
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Retrieve the window context from user data.
    let context_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WindowContext;
    if !context_ptr.is_null() {
        // SAFETY: context_ptr is valid for the lifetime of the message loop.
        let context = unsafe { &*context_ptr };
        let state = &context.state;

        let device_event = wparam.0 as u32;
        let reads_device_header = msg == WM_DEVICECHANGE
            && matches!(
                device_event,
                windows::Win32::UI::WindowsAndMessaging::DBT_DEVICEARRIVAL
                    | windows::Win32::UI::WindowsAndMessaging::DBT_DEVICEREMOVECOMPLETE
            );
        let (device_type, is_monitor_interface) = if reads_device_header {
            device_change_metadata(lparam)
        } else {
            (None, false)
        };
        if should_enqueue_topology(msg, device_event, device_type, is_monitor_interface) {
            enqueue_topology_changed(context.layout_tx.as_ref());
        }
        if should_shutdown_winapi(msg) {
            // SAFETY: This runs on the WinAPI thread and terminates its own message loop.
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }

        match msg {
            WM_COMMAND => {
                handle_command(wparam, state, hwnd);
                return LRESULT(0);
            }
            m if m == tray::WM_TRAYICON => {
                handle_tray_message(lparam, hwnd, state);
                return LRESULT(0);
            }
            WM_REREGISTER_HOTKEY => {
                apply_hotkeys(hwnd, context);
                return LRESULT(0);
            }
            WM_TOGGLE_DESKTOP => {
                // Handles the taskbar too when hide_taskbar_with_icons is on
                crate::app_state::perform_toggle(state);
                update_tray_tooltip(hwnd, state);
                return LRESULT(0);
            }
            WM_RESTORE_TRAY_ICON => {
                tray::add(hwnd, context.tray_icon);
                update_tray_tooltip(hwnd, state);
                return LRESULT(0);
            }
            m if m == context.taskbar_created && m != 0 => {
                // A broadcast can arrive while this thread waits for Explorer with the state
                // locked, so the work is left to the message loop.
                // SAFETY: Posting a payload-free message to our own window.
                let _ =
                    unsafe { PostMessageW(Some(hwnd), WM_RESTORE_TRAY_ICON, WPARAM(0), LPARAM(0)) };
                return LRESULT(0);
            }
            _ => {}
        }
    }

    // SAFETY: DefWindowProcW handles all messages we don't process.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
