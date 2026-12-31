use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};

use crate::desktop::taskbar::{Taskbar, WindowsTaskbar, ABS_ALWAYSONTOP, ABS_AUTOHIDE};
use crate::layout::service::{LayoutCommandSender, LayoutEvent};
use crate::settings::Settings;

/// Current visibility state of desktop icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleState {
    Visible,
    Hidden,
}

/// Messages sent between the WinAPI background thread and GPUI main thread.
#[derive(Debug)]
pub enum AppEvent {
    #[allow(dead_code)]
    ToggleTriggered,
    /// Separate taskbar hotkey pressed (only in separate mode).
    #[allow(dead_code)]
    TaskbarToggleTriggered,
    SettingsWindowRequested,
    /// Settings changed outside the settings window, which has to show the new values.
    SettingsChanged,
    ExitRequested,
    HotkeyConflict(crate::settings::HotkeyBinding),
    /// Taskbar hotkey registration failed - conflict detected.
    TaskbarHotkeyConflict(crate::settings::HotkeyBinding),
    NativeToggleDetected,
    Layout(LayoutEvent),
}

impl From<LayoutEvent> for AppEvent {
    fn from(event: LayoutEvent) -> Self {
        Self::Layout(event)
    }
}

/// Per-icon data captured from the desktop listview.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct IconPosition {
    pub index: usize,
    pub point: (i32, i32),
    pub bounds: (i32, i32, i32, i32),
}

/// Snapshot of all icon positions captured before hiding.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct DesktopSnapshot {
    pub item_count: usize,
    pub positions: Vec<IconPosition>,
    pub captured_at: std::time::Instant,
}

/// Shared application state accessed by both threads.
pub struct AppState {
    pub toggle_state: ToggleState,
    /// Whether the taskbar is currently in app-controlled auto-hide mode.
    pub taskbar_hidden: bool,
    /// Original taskbar state from ABM_GETSTATE before we changed it.
    pub taskbar_original_state: Option<u32>,
    /// The only copy of the settings that may be changed; see `change_settings`.
    pub settings: Settings,
    /// Where changes are saved, or None to keep them in memory only.
    pub settings_path: Option<PathBuf>,
    pub snapshot: Option<DesktopSnapshot>,
    pub listview_hwnd: Option<isize>,
    pub gpui_tx: mpsc::Sender<AppEvent>,
    /// Command-only access to the dedicated layout worker.
    pub layout_tx: Option<LayoutCommandSender>,
    /// HWND of the WinAPI background thread's unshown top-level notification window.
    /// Set by the WinAPI thread after creation; used by GPUI thread to post messages.
    pub winapi_hwnd: Option<isize>,
}

pub type SharedState = Arc<Mutex<AppState>>;

impl AppState {
    pub fn new(settings: Settings, tx: mpsc::Sender<AppEvent>) -> SharedState {
        Arc::new(Mutex::new(AppState {
            toggle_state: ToggleState::Visible,
            taskbar_hidden: false,
            taskbar_original_state: None,
            settings,
            settings_path: None,
            snapshot: None,
            listview_hwnd: None,
            gpui_tx: tx,
            layout_tx: None,
            winapi_hwnd: None,
        }))
    }

    pub fn save_settings(&self) {
        if let Some(path) = &self.settings_path {
            if let Err(error) = self.settings.save_to(path) {
                eprintln!("Failed to save settings: {error}");
            }
        }
    }
}

/// Changes and saves settings, and returns the result. Callers change only the fields they mean to,
/// so that the tray, the settings window and the taskbar never overwrite each other's changes.
pub fn change_settings(state: &SharedState, change: impl FnOnce(&mut Settings)) -> Settings {
    let mut guard = state.lock().unwrap();
    change(&mut guard.settings);
    guard.save_settings();
    guard.settings.clone()
}

/// The app's world-model resolved from the real OS state at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitialState {
    pub toggle_state: ToggleState,
    pub taskbar_hidden: bool,
    pub taskbar_original_state: Option<u32>,
    /// True when settings.taskbar_original_state is stale and must be cleared/saved.
    pub clear_persisted_original: bool,
}

/// Pure resolver for the initial app state. Decides what the app should believe
/// given the *observed* OS facts plus the persisted taskbar original, WITHOUT
/// changing the desktop. Kept free of WinAPI so it can be unit-tested exhaustively.
///
/// - Icons: IsWindowVisible is authoritative, so we adopt it verbatim.
/// - Taskbar: the auto-hide bit is reliable as a fact but ambiguous as to cause,
///   so we only claim control when we have a persisted record AND auto-hide is
///   still active. If the record exists but auto-hide is off, the user/Explorer
///   reset it externally and we drop the stale record. With no record we never
///   claim auto-hide (it's the user's own preference).
pub fn resolve_initial_state(
    icons_visible: bool,
    taskbar_autohide: bool,
    persisted_original: Option<u32>,
) -> InitialState {
    let toggle_state = if icons_visible {
        ToggleState::Visible
    } else {
        ToggleState::Hidden
    };

    let (taskbar_hidden, taskbar_original_state, clear_persisted_original) =
        match persisted_original {
            // We enabled auto-hide before and it's still on → resume control.
            Some(orig) if taskbar_autohide => (true, Some(orig), false),
            // We had control but auto-hide is off now → external reset; drop stale record.
            Some(_) => (false, None, true),
            // No record → never claim the taskbar, even if auto-hide happens to be on.
            None => (false, None, false),
        };

    InitialState {
        toggle_state,
        taskbar_hidden,
        taskbar_original_state,
        clear_persisted_original,
    }
}

/// Queries the live OS state and resolves the initial app state.
///
/// Side effects are limited to clearing a stale persisted taskbar original in `settings`,
/// which the caller has to save — it never changes desktop icon or taskbar visibility. Returns
/// the resolved state and the desktop listview handle (raw isize) if found, so the
/// caller can seed AppState without a second lookup.
pub fn detect_initial_state(settings: &mut Settings) -> (InitialState, Option<isize>) {
    use crate::desktop::{finder, taskbar, toggle};

    let listview = finder::find_desktop_listview();
    // If we can't locate the listview, assume Visible — the safest default, and the
    // next toggle re-resolves the handle anyway.
    let icons_visible = listview.map(toggle::is_visible).unwrap_or(true);
    let taskbar_autohide = taskbar::is_autohide_active();

    let resolved = resolve_initial_state(
        icons_visible,
        taskbar_autohide,
        settings.taskbar_original_state,
    );

    if resolved.clear_persisted_original {
        settings.taskbar_original_state = None;
    }

    (resolved, listview.map(|h| h.0 as isize))
}

/// Toggles the taskbar auto-hide state. Updates AppState and persists to settings.
pub fn perform_taskbar_toggle(state: &SharedState) {
    let mut guard = state.lock().unwrap();

    let changed = if guard.taskbar_hidden {
        show_taskbar(&mut guard, &mut WindowsTaskbar)
    } else {
        hide_taskbar(&mut guard, &mut WindowsTaskbar)
    };
    if changed {
        guard.save_settings();
    }
}

/// Hides the taskbar by turning on auto-hide, unless the user already has it on: that setting is
/// theirs, and taking it over would mean turning it off again later.
///
/// Returns whether the settings changed and have to be saved.
pub fn hide_taskbar(guard: &mut AppState, taskbar: &mut impl Taskbar) -> bool {
    if guard.taskbar_hidden {
        return false;
    }
    let original = taskbar.state();
    if original & ABS_AUTOHIDE != 0 {
        return false;
    }
    taskbar.set_state(ABS_AUTOHIDE | ABS_ALWAYSONTOP);
    guard.taskbar_hidden = true;
    guard.taskbar_original_state = Some(original);
    guard.settings.taskbar_original_state = Some(original);
    true
}

/// Puts the taskbar back the way it was before `hide_taskbar`. A taskbar that is not under our
/// control is left alone, and any leftover record of it is dropped.
///
/// Returns whether the settings changed and have to be saved.
pub fn show_taskbar(guard: &mut AppState, taskbar: &mut impl Taskbar) -> bool {
    let recorded = guard.settings.taskbar_original_state.take();
    let original = guard.taskbar_original_state.take().or(recorded);
    if guard.taskbar_hidden {
        // Windows 7+ is always on top, so never restore a bare 0.
        taskbar.set_state(original.unwrap_or(0) | ABS_ALWAYSONTOP);
        guard.taskbar_hidden = false;
    }
    recorded.is_some()
}

/// Gives the taskbar back to the user on app exit.
pub fn restore_taskbar_for_exit(guard: &mut AppState) {
    if show_taskbar(guard, &mut WindowsTaskbar) {
        guard.save_settings();
    }
}

/// Performs the toggle operation: hide if visible, show if hidden.
/// Re-resolves the listview HWND if stale or not yet found.
pub fn perform_toggle(state: &SharedState) {
    use crate::desktop::{finder, positions, toggle};
    use windows::Win32::Foundation::HWND;

    let mut guard = state.lock().unwrap();

    // Resolve or re-resolve the listview handle
    let listview = match guard.listview_hwnd {
        Some(raw) => {
            let hwnd = HWND(raw as *mut _);
            // Verify the window still exists
            // SAFETY: IsWindow is a read-only query on a window handle.
            let valid =
                unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd)) }.as_bool();
            if valid {
                hwnd
            } else {
                match finder::find_desktop_listview() {
                    Some(h) => {
                        guard.listview_hwnd = Some(h.0 as isize);
                        h
                    }
                    None => {
                        eprintln!("Could not find desktop listview");
                        return;
                    }
                }
            }
        }
        None => match finder::find_desktop_listview() {
            Some(h) => {
                guard.listview_hwnd = Some(h.0 as isize);
                h
            }
            None => {
                eprintln!("Could not find desktop listview");
                return;
            }
        },
    };

    let combined_mode = guard.settings.hide_taskbar_with_icons;

    match guard.toggle_state {
        ToggleState::Visible => {
            // Save snapshot before hiding
            if let Some(snapshot) = positions::save_snapshot(listview) {
                guard.snapshot = Some(snapshot);
            }
            toggle::hide_icons(listview);
            guard.toggle_state = ToggleState::Hidden;

            // In combined mode, also enable taskbar auto-hide
            if combined_mode && hide_taskbar(&mut guard, &mut WindowsTaskbar) {
                guard.save_settings();
            }
        }
        ToggleState::Hidden => {
            toggle::show_icons(listview);
            if let Some(ref snapshot) = guard.snapshot {
                positions::restore_snapshot(listview, snapshot);
            }
            guard.snapshot = None;
            guard.toggle_state = ToggleState::Visible;

            // In combined mode, restore taskbar
            if combined_mode && show_taskbar(&mut guard, &mut WindowsTaskbar) {
                guard.save_settings();
            }
        }
    }
}
