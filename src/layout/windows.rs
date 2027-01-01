//! DPI-aware capture and fail-closed restoration of already-open desktop windows.

use super::display::{DisplayBackend, WindowsDisplayBackend};
use super::matching::serials_conflict;
use super::{
    ExactPlacement, MonitorFingerprint, Rect, RestoreReport, SkippedWindow, WindowGeometry,
    WindowIdentity, WindowSnapshot,
};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::fmt;
use std::mem::size_of;
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{w, BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, EnumWindows, GetClassNameW, GetDesktopWindow,
    GetForegroundWindow, GetShellWindow, GetWindow, GetWindowLongPtrW, GetWindowPlacement,
    GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowArranged, IsWindowVisible,
    SendMessageTimeoutW, SetWindowPlacement, GWL_EXSTYLE, GW_HWNDNEXT, GW_HWNDPREV, GW_OWNER,
    SMTO_ABORTIFHUNG, SMTO_BLOCK, WINDOWPLACEMENT, WM_NULL, WPF_ASYNCWINDOWPLACEMENT,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

/// Reported for a saved window whose application is not open, which is routine rather than a fault.
pub const MISSING_WINDOW_REASON: &str = "matching open window is missing";

const NORMAL_SHOW_STATE: u32 = 1;
const MINIMIZED_SHOW_STATE: u32 = 2;
const MAXIMIZED_SHOW_STATE: u32 = 3;
const SHOW_NO_ACTIVATE: u32 = 4;
const SHOW_MINIMIZED_NO_ACTIVATE: u32 = 7;
/// Width of the transparent resize border around most windows, in 96-DPI units.
const INVISIBLE_BORDER: i64 = 8;
const PLACEMENT_ATTEMPTS: u32 = 3;
const PLACEMENT_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowRestorePolicy {
    pub allow_activating_maximize: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EligibilityFacts {
    pub visible: bool,
    pub cloaked: bool,
    pub tool_window: bool,
    pub owned: bool,
    pub shell_or_system: bool,
    pub current_process: bool,
    pub usable_process_identity: bool,
}

pub fn is_window_eligible(facts: EligibilityFacts) -> bool {
    facts.visible
        && !facts.cloaked
        && !facts.tool_window
        && !facts.owned
        && !facts.shell_or_system
        && !facts.current_process
        && facts.usable_process_identity
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellWindowFacts<'a> {
    pub hwnd_hint: u64,
    pub shell_hwnd_hint: u64,
    pub desktop_hwnd_hint: u64,
    pub process_id: u32,
    pub executable_path: &'a str,
    pub class_name: &'a str,
}

pub fn is_shell_or_system_window(facts: ShellWindowFacts<'_>) -> bool {
    let shell_handle = facts.shell_hwnd_hint != 0 && facts.hwnd_hint == facts.shell_hwnd_hint;
    let desktop_handle = facts.desktop_hwnd_hint != 0 && facts.hwnd_hint == facts.desktop_hwnd_hint;
    let system_process = matches!(facts.process_id, 0 | 4);
    let system_class = [
        "Progman",
        "WorkerW",
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "DV2ControlHost",
        "Windows.UI.Core.CoreWindow",
        "XamlExplorerHostIslandWindow",
        "TopLevelWindowForOverflowXamlIsland",
    ]
    .iter()
    .any(|system| facts.class_name.eq_ignore_ascii_case(system));
    let system_executable = facts
        .executable_path
        .rsplit(['\\', '/'])
        .next()
        .is_some_and(|name| {
            [
                "ShellExperienceHost.exe",
                "StartMenuExperienceHost.exe",
                "SearchHost.exe",
                "TextInputHost.exe",
            ]
            .iter()
            .any(|system| name.eq_ignore_ascii_case(system))
        });

    shell_handle || desktop_handle || system_process || system_class || system_executable
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveMonitor {
    pub fingerprint: MonitorFingerprint,
    pub bounds: Rect,
    pub work_area: Rect,
    pub dpi: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveWindow {
    pub identity: WindowIdentity,
    /// Current `GetWindowRect` in screen coordinates. Authoritative only while `arranged`.
    pub window_rect: Rect,
    /// Current DWM extended-frame bounds, retained for ownership/fallback only.
    pub frame_rect: Rect,
    /// `WINDOWPLACEMENT.rcNormalPosition` in workspace coordinates. This is authoritative even
    /// when the current live frame is iconic or maximized, but not while the window is `arranged`:
    /// Windows then reports the rectangle the window had before it was snapped.
    pub normal_position: Rect,
    /// Definitive `MonitorFromWindow` result captured as physical monitor bounds. This avoids
    /// guessing ownership by interpreting workspace coordinates against multiple work areas.
    pub owning_monitor_bounds: Rect,
    pub show_state: u32,
    /// Whether Windows is currently holding the window in a snapped position.
    pub arranged: bool,
    pub dpi: u32,
}

impl LiveWindow {
    /// The restored-state rectangle a user would expect to get back, in screen coordinates.
    fn restorable_screen_rect(&self, monitor: &LiveMonitor) -> Result<Rect, WindowError> {
        if self.arranged {
            Ok(self.window_rect)
        } else {
            workspace_to_screen(self.normal_position, monitor)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchOutcome {
    Matched { current_index: usize },
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacementSafetySnapshot {
    pub foreground_hwnd: u64,
    pub previous_hwnd: u64,
    pub next_hwnd: u64,
}

pub fn placement_preserves_focus_and_z(
    before: PlacementSafetySnapshot,
    after: PlacementSafetySnapshot,
) -> bool {
    before == after
}

pub fn placement_safety_is_acceptable(
    show_command: u32,
    before: PlacementSafetySnapshot,
    after: PlacementSafetySnapshot,
) -> bool {
    show_command == MAXIMIZED_SHOW_STATE || placement_preserves_focus_and_z(before, after)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowError {
    Platform(String),
    AccessDenied(String),
    InvalidGeometry(String),
}

impl fmt::Display for WindowError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Platform(message) => write!(formatter, "{message}"),
            Self::AccessDenied(message) => write!(formatter, "{message}"),
            Self::InvalidGeometry(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for WindowError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlacementOutcome {
    Verified,
    Indeterminate(String),
}

/// Assign a stable ordinal within each executable/class group. Titles sort first and HWND only
/// breaks otherwise identical ties, making the result independent of EnumWindows traversal order.
pub fn assign_duplicate_ordinals(identities: &mut [WindowIdentity]) {
    let mut indices: Vec<_> = (0..identities.len()).collect();
    indices.sort_by(|first, second| {
        identity_group_key(&identities[*first])
            .cmp(&identity_group_key(&identities[*second]))
            .then_with(|| identities[*first].title.cmp(&identities[*second].title))
            .then_with(|| {
                identities[*first]
                    .hwnd_hint
                    .cmp(&identities[*second].hwnd_hint)
            })
    });
    let mut previous_group: Option<(String, String)> = None;
    let mut ordinal = 0;
    for index in indices {
        let group = identity_group_key(&identities[index]);
        if previous_group.as_ref() == Some(&group) {
            ordinal += 1;
        } else {
            ordinal = 0;
            previous_group = Some(group);
        }
        identities[index].ordinal = ordinal;
    }
}

fn identity_group_key(identity: &WindowIdentity) -> (String, String) {
    (
        identity.executable_path.to_lowercase(),
        identity.class_name.to_lowercase(),
    )
}

fn same_executable_and_class(first: &WindowIdentity, second: &WindowIdentity) -> bool {
    first
        .executable_path
        .eq_ignore_ascii_case(&second.executable_path)
        && first.class_name.eq_ignore_ascii_case(&second.class_name)
}

/// Whether an HWND still refers to the window it was matched to moments earlier. The title, and the
/// ordinal derived from it, are ignored because applications change their titles at any time.
pub fn revalidated_window_identity_matches(
    expected: &WindowIdentity,
    revalidated: &WindowIdentity,
) -> bool {
    expected.hwnd_hint == revalidated.hwnd_hint
        && expected.process_id == revalidated.process_id
        && expected.process_creation_hint == revalidated.process_creation_hint
        && same_executable_and_class(expected, revalidated)
}

/// How well an open window fits a saved one; later fields only break ties in earlier ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct MatchStrength {
    same_instance: bool,
    same_title: bool,
    same_installation: bool,
    shared_title_words: usize,
}

/// Pairs each saved window with a different open window of the same app, best fits first.
///
/// Titles only help choose between several windows of one app. They follow whatever the app is
/// showing, so a changed title never means that the app is closed.
pub fn match_windows(saved: &[WindowIdentity], current: &[WindowIdentity]) -> Vec<MatchOutcome> {
    let mut pairs = Vec::new();
    for (saved_index, saved_window) in saved.iter().enumerate() {
        for (current_index, current_window) in current.iter().enumerate() {
            if let Some(strength) = match_strength(saved_window, current_window) {
                pairs.push((strength, saved_index, current_index));
            }
        }
    }
    // Equal fits fall back to window handles so that enumeration order never changes the result.
    pairs.sort_by_key(|(strength, saved_index, current_index)| {
        (
            Reverse(*strength),
            saved[*saved_index].hwnd_hint,
            current[*current_index].hwnd_hint,
        )
    });

    let mut outcomes = vec![MatchOutcome::Missing; saved.len()];
    let mut used_current = vec![false; current.len()];
    for (_, saved_index, current_index) in pairs {
        if outcomes[saved_index] == MatchOutcome::Missing && !used_current[current_index] {
            outcomes[saved_index] = MatchOutcome::Matched { current_index };
            used_current[current_index] = true;
        }
    }
    outcomes
}

fn match_strength(saved: &WindowIdentity, current: &WindowIdentity) -> Option<MatchStrength> {
    let same_instance = saved.hwnd_hint != 0
        && saved.process_id != 0
        && saved.process_creation_hint != 0
        && saved.hwnd_hint == current.hwnd_hint
        && saved.process_id == current.process_id
        && saved.process_creation_hint == current.process_creation_hint;
    let same_title = saved.title == current.title;
    if !same_instance && !(is_same_app(saved, current) && (same_title || !hosts_many_apps(saved))) {
        return None;
    }
    Some(MatchStrength {
        same_instance,
        same_title,
        same_installation: saved
            .executable_path
            .eq_ignore_ascii_case(&current.executable_path),
        shared_title_words: title_words(&saved.title)
            .intersection(&title_words(&current.title))
            .count(),
    })
}

fn is_same_app(first: &WindowIdentity, second: &WindowIdentity) -> bool {
    without_versions(&first.executable_path) == without_versions(&second.executable_path)
        && stable_class_name(&first.class_name) == stable_class_name(&second.class_name)
}

/// Every Store app shown by this program has the same path and class, so only the title, which is
/// the app's name, tells them apart.
fn hosts_many_apps(window: &WindowIdentity) -> bool {
    window
        .executable_path
        .rsplit(['\\', '/'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
}

/// Replaces dotted version numbers, because many apps install every update into a new folder such
/// as `Discord\app-1.0.9012`.
fn without_versions(path: &str) -> String {
    let path = path.to_lowercase();
    let mut result = String::with_capacity(path.len());
    let mut rest = path.as_str();
    while let Some(start) = rest.find(|character: char| character.is_ascii_digit()) {
        result.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = rest
            .find(|character: char| !character.is_ascii_digit() && character != '.')
            .unwrap_or(rest.len());
        let number = rest[..end].trim_end_matches('.');
        result.push_str(if number.contains('.') { "*" } else { number });
        rest = &rest[number.len()..];
    }
    result.push_str(rest);
    result
}

/// Drops the parts of a window class that some UI toolkits generate anew for each launch or
/// toolkit version.
fn stable_class_name(class_name: &str) -> String {
    let class_name = class_name.to_lowercase();
    if class_name.starts_with("hwndwrapper[") {
        // WPF: HwndWrapper[<app>;<thread>;<random GUID>]
        if let Some((stable, _)) = class_name.rsplit_once(';') {
            return stable.into();
        }
    } else if class_name.starts_with("windowsforms") {
        // Windows Forms: WindowsForms10.Window.8.app.0.<hash>
        if let Some((stable, _)) = class_name.split_once(".app.") {
            return stable.into();
        }
    } else if class_name.starts_with("afx:") {
        // MFC: Afx:<module address>:<style>:...
        return "afx:".into();
    } else if let Some(versioned) = class_name.strip_prefix("qt") {
        // Qt: Qt<version>QWindowIcon
        return format!(
            "qt{}",
            versioned.trim_start_matches(|character: char| character.is_ascii_digit())
        );
    }
    class_name
}

fn title_words(title: &str) -> HashSet<String> {
    title
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

pub fn workspace_to_screen(rect: Rect, monitor: &LiveMonitor) -> Result<Rect, WindowError> {
    translate_rect(
        rect,
        i64::from(monitor.work_area.x) - i64::from(monitor.bounds.x),
        i64::from(monitor.work_area.y) - i64::from(monitor.bounds.y),
    )
}

pub fn screen_to_workspace(rect: Rect, monitor: &LiveMonitor) -> Result<Rect, WindowError> {
    translate_rect(
        rect,
        i64::from(monitor.bounds.x) - i64::from(monitor.work_area.x),
        i64::from(monitor.bounds.y) - i64::from(monitor.work_area.y),
    )
}

fn translate_rect(rect: Rect, dx: i64, dy: i64) -> Result<Rect, WindowError> {
    Ok(Rect {
        x: checked_i32(i64::from(rect.x) + dx)?,
        y: checked_i32(i64::from(rect.y) + dy)?,
        width: rect.width,
        height: rect.height,
    })
}

fn screen_rect_to_geometry(
    rect: Rect,
    monitor: &LiveMonitor,
    dpi: u32,
    show_state: u32,
) -> Result<WindowGeometry, WindowError> {
    valid_rect(rect)?;
    if dpi == 0 || monitor.dpi == 0 {
        return Err(WindowError::InvalidGeometry("window DPI is zero".into()));
    }
    Ok(WindowGeometry {
        x: scale(
            i64::from(rect.x) - i64::from(monitor.bounds.x),
            96,
            monitor.dpi,
        )?,
        y: scale(
            i64::from(rect.y) - i64::from(monitor.bounds.y),
            96,
            monitor.dpi,
        )?,
        width: scale(i64::from(rect.width), 96, monitor.dpi)?,
        height: scale(i64::from(rect.height), 96, monitor.dpi)?,
        show_state: normalize_show_state(show_state),
        dpi,
        exact: Some(ExactPlacement {
            rect: translate_rect(
                rect,
                -i64::from(monitor.bounds.x),
                -i64::from(monitor.bounds.y),
            )?,
            monitor_width: monitor.bounds.width,
            monitor_height: monitor.bounds.height,
            monitor_dpi: monitor.dpi,
        }),
    })
}

fn geometry_to_screen_rect(
    geometry: WindowGeometry,
    monitor: &LiveMonitor,
) -> Result<Rect, WindowError> {
    if monitor.dpi == 0 || geometry.width <= 0 || geometry.height <= 0 {
        return Err(WindowError::InvalidGeometry(
            "saved or target window geometry is invalid".into(),
        ));
    }
    if let Some(exact) = geometry.exact.filter(|exact| {
        exact.monitor_width == monitor.bounds.width
            && exact.monitor_height == monitor.bounds.height
            && exact.monitor_dpi == monitor.dpi
    }) {
        return translate_rect(
            exact.rect,
            i64::from(monitor.bounds.x),
            i64::from(monitor.bounds.y),
        );
    }
    let rect = Rect {
        x: checked_i32(
            i64::from(monitor.bounds.x) + i64::from(scale(i64::from(geometry.x), monitor.dpi, 96)?),
        )?,
        y: checked_i32(
            i64::from(monitor.bounds.y) + i64::from(scale(i64::from(geometry.y), monitor.dpi, 96)?),
        )?,
        width: scale(i64::from(geometry.width), monitor.dpi, 96)?,
        height: scale(i64::from(geometry.height), monitor.dpi, 96)?,
    };
    fit_to_monitor(rect, monitor)
}

/// Moves, and if necessary shrinks, a rectangle saved on a monitor of a different size or scale so
/// that it does not end up on another monitor. The invisible resize borders may still hang over.
fn fit_to_monitor(rect: Rect, monitor: &LiveMonitor) -> Result<Rect, WindowError> {
    let border = i64::from(scale(INVISIBLE_BORDER, monitor.dpi, 96)?);
    let fit = |start: i32, length: i32, area_start: i32, area_length: i32| {
        let first = i64::from(area_start) - border;
        let available = i64::from(area_length) + 2 * border;
        let length = i64::from(length).min(available);
        let last = first + available - length;
        Ok::<_, WindowError>((
            checked_i32(i64::from(start).clamp(first, last))?,
            checked_i32(length)?,
        ))
    };
    let area = monitor.work_area;
    let (x, width) = fit(rect.x, rect.width, area.x, area.width)?;
    let (y, height) = fit(rect.y, rect.height, area.y, area.height)?;
    Ok(Rect {
        x,
        y,
        width,
        height,
    })
}

fn scale(value: i64, numerator: u32, denominator: u32) -> Result<i32, WindowError> {
    if denominator == 0 {
        return Err(WindowError::InvalidGeometry(
            "DPI denominator is zero".into(),
        ));
    }
    let product = value
        .checked_mul(i64::from(numerator))
        .ok_or_else(|| WindowError::InvalidGeometry("geometry multiplication overflow".into()))?;
    let half = i64::from(denominator) / 2;
    let rounded = if product >= 0 {
        product.checked_add(half)
    } else {
        product.checked_sub(half)
    }
    .ok_or_else(|| WindowError::InvalidGeometry("geometry rounding overflow".into()))?
        / i64::from(denominator);
    checked_i32(rounded)
}

fn checked_i32(value: i64) -> Result<i32, WindowError> {
    i32::try_from(value)
        .map_err(|_| WindowError::InvalidGeometry("window coordinate exceeds i32".into()))
}

fn valid_rect(rect: Rect) -> Result<(), WindowError> {
    if rect.width <= 0
        || rect.height <= 0
        || rect.x.checked_add(rect.width).is_none()
        || rect.y.checked_add(rect.height).is_none()
    {
        return Err(WindowError::InvalidGeometry(
            "window rectangle is empty or overflows".into(),
        ));
    }
    Ok(())
}

fn normalize_show_state(show_state: u32) -> u32 {
    match show_state {
        2 | 6 | 7 | 11 => MINIMIZED_SHOW_STATE,
        3 => MAXIMIZED_SHOW_STATE,
        _ => NORMAL_SHOW_STATE,
    }
}

/// Picks the least intrusive show command that produces the saved state.
///
/// `SW_SHOWNA` ("keep the current state") is deliberately never used, even when the state already
/// matches: it raises top-level windows above the others, and keeps a snapped window marked as
/// snapped after it has been moved somewhere else.
pub fn placement_show_command(
    saved_show_state: u32,
    policy: WindowRestorePolicy,
) -> Result<u32, WindowError> {
    match normalize_show_state(saved_show_state) {
        MINIMIZED_SHOW_STATE => Ok(SHOW_MINIMIZED_NO_ACTIVATE),
        MAXIMIZED_SHOW_STATE if policy.allow_activating_maximize => Ok(MAXIMIZED_SHOW_STATE),
        MAXIMIZED_SHOW_STATE => Err(WindowError::AccessDenied(
            "maximized-state restore requires the opt-in setting because Windows may activate or reorder the window".into(),
        )),
        _ => Ok(SHOW_NO_ACTIVATE),
    }
}

fn monitor_for_window<'a>(
    window: &LiveWindow,
    monitors: &'a [LiveMonitor],
) -> Result<&'a LiveMonitor, WindowError> {
    let matches: Vec<_> = monitors
        .iter()
        .filter(|monitor| monitor.bounds == window.owning_monitor_bounds)
        .collect();
    if matches.len() > 1 {
        return Err(WindowError::InvalidGeometry(
            "owning monitor bounds map ambiguously to live monitors".into(),
        ));
    }
    matches.into_iter().next().ok_or_else(|| {
        WindowError::InvalidGeometry("owning monitor is not in live display context".into())
    })
}

pub fn capture_window_snapshots(
    windows: &[LiveWindow],
    monitors: &[LiveMonitor],
) -> Result<Vec<WindowSnapshot>, WindowError> {
    let mut identities: Vec<_> = windows
        .iter()
        .map(|window| window.identity.clone())
        .collect();
    assign_duplicate_ordinals(&mut identities);
    windows
        .iter()
        .zip(identities)
        .map(|(window, identity)| {
            let monitor = monitor_for_window(window, monitors)?;
            Ok(WindowSnapshot {
                identity,
                geometry: screen_rect_to_geometry(
                    window.restorable_screen_rect(monitor)?,
                    monitor,
                    window.dpi,
                    window.show_state,
                )?,
                monitor: monitor.fingerprint.clone(),
            })
        })
        .collect()
}

pub trait WindowRestoreIo {
    fn current_windows(&mut self) -> Result<Vec<LiveWindow>, WindowError>;
    fn current_monitors(&mut self) -> Result<Vec<LiveMonitor>, WindowError>;
    fn window_responsive(&mut self, current_index: usize) -> Result<bool, WindowError>;
    fn set_window_placement(
        &mut self,
        current_index: usize,
        normal_position: Rect,
        show_command: u32,
    ) -> Result<PlacementOutcome, WindowError>;
    fn revalidate_window_identity(
        &mut self,
        current_index: usize,
        expected: &WindowIdentity,
    ) -> Result<bool, WindowError>;
}

pub fn restore_window_snapshots<B: WindowRestoreIo>(
    backend: &mut B,
    saved: &[WindowSnapshot],
    policy: WindowRestorePolicy,
) -> RestoreReport {
    let mut report = RestoreReport::default();
    let current = match backend.current_windows() {
        Ok(current) => current,
        Err(error) => {
            skip_all(
                &mut report,
                saved,
                format!("window enumeration failed: {error}"),
            );
            return report;
        }
    };
    let monitors = match backend.current_monitors() {
        Ok(monitors) => monitors,
        Err(error) => {
            skip_all(
                &mut report,
                saved,
                format!("monitor enumeration failed: {error}"),
            );
            return report;
        }
    };
    let current_identities: Vec<_> = current
        .iter()
        .map(|window| window.identity.clone())
        .collect();
    let saved_identities: Vec<_> = saved.iter().map(|window| window.identity.clone()).collect();
    let matches = match_windows(&saved_identities, &current_identities);
    let monitor_matches = resolve_target_monitors(saved, &monitors);

    for (saved_index, (saved_window, outcome)) in saved.iter().zip(matches).enumerate() {
        let current_index = match outcome {
            MatchOutcome::Matched { current_index } => current_index,
            MatchOutcome::Missing => {
                skip(&mut report, saved_window, MISSING_WINDOW_REASON);
                continue;
            }
        };
        let monitor = match &monitor_matches[saved_index] {
            Ok(index) => &monitors[*index],
            Err(reason) => {
                skip(&mut report, saved_window, reason.clone());
                continue;
            }
        };
        let current_window = &current[current_index];
        let on_target_monitor = current_window.owning_monitor_bounds == monitor.bounds;
        let target = geometry_to_screen_rect(saved_window.geometry, monitor).and_then(|screen| {
            screen_to_workspace(screen, monitor).map(|workspace| (screen, workspace))
        });
        let (target_screen, normal_position) = match target {
            Ok(target) => target,
            Err(error) => {
                skip(
                    &mut report,
                    saved_window,
                    format!("saved window geometry was rejected: {error}"),
                );
                continue;
            }
        };
        if on_target_monitor
            && already_placed(
                current_window,
                saved_window.geometry,
                target_screen,
                monitor,
            )
        {
            report.restored_windows += 1;
            continue;
        }
        let show_command = match placement_show_command(saved_window.geometry.show_state, policy) {
            Ok(command) => command,
            Err(error) => {
                skip(
                    &mut report,
                    saved_window,
                    format!("show-state restore was rejected: {error}"),
                );
                continue;
            }
        };
        match backend.window_responsive(current_index) {
            Ok(true) => {}
            Ok(false) => {
                skip(
                    &mut report,
                    saved_window,
                    "matching window is unresponsive; placement was not posted",
                );
                continue;
            }
            Err(error) => {
                skip(
                    &mut report,
                    saved_window,
                    format!("window responsiveness check failed: {error}"),
                );
                continue;
            }
        }
        // Windows never moves an already-maximized window to another monitor; it only remembers the
        // new normal rectangle. The window has to be put on the target monitor first.
        let must_unmaximize = show_command == MAXIMIZED_SHOW_STATE
            && normalize_show_state(current_window.show_state) == MAXIMIZED_SHOW_STATE
            && !on_target_monitor;
        let placement = if must_unmaximize {
            backend
                .set_window_placement(current_index, normal_position, SHOW_NO_ACTIVATE)
                .and_then(|_| {
                    backend.set_window_placement(current_index, normal_position, show_command)
                })
        } else {
            backend.set_window_placement(current_index, normal_position, show_command)
        };
        match placement {
            Ok(PlacementOutcome::Verified) => {
                match backend.revalidate_window_identity(current_index, &current_window.identity) {
                    Ok(true) => report.restored_windows += 1,
                    Ok(false) => indeterminate(
                        &mut report,
                        saved_window,
                        "window identity changed after verified placement",
                    ),
                    Err(error) => indeterminate(
                        &mut report,
                        saved_window,
                        format!("post-placement identity revalidation failed: {error}"),
                    ),
                }
            }
            Ok(PlacementOutcome::Indeterminate(reason)) => {
                indeterminate(&mut report, saved_window, reason);
            }
            Err(error) => {
                skip(
                    &mut report,
                    saved_window,
                    format!("window rejected placement: {error}"),
                );
            }
        }
    }
    report
}

fn already_placed(
    current: &LiveWindow,
    saved: WindowGeometry,
    target_screen: Rect,
    monitor: &LiveMonitor,
) -> bool {
    if normalize_show_state(current.show_state) != normalize_show_state(saved.show_state) {
        return false;
    }
    let Ok(screen) = current.restorable_screen_rect(monitor) else {
        return false;
    };
    if screen == target_screen {
        return true;
    }
    // Profiles saved without exact pixels can only be compared at their rounded precision.
    saved.exact.is_none()
        && screen_rect_to_geometry(screen, monitor, current.dpi, current.show_state).is_ok_and(
            |geometry| {
                (geometry.x, geometry.y, geometry.width, geometry.height)
                    == (saved.x, saved.y, saved.width, saved.height)
            },
        )
}

fn skip_all(report: &mut RestoreReport, saved: &[WindowSnapshot], reason: String) {
    for window in saved {
        skip(report, window, reason.clone());
    }
}

fn skip(report: &mut RestoreReport, saved: &WindowSnapshot, reason: impl Into<String>) {
    report.skipped_windows.push(SkippedWindow {
        identity: saved.identity.clone(),
        reason: reason.into(),
    });
}

fn indeterminate(report: &mut RestoreReport, saved: &WindowSnapshot, reason: impl Into<String>) {
    report.indeterminate_windows.push(SkippedWindow {
        identity: saved.identity.clone(),
        reason: reason.into(),
    });
}

fn resolve_target_monitors(
    saved: &[WindowSnapshot],
    current: &[LiveMonitor],
) -> Vec<Result<usize, String>> {
    let mut distinct = Vec::<MonitorFingerprint>::new();
    let mut snapshot_groups = Vec::with_capacity(saved.len());
    for window in saved {
        let group = distinct
            .iter()
            .position(|fingerprint| fingerprint == &window.monitor)
            .unwrap_or_else(|| {
                distinct.push(window.monitor.clone());
                distinct.len() - 1
            });
        snapshot_groups.push(group);
    }
    let mut resolved: Vec<Result<usize, String>> = distinct
        .iter()
        .map(
            |fingerprint| match monitor_candidates(fingerprint, current) {
                candidates if candidates.is_empty() => {
                    Err("target monitor fingerprint is missing".into())
                }
                candidates if candidates.len() == 1 => Ok(candidates[0]),
                _ => Err("target monitor fingerprint is ambiguous".into()),
            },
        )
        .collect();
    for current_index in 0..current.len() {
        let collisions: Vec<_> = resolved
            .iter()
            .enumerate()
            .filter(|(_, result)| result.as_ref() == Ok(&current_index))
            .map(|(saved_index, _)| saved_index)
            .collect();
        if collisions.len() > 1 {
            let reason = "distinct saved monitors do not have a one-to-one live mapping";
            for saved_index in collisions {
                resolved[saved_index] = Err(reason.into());
            }
        }
    }
    snapshot_groups
        .into_iter()
        .map(|group| resolved[group].clone())
        .collect()
}

fn monitor_candidates(saved: &MonitorFingerprint, current: &[LiveMonitor]) -> Vec<usize> {
    for candidates in [
        monitor_indices_at_tier(current, |candidate| candidate == saved),
        monitor_indices_at_tier(current, |candidate| {
            !saved.edid_manufacturer.is_empty()
                && !saved.edid_serial_text.trim().is_empty()
                && candidate
                    .edid_manufacturer
                    .eq_ignore_ascii_case(&saved.edid_manufacturer)
                && candidate
                    .edid_serial_text
                    .trim()
                    .eq_ignore_ascii_case(saved.edid_serial_text.trim())
        }),
        monitor_indices_at_tier(current, |candidate| {
            saved.edid_serial_number != 0
                && !serials_conflict(saved, candidate)
                && candidate
                    .edid_manufacturer
                    .eq_ignore_ascii_case(&saved.edid_manufacturer)
                && candidate.edid_serial_number == saved.edid_serial_number
        }),
        monitor_indices_at_tier(current, |candidate| {
            !saved.edid_hash.is_empty()
                && candidate.edid_hash.eq_ignore_ascii_case(&saved.edid_hash)
        }),
    ] {
        if !candidates.is_empty() {
            return candidates;
        }
    }
    monitor_indices_at_tier(current, |candidate| {
        !saved.edid_manufacturer.is_empty()
            && !serials_conflict(saved, candidate)
            && saved.edid_product != 0
            && !saved.friendly_name.trim().is_empty()
            && candidate
                .edid_manufacturer
                .eq_ignore_ascii_case(&saved.edid_manufacturer)
            && candidate.edid_product == saved.edid_product
            && candidate
                .friendly_name
                .eq_ignore_ascii_case(&saved.friendly_name)
    })
}

fn monitor_indices_at_tier<F>(current: &[LiveMonitor], predicate: F) -> Vec<usize>
where
    F: Fn(&MonitorFingerprint) -> bool,
{
    current
        .iter()
        .enumerate()
        .filter(|(_, monitor)| predicate(&monitor.fingerprint))
        .map(|(index, _)| index)
        .collect()
}

pub trait WindowBackend {
    fn capture(&mut self) -> Result<Vec<WindowSnapshot>, WindowError>;
    fn restore(&mut self, saved: &[WindowSnapshot], policy: WindowRestorePolicy) -> RestoreReport;
}

#[derive(Default)]
pub struct WindowsWindowBackend;

impl WindowsWindowBackend {
    pub fn new() -> Self {
        Self
    }
}

impl WindowBackend for WindowsWindowBackend {
    fn capture(&mut self) -> Result<Vec<WindowSnapshot>, WindowError> {
        let _dpi_context = ThreadDpiContext::per_monitor_v2()?;
        let mut io = WindowsWindowIo::default();
        let windows = io.current_windows()?;
        let monitors = io.current_monitors()?;
        capture_window_snapshots(&windows, &monitors)
    }

    fn restore(&mut self, saved: &[WindowSnapshot], policy: WindowRestorePolicy) -> RestoreReport {
        let _dpi_context = match ThreadDpiContext::per_monitor_v2() {
            Ok(context) => context,
            Err(error) => {
                let mut report = RestoreReport::default();
                skip_all(
                    &mut report,
                    saved,
                    format!("Per-Monitor-v2 DPI context unavailable: {error}"),
                );
                return report;
            }
        };
        restore_window_snapshots(&mut WindowsWindowIo::default(), saved, policy)
    }
}

struct ThreadDpiContext {
    previous: DPI_AWARENESS_CONTEXT,
}

impl ThreadDpiContext {
    fn per_monitor_v2() -> Result<Self, WindowError> {
        // SAFETY: This affects only the calling thread and the previous context is restored by Drop.
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.0.is_null() {
            Err(WindowError::Platform(
                "SetThreadDpiAwarenessContext(PMv2) failed".into(),
            ))
        } else {
            Ok(Self { previous })
        }
    }
}

impl Drop for ThreadDpiContext {
    fn drop(&mut self) {
        // SAFETY: previous is the context token returned by the successful setter in the same
        // thread scope. There are no awaits or thread transfers while this guard is alive.
        let _ = unsafe { SetThreadDpiAwarenessContext(self.previous) };
    }
}

#[derive(Default)]
struct WindowsWindowIo {
    current: Vec<LiveWindow>,
}

impl WindowRestoreIo for WindowsWindowIo {
    fn current_windows(&mut self) -> Result<Vec<LiveWindow>, WindowError> {
        self.current = enumerate_live_windows()?;
        Ok(self.current.clone())
    }

    fn current_monitors(&mut self) -> Result<Vec<LiveMonitor>, WindowError> {
        enumerate_live_monitors()
    }

    fn window_responsive(&mut self, current_index: usize) -> Result<bool, WindowError> {
        let live = self.current.get(current_index).ok_or_else(|| {
            WindowError::Platform("matched window disappeared before responsiveness check".into())
        })?;
        Ok(window_processes_messages(hwnd_from_hint(
            live.identity.hwnd_hint,
        )))
    }

    fn set_window_placement(
        &mut self,
        current_index: usize,
        normal_position: Rect,
        show_command: u32,
    ) -> Result<PlacementOutcome, WindowError> {
        valid_rect(normal_position)?;
        let live = self.current.get(current_index).ok_or_else(|| {
            WindowError::Platform("matched window disappeared before placement".into())
        })?;
        let hwnd = hwnd_from_hint(live.identity.hwnd_hint);
        let revalidated = enumerate_live_windows()?
            .into_iter()
            .find(|window| window.identity.hwnd_hint == live.identity.hwnd_hint)
            .ok_or_else(|| {
                WindowError::AccessDenied(
                    "matched HWND is no longer an eligible identified top-level window".into(),
                )
            })?;
        if !revalidated_window_identity_matches(&live.identity, &revalidated.identity) {
            return Err(WindowError::AccessDenied(
                "matched HWND no longer has the captured process/class identity".into(),
            ));
        }
        let safety_before = placement_safety_snapshot(hwnd);
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        // SAFETY: hwnd came from this enumeration and placement has the required structure size.
        unsafe { GetWindowPlacement(hwnd, &mut placement) }.map_err(|error| {
            WindowError::AccessDenied(format!("GetWindowPlacement failed: {error}"))
        })?;
        placement.rcNormalPosition = rect_to_win32(normal_position)?;
        placement.showCmd = show_command;
        placement.flags |= WPF_ASYNCWINDOWPLACEMENT;
        let expected_state = normalize_show_state(show_command);
        let mut placed = false;
        for _ in 0..PLACEMENT_ATTEMPTS {
            // SAFETY: The placement packet is initialized, keeps the current flags/min/max points,
            // and changes only the normal rectangle and uses the least-activating documented show
            // command for the requested state. No Z-order is supplied; focus/Z-order are verified
            // below.
            unsafe { SetWindowPlacement(hwnd, &placement) }.map_err(|error| {
                WindowError::AccessDenied(format!("SetWindowPlacement failed: {error}"))
            })?;
            placed = verify_queued_placement(hwnd, normal_position, expected_state);
            // Crossing to a monitor with a different scale makes the window resize itself while it
            // handles WM_DPICHANGED, just after the requested rectangle was applied. Waiting for
            // the window to finish exposes that; the placement sticks once it has the new scale.
            window_processes_messages(hwnd);
            placed = placed && has_placement(hwnd, normal_position, expected_state);
            if placed {
                break;
            }
        }
        if !placed {
            return Ok(PlacementOutcome::Indeterminate(
                "window did not keep the requested placement".into(),
            ));
        }
        let safety_after = placement_safety_snapshot(hwnd);
        if !placement_safety_is_acceptable(show_command, safety_before, safety_after) {
            return Ok(PlacementOutcome::Indeterminate(
                "placement changed foreground focus or window Z-order".into(),
            ));
        }
        Ok(PlacementOutcome::Verified)
    }

    fn revalidate_window_identity(
        &mut self,
        current_index: usize,
        expected: &WindowIdentity,
    ) -> Result<bool, WindowError> {
        let live = self.current.get(current_index).ok_or_else(|| {
            WindowError::Platform("matched window disappeared before final revalidation".into())
        })?;
        let actual = enumerate_live_windows()?
            .into_iter()
            .find(|window| window.identity.hwnd_hint == live.identity.hwnd_hint);
        Ok(actual
            .is_some_and(|window| revalidated_window_identity_matches(expected, &window.identity)))
    }
}

/// Sends a no-op message and reports whether the window answered within 100 ms. An answer also
/// means the window has finished handling everything a preceding placement triggered.
fn window_processes_messages(hwnd: HWND) -> bool {
    let mut message_result = 0usize;
    // SAFETY: WM_NULL has no payload. ABORTIFHUNG bounds the cross-thread call to 100 ms.
    let result = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            100,
            Some(&mut message_result),
        )
    };
    result.0 != 0
}

fn has_placement(hwnd: HWND, expected_position: Rect, expected_state: u32) -> bool {
    window_placement(hwnd).is_some_and(|placement| {
        win32_rect(placement.rcNormalPosition) == Some(expected_position)
            && normalize_show_state(placement.showCmd) == expected_state
    })
}

fn verify_queued_placement(hwnd: HWND, expected_position: Rect, expected_state: u32) -> bool {
    let deadline = Instant::now() + PLACEMENT_TIMEOUT;
    loop {
        if has_placement(hwnd, expected_position, expected_state) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn placement_safety_snapshot(hwnd: HWND) -> PlacementSafetySnapshot {
    PlacementSafetySnapshot {
        foreground_hwnd: hwnd_to_hint(unsafe { GetForegroundWindow() }),
        previous_hwnd: unsafe { GetWindow(hwnd, GW_HWNDPREV) }
            .map(hwnd_to_hint)
            .unwrap_or(0),
        next_hwnd: unsafe { GetWindow(hwnd, GW_HWNDNEXT) }
            .map(hwnd_to_hint)
            .unwrap_or(0),
    }
}

fn enumerate_live_windows() -> Result<Vec<LiveWindow>, WindowError> {
    let mut handles = Vec::<HWND>::new();
    // SAFETY: The callback runs synchronously and lparam points to handles for the call duration.
    unsafe {
        EnumWindows(
            Some(collect_window_handle),
            LPARAM((&mut handles as *mut Vec<HWND>) as isize),
        )
    }
    .map_err(|error| WindowError::Platform(format!("EnumWindows failed: {error}")))?;
    let current_process = unsafe { GetCurrentProcessId() };
    let shell = unsafe { GetShellWindow() };
    let desktop = unsafe { GetDesktopWindow() };
    let mut windows = Vec::new();
    for hwnd in handles {
        if let Some(window) = inspect_window(hwnd, current_process, shell, desktop) {
            windows.push(window);
        }
    }
    let mut identities: Vec<_> = windows
        .iter()
        .map(|window| window.identity.clone())
        .collect();
    assign_duplicate_ordinals(&mut identities);
    for (window, identity) in windows.iter_mut().zip(identities) {
        window.identity = identity;
    }
    Ok(windows)
}

unsafe extern "system" fn collect_window_handle(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: enumerate_live_windows passes a live Vec<HWND> pointer and EnumWindows is synchronous.
    let handles = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
    handles.push(hwnd);
    true.into()
}

fn inspect_window(
    hwnd: HWND,
    current_process: u32,
    shell: HWND,
    desktop: HWND,
) -> Option<LiveWindow> {
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    let cloaked = window_is_cloaked(hwnd);
    let tool_window =
        unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW.0 != 0;
    let owned = unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok();
    let class_name = window_class(hwnd)?;
    let mut process_id = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) };
    let current_process_window = process_id == current_process;
    let process = process_identity(process_id);
    let usable_process_identity = process.is_some();
    let executable_path = process
        .as_ref()
        .map(|(path, _)| path.as_str())
        .unwrap_or_default();
    let shell_or_system = is_shell_or_system_window(ShellWindowFacts {
        hwnd_hint: hwnd_to_hint(hwnd),
        shell_hwnd_hint: hwnd_to_hint(shell),
        desktop_hwnd_hint: hwnd_to_hint(desktop),
        process_id,
        executable_path,
        class_name: &class_name,
    });
    let facts = EligibilityFacts {
        visible,
        cloaked,
        tool_window,
        owned,
        shell_or_system,
        current_process: current_process_window,
        usable_process_identity,
    };
    if !is_window_eligible(facts) {
        return None;
    }
    let (executable_path, process_creation_hint) = process?;
    if executable_path
        .rsplit(['\\', '/'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("polterdesk.exe"))
    {
        return None;
    }
    let placement = window_placement(hwnd)?;
    let window_rect = get_window_rect(hwnd)?;
    let frame_rect = extended_frame_rect(hwnd).unwrap_or(window_rect);
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        return None;
    }
    let owning_monitor_bounds = monitor_bounds_from_window(hwnd)?;
    Some(LiveWindow {
        identity: WindowIdentity {
            hwnd_hint: hwnd_to_hint(hwnd),
            executable_path,
            class_name,
            title: window_title(hwnd),
            ordinal: 0,
            process_id,
            process_creation_hint,
        },
        window_rect,
        frame_rect,
        normal_position: win32_rect(placement.rcNormalPosition)?,
        owning_monitor_bounds,
        show_state: normalize_show_state(placement.showCmd),
        // Always false while the window is minimized or maximized.
        arranged: unsafe { IsWindowArranged(hwnd) }.as_bool(),
        dpi,
    })
}

fn monitor_bounds_from_window(hwnd: HWND) -> Option<Rect> {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if monitor.0.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return None;
    }
    win32_rect(info.rcMonitor)
}

fn window_is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: cloaked is the documented u32 output for DWMWA_CLOAKED.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    }
    .map(|_| cloaked != 0)
    .unwrap_or(true)
}

fn process_identity(process_id: u32) -> Option<(String, u64)> {
    if process_id == 0 || process_id == 4 {
        return None;
    }
    let handle =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }.ok()?;
    let result = (|| {
        let mut path = vec![0u16; 32_768];
        let mut length = path.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut length,
            )
        }
        .ok()?;
        path.truncate(length as usize);
        let executable = String::from_utf16(&path).ok()?;
        if executable.trim().is_empty() {
            return None;
        }
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) }
            .ok()?;
        let creation_hint =
            (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
        (creation_hint != 0).then_some((executable, creation_hint))
    })();
    let _ = unsafe { CloseHandle(handle) };
    result
}

fn window_class(hwnd: HWND) -> Option<String> {
    let mut buffer = vec![0u16; 256];
    let length = unsafe { GetClassNameW(hwnd, &mut buffer) };
    (length > 0).then(|| String::from_utf16_lossy(&buffer[..length as usize]))
}

fn window_title(hwnd: HWND) -> String {
    let mut buffer = vec![0u16; 32_768];
    let length = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

fn window_placement(hwnd: HWND) -> Option<WINDOWPLACEMENT> {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut placement) }
        .ok()
        .map(|_| placement)
}

fn get_window_rect(hwnd: HWND) -> Option<Rect> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    win32_rect(rect)
}

fn extended_frame_rect(hwnd: HWND) -> Option<Rect> {
    let mut rect = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    win32_rect(rect)
}

fn enumerate_live_monitors() -> Result<Vec<LiveMonitor>, WindowError> {
    let mut display = WindowsDisplayBackend::new();
    let capture = display
        .capture(false)
        .map_err(|error| WindowError::Platform(format!("display context query failed: {error}")))?;
    let mut monitors = Vec::with_capacity(capture.snapshot.entries.len());
    for entry in capture.snapshot.entries {
        let center = POINT {
            x: checked_i32(i64::from(entry.bounds.x) + i64::from(entry.bounds.width) / 2)?,
            y: checked_i32(i64::from(entry.bounds.y) + i64::from(entry.bounds.height) / 2)?,
        };
        let handle = unsafe { MonitorFromPoint(center, MONITOR_DEFAULTTONULL) };
        if handle.0.is_null() {
            return Err(WindowError::Platform(format!(
                "no HMONITOR for {}",
                entry.monitor.friendly_name
            )));
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !unsafe { GetMonitorInfoW(handle, &mut info) }.as_bool() {
            return Err(WindowError::Platform(format!(
                "GetMonitorInfoW failed for {}",
                entry.monitor.friendly_name
            )));
        }
        let bounds = win32_rect(info.rcMonitor).ok_or_else(|| {
            WindowError::InvalidGeometry("live monitor has invalid bounds".into())
        })?;
        if bounds != entry.bounds {
            return Err(WindowError::Platform(format!(
                "CCD/GDI monitor bounds disagree for {}",
                entry.monitor.friendly_name
            )));
        }
        let dpi = effective_dpi_for_bounds(bounds).map_err(|error| {
            WindowError::Platform(format!(
                "DPI probe failed for {}: {error}",
                entry.monitor.friendly_name
            ))
        })?;
        monitors.push(LiveMonitor {
            fingerprint: entry.monitor,
            bounds,
            work_area: win32_rect(info.rcWork).ok_or_else(|| {
                WindowError::InvalidGeometry("live monitor has invalid work area".into())
            })?,
            dpi,
        });
    }
    Ok(monitors)
}

fn effective_dpi_for_bounds(bounds: Rect) -> Result<u32, WindowError> {
    let x = checked_i32(i64::from(bounds.x) + i64::from(bounds.width) / 2)?;
    let y = checked_i32(i64::from(bounds.y) + i64::from(bounds.height) / 2)?;
    // SAFETY: STATIC is a built-in class. The 1x1 popup is never shown, cannot activate, has no
    // owner, and exists only long enough for the supported GetDpiForWindow query.
    let probe = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            x,
            y,
            1,
            1,
            None,
            None,
            None,
            None,
        )
    }
    .map_err(|error| WindowError::Platform(format!("CreateWindowExW failed: {error}")))?;
    let dpi = unsafe { GetDpiForWindow(probe) };
    let destroy_result = unsafe { DestroyWindow(probe) };
    if dpi == 0 {
        return Err(WindowError::Platform(
            "GetDpiForWindow returned zero for monitor probe".into(),
        ));
    }
    destroy_result
        .map_err(|error| WindowError::Platform(format!("DestroyWindow failed: {error}")))?;
    Ok(dpi)
}

fn win32_rect(rect: RECT) -> Option<Rect> {
    let width = rect.right.checked_sub(rect.left)?;
    let height = rect.bottom.checked_sub(rect.top)?;
    let converted = Rect {
        x: rect.left,
        y: rect.top,
        width,
        height,
    };
    (width > 0 && height > 0).then_some(converted)
}

fn rect_to_win32(rect: Rect) -> Result<RECT, WindowError> {
    valid_rect(rect)?;
    Ok(RECT {
        left: rect.x,
        top: rect.y,
        right: rect.x.checked_add(rect.width).ok_or_else(|| {
            WindowError::InvalidGeometry("normal placement right edge overflows".into())
        })?,
        bottom: rect.y.checked_add(rect.height).ok_or_else(|| {
            WindowError::InvalidGeometry("normal placement bottom edge overflows".into())
        })?,
    })
}

fn hwnd_to_hint(hwnd: HWND) -> u64 {
    hwnd.0 as usize as u64
}

fn hwnd_from_hint(hint: u64) -> HWND {
    HWND(hint as usize as *mut core::ffi::c_void)
}
