use polterdesk::layout::display::{DisplayBackend, DisplayCapture, DisplayError};
use polterdesk::layout::service::{
    spawn_layout_worker, Clock, LayoutCommand, LayoutEvent, LayoutOperation,
    LayoutOperationSuccess, LayoutWorker, ProfileRestoreAvailability,
};
use polterdesk::layout::windows::{WindowBackend, WindowError, WindowRestorePolicy};
use polterdesk::layout::{
    DisplayEntry, DisplaySnapshot, DpiOutcome, LayoutProfile, LayoutProfileStore,
    MonitorFingerprint, ProfileScope, Rect, RestoreReport, TopologyMutationProvenance,
    TopologyOutcome, WindowGeometry, WindowIdentity, WindowSnapshot,
};
use polterdesk::{
    app_state::{AppEvent, AppState},
    settings::Settings,
};
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempStore {
    root: PathBuf,
    path: PathBuf,
}

impl TempStore {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "polterdesk-layout-worker-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("create test store directory");
        let path = root.join("display-layouts.json");
        Self { root, path }
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Default)]
struct FakeDisplayState {
    calls: Vec<String>,
    call_threads: Vec<ThreadId>,
    captures: VecDeque<Result<DisplayCapture, DisplayError>>,
    current_monitors: VecDeque<Result<Vec<MonitorFingerprint>, DisplayError>>,
    restores: VecDeque<RestoreReport>,
    clock: Option<ManualClock>,
    capture_latency: Duration,
    monitor_latency: Duration,
    capture_count: usize,
    capture_block: Option<CaptureBlock>,
    monitor_count: usize,
    monitor_block: Option<CaptureBlock>,
}

#[derive(Clone)]
struct CaptureBlock {
    call_number: usize,
    started: mpsc::SyncSender<()>,
    released: Arc<(Mutex<bool>, Condvar)>,
}

impl CaptureBlock {
    fn wait(&self) {
        self.started.send(()).expect("signal blocked backend call");
        let (released, wake) = &*self.released;
        let mut released = released.lock().expect("backend release state");
        while !*released {
            released = wake.wait(released).expect("wait for backend release");
        }
    }
}

#[derive(Clone, Default)]
struct FakeDisplay(Arc<Mutex<FakeDisplayState>>);

impl DisplayBackend for FakeDisplay {
    fn capture(&mut self, experimental_dpi: bool) -> Result<DisplayCapture, DisplayError> {
        let mut state = self.0.lock().expect("fake display state");
        state.capture_count += 1;
        let capture_count = state.capture_count;
        state
            .calls
            .push(format!("display.capture:{experimental_dpi}"));
        state.call_threads.push(std::thread::current().id());
        let result = state
            .captures
            .pop_front()
            .unwrap_or_else(|| Err(DisplayError::Platform("unexpected capture".into())));
        let clock = state.clock.clone();
        let latency = state.capture_latency;
        let capture_block = state
            .capture_block
            .clone()
            .filter(|block| block.call_number == capture_count);
        drop(state);
        if let Some(block) = capture_block {
            block.wait();
        }
        if let Some(clock) = clock {
            clock.advance(latency);
        }
        result
    }

    fn current_monitors(&mut self) -> Result<Vec<MonitorFingerprint>, DisplayError> {
        let mut state = self.0.lock().expect("fake display state");
        state.monitor_count += 1;
        let monitor_count = state.monitor_count;
        state.calls.push("display.current_monitors".into());
        state.call_threads.push(std::thread::current().id());
        let result = state.current_monitors.pop_front().unwrap_or_else(|| {
            Err(DisplayError::Platform(
                "unexpected current monitor query".into(),
            ))
        });
        let clock = state.clock.clone();
        let latency = state.monitor_latency;
        let monitor_block = state
            .monitor_block
            .clone()
            .filter(|block| block.call_number == monitor_count);
        drop(state);
        if let Some(block) = monitor_block {
            block.wait();
        }
        if let Some(clock) = clock {
            clock.advance(latency);
        }
        result
    }

    fn restore(&mut self, _saved: &DisplaySnapshot, experimental_dpi: bool) -> RestoreReport {
        let mut state = self.0.lock().expect("fake display state");
        state
            .calls
            .push(format!("display.restore:{experimental_dpi}"));
        state.call_threads.push(std::thread::current().id());
        state.restores.pop_front().unwrap_or_else(|| RestoreReport {
            topology: TopologyOutcome::Failed("unexpected restore".into()),
            ..RestoreReport::default()
        })
    }
}

#[derive(Default)]
struct FakeWindowState {
    calls: Vec<String>,
    captures: VecDeque<Result<Vec<WindowSnapshot>, WindowError>>,
    restores: VecDeque<RestoreReport>,
}

#[derive(Clone, Default)]
struct FakeWindow(Arc<Mutex<FakeWindowState>>);

impl WindowBackend for FakeWindow {
    fn capture(&mut self) -> Result<Vec<WindowSnapshot>, WindowError> {
        let mut state = self.0.lock().expect("fake window state");
        state.calls.push("window.capture".into());
        state
            .captures
            .pop_front()
            .unwrap_or_else(|| Err(WindowError::Platform("unexpected capture".into())))
    }

    fn restore(&mut self, _saved: &[WindowSnapshot], policy: WindowRestorePolicy) -> RestoreReport {
        let mut state = self.0.lock().expect("fake window state");
        state.calls.push(format!(
            "window.restore:{}",
            policy.allow_activating_maximize
        ));
        state.restores.pop_front().unwrap_or_default()
    }
}

#[derive(Clone, Default)]
struct ManualClock {
    now_millis: Arc<AtomicU64>,
    sleeps: Arc<Mutex<Vec<Duration>>>,
}

impl ManualClock {
    fn advance(&self, duration: Duration) {
        self.now_millis.fetch_add(
            u64::try_from(duration.as_millis()).expect("test duration fits u64"),
            Ordering::SeqCst,
        );
    }
}

impl Clock for ManualClock {
    fn monotonic(&self) -> Duration {
        Duration::from_millis(self.now_millis.load(Ordering::SeqCst))
    }

    fn unix_millis(&self) -> u64 {
        1_700_000_000_000 + self.now_millis.load(Ordering::SeqCst)
    }

    fn sleep(&self, duration: Duration) {
        self.sleeps.lock().expect("sleep log").push(duration);
        self.advance(duration);
    }
}

#[derive(Clone)]
struct AdvancingClock {
    started: Instant,
    offset_millis: Arc<AtomicU64>,
}

impl Default for AdvancingClock {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            offset_millis: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl AdvancingClock {
    fn advance(&self, duration: Duration) {
        self.offset_millis.fetch_add(
            u64::try_from(duration.as_millis()).expect("test duration fits u64"),
            Ordering::SeqCst,
        );
    }
}

impl Clock for AdvancingClock {
    fn monotonic(&self) -> Duration {
        self.started.elapsed().saturating_add(Duration::from_millis(
            self.offset_millis.load(Ordering::SeqCst),
        ))
    }

    fn unix_millis(&self) -> u64 {
        1_700_000_000_000_u64
            .saturating_add(u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX))
            .saturating_add(self.offset_millis.load(Ordering::SeqCst))
    }

    fn sleep(&self, duration: Duration) {
        self.advance(duration);
    }
}

fn monitor(serial: &str) -> MonitorFingerprint {
    MonitorFingerprint {
        edid_manufacturer: "DEL".into(),
        edid_product: 1,
        edid_serial_text: serial.into(),
        edid_serial_number: 0,
        edid_hash: format!("hash-{serial}"),
        friendly_name: format!("Monitor {serial}"),
    }
}

fn entry(serial: &str, x: i32, primary: bool) -> DisplayEntry {
    DisplayEntry {
        monitor: monitor(serial),
        capture_source_key: None,
        bounds: Rect {
            x,
            y: 0,
            width: 1920,
            height: 1080,
        },
        is_primary: primary,
        mode_width: 1920,
        mode_height: 1080,
        orientation: 1,
        refresh_rate_millihz: 60_000,
        scaling: 1,
        dpi_relative_step: None,
    }
}

fn topology(entries: Vec<DisplayEntry>) -> DisplaySnapshot {
    DisplaySnapshot { entries }
}

fn window(serial: &str) -> WindowSnapshot {
    WindowSnapshot {
        identity: WindowIdentity {
            executable_path: r"C:\Apps\editor.exe".into(),
            class_name: "Editor".into(),
            title: "notes".into(),
            ..WindowIdentity::default()
        },
        geometry: WindowGeometry {
            x: 10,
            y: 20,
            width: 800,
            height: 600,
            show_state: 1,
            dpi: 96,
            exact: None,
        },
        monitor: monitor(serial),
    }
}

fn profile(id: &str, scope: ProfileScope, displays: DisplaySnapshot) -> LayoutProfile {
    LayoutProfile {
        id: id.into(),
        name: format!("Profile {id}"),
        scope,
        captured_at: 1,
        display_snapshot: scope.includes_displays().then_some(displays),
        window_snapshots: if scope.includes_windows() {
            vec![window("A")]
        } else {
            Vec::new()
        },
    }
}

fn successful_display_restore() -> RestoreReport {
    RestoreReport {
        topology: TopologyOutcome::Applied,
        topology_mutation: TopologyMutationProvenance::AttemptedOrUnknown,
        dpi: DpiOutcome::Applied,
        ..RestoreReport::default()
    }
}

fn failed_after_apply_display_restore() -> RestoreReport {
    RestoreReport {
        topology: TopologyOutcome::Failed(
            "verification mismatch; rollback verification failed".into(),
        ),
        topology_mutation: TopologyMutationProvenance::AttemptedOrUnknown,
        ..RestoreReport::default()
    }
}

fn event_log() -> (
    Arc<Mutex<Vec<LayoutEvent>>>,
    impl Fn(LayoutEvent) + Send + 'static,
) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let output = events.clone();
    (events, move |event| {
        output.lock().expect("events").push(event)
    })
}

fn recv_layout_event(
    receiver: &mpsc::Receiver<LayoutEvent>,
    mut predicate: impl FnMut(&LayoutEvent) -> bool,
) -> LayoutEvent {
    loop {
        let event = receiver
            .recv_timeout(Duration::from_secs(3))
            .expect("receive expected layout event");
        if predicate(&event) {
            return event;
        }
    }
}

#[test]
fn layout_service_create_and_update_capture_only_the_profile_scope() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let windows = FakeWindow::default();
    let clock = ManualClock::default();
    let (events, emit) = event_log();
    let display_snapshot = topology(vec![entry("A", 0, true)]);

    display
        .0
        .lock()
        .unwrap()
        .captures
        .push_back(Ok(DisplayCapture {
            snapshot: display_snapshot.clone(),
            warnings: vec!["DPI unavailable".into()],
        }));
    windows
        .0
        .lock()
        .unwrap()
        .captures
        .push_back(Ok(vec![window("A")]));

    let mut store = LayoutProfileStore::default();
    store.profiles.push(profile(
        "windows",
        ProfileScope::WindowsOnly,
        display_snapshot,
    ));
    store.save_to(&temp.path).unwrap();
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        windows.clone(),
        clock,
        emit,
    );

    worker.handle_command(LayoutCommand::CreateProfile {
        name: "Displays".into(),
        scope: ProfileScope::DisplaysOnly,
        experimental_dpi: true,
    });
    worker.handle_command(LayoutCommand::UpdateProfile {
        profile_id: "windows".into(),
        experimental_dpi: true,
    });

    assert_eq!(
        display.0.lock().unwrap().calls,
        vec![
            "display.capture:true",
            "display.current_monitors",
            "display.current_monitors"
        ]
    );
    assert_eq!(windows.0.lock().unwrap().calls, vec!["window.capture"]);
    let saved = LayoutProfileStore::load_from(&temp.path).unwrap();
    let displays = saved
        .profiles
        .iter()
        .find(|candidate| candidate.name == "Displays")
        .unwrap();
    assert!(displays.display_snapshot.is_some());
    assert!(displays.window_snapshots.is_empty());
    let windows_only = saved
        .profiles
        .iter()
        .find(|candidate| candidate.id == "windows")
        .unwrap();
    assert!(windows_only.display_snapshot.is_none());
    assert_eq!(windows_only.window_snapshots.len(), 1);
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        LayoutEvent::OperationFinished {
            result: Ok(LayoutOperationSuccess::ProfileCreated { warnings, .. }),
            ..
        } if warnings == &["DPI unavailable"]
    )));
}

#[test]
fn layout_service_keeps_several_layouts_and_renames_only_the_chosen_one() {
    let temp = TempStore::new();
    let windows = FakeWindow::default();
    for serial in ["A", "B"] {
        windows
            .0
            .lock()
            .unwrap()
            .captures
            .push_back(Ok(vec![window(serial)]));
    }
    let (events, emit) = event_log();
    let mut store = LayoutProfileStore::default();
    store.profiles.push(profile(
        "desk",
        ProfileScope::DisplaysAndWindows,
        topology(vec![entry("A", 0, true)]),
    ));
    store.armed_profile_id = Some("desk".into());
    let mut worker = LayoutWorker::new(
        store.clone(),
        temp.path.clone(),
        FakeDisplay::default(),
        windows,
        ManualClock::default(),
        emit,
    );
    for name in ["Work", "Games"] {
        worker.handle_command(LayoutCommand::CreateProfile {
            name: name.into(),
            scope: ProfileScope::WindowsOnly,
            experimental_dpi: false,
        });
    }
    let before = LayoutProfileStore::load_from(&temp.path).unwrap();
    assert_eq!(before.profiles.len(), 3);

    worker.handle_command(LayoutCommand::RenameProfile {
        profile_id: "desk".into(),
        name: "  Home desk ".into(),
    });

    let mut expected = before;
    expected.profiles[0].name = "Home desk".into();
    let saved = LayoutProfileStore::load_from(&temp.path).unwrap();
    assert_eq!(saved, expected, "only the name may change");
    assert_eq!(saved.armed_profile_id.as_deref(), Some("desk"));

    for (profile_id, name) in [("desk", " "), ("missing", "Name")] {
        worker.handle_command(LayoutCommand::RenameProfile {
            profile_id: profile_id.into(),
            name: name.into(),
        });
    }
    assert_eq!(LayoutProfileStore::load_from(&temp.path).unwrap(), expected);
    let failures = events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| {
            matches!(
                event,
                LayoutEvent::OperationFinished {
                    operation: LayoutOperation::RenameProfile { .. },
                    result: Err(_),
                }
            )
        })
        .count();
    assert_eq!(failures, 2);
}

#[test]
fn layout_service_rejects_arming_window_only_and_survives_command_errors() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let windows = FakeWindow::default();
    let (events, emit) = event_log();
    let mut store = LayoutProfileStore::default();
    store.profiles.push(profile(
        "windows",
        ProfileScope::WindowsOnly,
        topology(vec![entry("A", 0, true)]),
    ));
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display,
        windows,
        ManualClock::default(),
        emit,
    );

    worker.handle_command(LayoutCommand::ArmProfile {
        profile_id: Some("windows".into()),
    });
    worker.handle_command(LayoutCommand::DeleteProfile {
        profile_id: "missing".into(),
    });
    worker.handle_command(LayoutCommand::RefreshProfiles);

    let events = events.lock().unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        LayoutEvent::OperationFinished {
            operation: LayoutOperation::ArmProfile { .. },
            result: Err(failure),
        } if failure.message.contains("window-only")
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        LayoutEvent::OperationFinished {
            operation: LayoutOperation::DeleteProfile { .. },
            result: Err(failure),
        } if failure.message.contains("not found")
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        LayoutEvent::OperationFinished {
            operation: LayoutOperation::RefreshProfiles,
            result: Ok(LayoutOperationSuccess::ProfilesRefreshed),
        }
    )));
}

#[test]
fn layout_service_manual_restore_requires_exact_set_and_settles_before_windows() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let windows = FakeWindow::default();
    let clock = ManualClock::default();
    let (events, emit) = event_log();
    let saved = topology(vec![entry("A", 0, true)]);

    {
        let mut state = display.0.lock().unwrap();
        state.current_monitors.push_back(Ok(vec![monitor("A")]));
        state.restores.push_back(successful_display_restore());
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
        ]);
    }
    windows.0.lock().unwrap().restores.push_back(RestoreReport {
        restored_windows: 1,
        warnings: vec!["one elevated window skipped".into()],
        ..RestoreReport::default()
    });
    let mut store = LayoutProfileStore::default();
    store
        .profiles
        .push(profile("combined", ProfileScope::DisplaysAndWindows, saved));
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        windows.clone(),
        clock.clone(),
        emit,
    );

    worker.handle_command(LayoutCommand::RestoreProfile {
        profile_id: "combined".into(),
        experimental_dpi: true,
        restore_maximized_windows: false,
    });

    assert_eq!(
        display.0.lock().unwrap().calls,
        vec![
            "display.current_monitors",
            "display.restore:true",
            "display.capture:false",
            "display.capture:false",
        ]
    );
    assert_eq!(
        windows.0.lock().unwrap().calls,
        vec!["window.restore:false"]
    );
    assert_eq!(
        *clock.sleeps.lock().unwrap(),
        vec![Duration::from_millis(500)]
    );
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        LayoutEvent::OperationFinished {
            result: Ok(LayoutOperationSuccess::RestoreCompleted { report }),
            ..
        } if report.topology == TopologyOutcome::Applied
            && report.dpi == DpiOutcome::Applied
            && report.restored_windows == 1
            && report.warnings == ["one elevated window skipped"]
    )));
}

#[test]
fn layout_service_maximized_window_policy_flows_to_manual_and_automatic_restore() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let windows = FakeWindow::default();
    let clock = ManualClock::default();
    let (_events, emit) = event_log();
    let saved = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);
    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced,
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend((0..3).map(|_| Ok(vec![monitor("A")])));
        state.restores.push_back(successful_display_restore());
    }
    windows
        .0
        .lock()
        .unwrap()
        .restores
        .extend([RestoreReport::default(), RestoreReport::default()]);
    let mut store = LayoutProfileStore {
        armed_profile_id: Some("combined".into()),
        ..Default::default()
    };
    store.profiles.extend([
        profile("combined", ProfileScope::DisplaysAndWindows, saved.clone()),
        profile("windows", ProfileScope::WindowsOnly, saved),
    ]);
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display,
        windows.clone(),
        clock.clone(),
        emit,
    );

    worker.handle_command(LayoutCommand::SetRestoreMaximizedWindows { enabled: true });
    worker.handle_command(LayoutCommand::TopologyChanged);
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();
    clock.advance(Duration::from_millis(500));
    worker.poll_automatic();
    worker.handle_command(LayoutCommand::RestoreProfile {
        profile_id: "windows".into(),
        experimental_dpi: false,
        restore_maximized_windows: false,
    });

    assert_eq!(
        windows.0.lock().unwrap().calls,
        vec!["window.restore:true", "window.restore:false"]
    );
}

#[test]
fn layout_service_manual_missing_or_extra_monitors_is_a_safe_non_apply_report() {
    for current in [
        vec![monitor("A")],
        vec![monitor("A"), monitor("B"), monitor("C")],
    ] {
        let temp = TempStore::new();
        let display = FakeDisplay::default();
        let windows = FakeWindow::default();
        let (events, emit) = event_log();
        let saved = topology(vec![entry("A", 0, true), entry("B", 1920, false)]);
        display
            .0
            .lock()
            .unwrap()
            .current_monitors
            .push_back(Ok(current));
        let mut store = LayoutProfileStore::default();
        store
            .profiles
            .push(profile("display", ProfileScope::DisplaysOnly, saved));
        let mut worker = LayoutWorker::new(
            store,
            temp.path.clone(),
            display.clone(),
            windows.clone(),
            ManualClock::default(),
            emit,
        );

        worker.handle_command(LayoutCommand::RestoreProfile {
            profile_id: "display".into(),
            experimental_dpi: false,
            restore_maximized_windows: false,
        });

        assert_eq!(
            display.0.lock().unwrap().calls,
            vec!["display.current_monitors"]
        );
        assert!(windows.0.lock().unwrap().calls.is_empty());
        assert!(events.lock().unwrap().iter().any(|event| matches!(
            event,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::RestoreCompleted { report }),
                ..
            } if matches!(report.topology, TopologyOutcome::Skipped(_))
        )));
    }
}

#[test]
fn layout_service_auto_restore_uses_fake_clock_debounce_stability_and_self_suppression() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let windows = FakeWindow::default();
    let clock = ManualClock::default();
    let (events, emit) = event_log();
    let saved = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);
    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced,
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
            // Reads caused by the expected self-generated display event.
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend((0..5).map(|_| Ok(vec![monitor("A")])));
        state.restores.push_back(successful_display_restore());
    }
    let mut store = LayoutProfileStore {
        armed_profile_id: Some("armed".into()),
        ..Default::default()
    };
    store
        .profiles
        .push(profile("armed", ProfileScope::DisplaysOnly, saved));
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        windows,
        clock.clone(),
        emit,
    );

    worker.handle_command(LayoutCommand::TopologyChanged);
    worker.poll_automatic();
    assert!(display.0.lock().unwrap().calls.is_empty());
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();
    clock.advance(Duration::from_millis(499));
    worker.poll_automatic();
    assert_eq!(
        display.0.lock().unwrap().calls,
        vec!["display.capture:false", "display.current_monitors"]
    );
    clock.advance(Duration::from_millis(1));
    worker.poll_automatic();
    assert_eq!(
        display
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.starts_with("display.restore"))
            .count(),
        1
    );

    worker.handle_command(LayoutCommand::TopologyChanged);
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();
    clock.advance(Duration::from_millis(500));
    worker.poll_automatic();
    assert_eq!(
        display
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.starts_with("display.restore"))
            .count(),
        1
    );
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        LayoutEvent::OperationFinished {
            operation: LayoutOperation::RestoreProfile { automatic: true, .. },
            result: Ok(LayoutOperationSuccess::NotRepeated { reason }),
        } if reason.contains("self-generated")
    )));
}

#[test]
fn layout_service_auto_restore_returns_windows_after_windows_reconnects_the_displays() {
    for (scope, expected_window_restores) in [
        (ProfileScope::DisplaysAndWindows, 1),
        (ProfileScope::DisplaysOnly, 0),
    ] {
        let temp = TempStore::new();
        let display = FakeDisplay::default();
        let windows = FakeWindow::default();
        let clock = ManualClock::default();
        let (_events, emit) = event_log();
        let saved = topology(vec![entry("A", 0, true), entry("B", 1920, false)]);
        let undocked = topology(vec![entry("A", 0, true)]);
        {
            let mut state = display.0.lock().unwrap();
            let captures = [&undocked, &undocked, &saved, &saved, &saved, &saved];
            state.captures.extend(captures.map(|snapshot| {
                Ok(DisplayCapture {
                    snapshot: snapshot.clone(),
                    warnings: Vec::new(),
                })
            }));
            state
                .current_monitors
                .extend((0..2).map(|_| Ok(vec![monitor("A")])));
            state
                .current_monitors
                .extend((0..3).map(|_| Ok(vec![monitor("A"), monitor("B")])));
            state.restores.push_back(RestoreReport {
                topology: TopologyOutcome::AlreadyMatching,
                ..RestoreReport::default()
            });
        }
        let mut store = LayoutProfileStore {
            armed_profile_id: Some("armed".into()),
            ..Default::default()
        };
        store.profiles.push(profile("armed", scope, saved));
        let mut worker = LayoutWorker::new(
            store,
            temp.path.clone(),
            display,
            windows.clone(),
            clock.clone(),
            emit,
        );

        for _ in 0..2 {
            worker.handle_command(LayoutCommand::TopologyChanged);
            clock.advance(Duration::from_millis(1500));
            worker.poll_automatic();
            clock.advance(Duration::from_millis(500));
            worker.poll_automatic();
        }

        assert_eq!(
            windows.0.lock().unwrap().calls.len(),
            expected_window_restores,
            "{scope:?}"
        );
    }
}

#[test]
fn layout_service_stability_interval_starts_after_slow_topology_reads_finish() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let clock = ManualClock::default();
    let (_events, emit) = event_log();
    let saved = topology(vec![entry("A", 0, true)]);
    {
        let mut state = display.0.lock().unwrap();
        state.clock = Some(clock.clone());
        state.capture_latency = Duration::from_millis(250);
        state.monitor_latency = Duration::from_millis(250);
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend([Ok(vec![monitor("A")]), Ok(vec![monitor("A")])]);
    }
    let mut store = LayoutProfileStore::default();
    store
        .profiles
        .push(profile("display", ProfileScope::DisplaysOnly, saved));
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        FakeWindow::default(),
        clock.clone(),
        emit,
    );

    worker.handle_command(LayoutCommand::TopologyChanged);
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();
    assert_eq!(
        display.0.lock().unwrap().calls,
        vec!["display.capture:false", "display.current_monitors"]
    );

    // Both reads consumed 500 ms. The stability delay must begin now, not at the
    // timestamp captured before those reads started.
    worker.poll_automatic();
    assert_eq!(
        display.0.lock().unwrap().calls,
        vec!["display.capture:false", "display.current_monitors"]
    );

    clock.advance(Duration::from_millis(500));
    worker.poll_automatic();
    assert_eq!(display.0.lock().unwrap().calls.len(), 4);
}

#[test]
fn layout_service_capture_errors_are_structured_and_the_worker_keeps_serving() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let (events, emit) = event_log();
    display
        .0
        .lock()
        .unwrap()
        .captures
        .push_back(Err(DisplayError::Platform("CCD unavailable".into())));
    let mut worker = LayoutWorker::new(
        LayoutProfileStore::default(),
        temp.path.clone(),
        display,
        FakeWindow::default(),
        ManualClock::default(),
        emit,
    );

    worker.handle_command(LayoutCommand::CreateProfile {
        name: "Broken".into(),
        scope: ProfileScope::DisplaysOnly,
        experimental_dpi: false,
    });
    worker.handle_command(LayoutCommand::RefreshProfiles);

    let events = events.lock().unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        LayoutEvent::OperationFinished {
            operation: LayoutOperation::CreateProfile,
            result: Err(failure),
        } if failure.message.contains("CCD unavailable")
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        LayoutEvent::OperationFinished {
            operation: LayoutOperation::RefreshProfiles,
            result: Ok(LayoutOperationSuccess::ProfilesRefreshed),
        }
    )));
}

#[test]
fn layout_service_unavailable_store_rejects_mutations_without_touching_backends() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let windows = FakeWindow::default();
    let (events, emit) = event_log();
    let original = br#"{"schema_version":999,"profiles":[]}"#;
    fs::write(&temp.path, original).unwrap();
    let mut worker = LayoutWorker::new(
        LayoutProfileStore::default(),
        temp.path.clone(),
        display.clone(),
        windows.clone(),
        ManualClock::default(),
        emit,
    )
    .with_unavailable_persistence("unsupported layout store schema version 999");

    worker.handle_command(LayoutCommand::CreateProfile {
        name: "Must not overwrite".into(),
        scope: ProfileScope::DisplaysAndWindows,
        experimental_dpi: true,
    });
    worker.handle_command(LayoutCommand::RefreshProfiles);

    assert_eq!(fs::read(&temp.path).unwrap(), original);
    assert!(display.0.lock().unwrap().calls.is_empty());
    assert!(windows.0.lock().unwrap().calls.is_empty());
    let events = events.lock().unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        LayoutEvent::OperationFinished {
            operation: LayoutOperation::CreateProfile,
            result: Err(failure),
        } if failure.message.contains("left unchanged")
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        LayoutEvent::OperationFinished {
            operation: LayoutOperation::RefreshProfiles,
            result: Ok(LayoutOperationSuccess::ProfilesRefreshed),
        }
    )));
}

#[test]
fn layout_service_noop_arm_does_not_bypass_once_per_topology_attempt() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let clock = ManualClock::default();
    let (_events, emit) = event_log();
    let saved = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);
    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced,
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend((0..5).map(|_| Ok(vec![monitor("A")])));
        state.restores.extend([
            RestoreReport {
                topology: TopologyOutcome::Failed("driver rejected apply".into()),
                ..RestoreReport::default()
            },
            successful_display_restore(),
        ]);
    }
    let mut store = LayoutProfileStore {
        armed_profile_id: Some("armed".into()),
        ..Default::default()
    };
    store
        .profiles
        .push(profile("armed", ProfileScope::DisplaysOnly, saved));
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        FakeWindow::default(),
        clock.clone(),
        emit,
    );

    for cycle in 0..2 {
        worker.handle_command(LayoutCommand::TopologyChanged);
        clock.advance(Duration::from_millis(1500));
        worker.poll_automatic();
        clock.advance(Duration::from_millis(500));
        worker.poll_automatic();
        if cycle == 0 {
            worker.handle_command(LayoutCommand::ArmProfile {
                profile_id: Some("armed".into()),
            });
        }
    }

    assert_eq!(
        display
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.starts_with("display.restore"))
            .count(),
        1
    );
}

#[test]
fn layout_service_spawned_worker_is_the_backend_owner_and_shuts_down_cleanly() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    display
        .0
        .lock()
        .unwrap()
        .captures
        .push_back(Ok(DisplayCapture {
            snapshot: topology(vec![entry("A", 0, true)]),
            warnings: Vec::new(),
        }));
    let (event_tx, event_rx) = mpsc::channel();
    let worker = LayoutWorker::new(
        LayoutProfileStore::default(),
        temp.path.clone(),
        display.clone(),
        FakeWindow::default(),
        ManualClock::default(),
        move |event| {
            let _ = event_tx.send(event);
        },
    );
    let caller_thread = std::thread::current().id();
    let service = spawn_layout_worker(worker).expect("spawn layout worker");

    service
        .send(LayoutCommand::CreateProfile {
            name: "Threaded".into(),
            scope: ProfileScope::DisplaysOnly,
            experimental_dpi: false,
        })
        .unwrap();
    loop {
        if matches!(
            event_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::CreateProfile,
                ..
            }
        ) {
            break;
        }
    }
    service.shutdown_and_join().expect("shutdown layout worker");

    let backend_threads = &display.0.lock().unwrap().call_threads;
    assert!(!backend_threads.is_empty());
    assert!(backend_threads
        .iter()
        .all(|thread| *thread != caller_thread));
}

#[test]
fn layout_service_queued_controls_cancel_a_blocked_automatic_restore() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let windows = FakeWindow::default();
    let clock = ManualClock::default();
    let saved = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);
    let (capture_started_tx, capture_started_rx) = mpsc::sync_channel(1);
    let capture_released = Arc::new((Mutex::new(false), Condvar::new()));

    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced,
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend((0..4).map(|_| Ok(vec![monitor("A")])));
        state.restores.push_back(successful_display_restore());
        state.capture_block = Some(CaptureBlock {
            call_number: 2,
            started: capture_started_tx,
            released: capture_released.clone(),
        });
    }
    windows.0.lock().unwrap().restores.push_back(RestoreReport {
        restored_windows: 1,
        ..RestoreReport::default()
    });

    let mut store = LayoutProfileStore {
        armed_profile_id: Some("combined".into()),
        ..LayoutProfileStore::default()
    };
    store
        .profiles
        .push(profile("combined", ProfileScope::DisplaysAndWindows, saved));
    let (events, emit) = event_log();
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        windows.clone(),
        clock.clone(),
        emit,
    )
    .with_automatic_experimental_dpi(true)
    .with_automatic_restore_maximized_windows(true);

    worker.handle_command(LayoutCommand::TopologyChanged);
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();
    clock.advance(Duration::from_millis(500));

    let service = spawn_layout_worker(worker).expect("spawn layout worker");
    capture_started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("second automatic capture should block");

    let commands = service.command_sender();
    let generation_before = commands.topology_generation();
    commands.send(LayoutCommand::TopologyChanged).unwrap();
    assert_eq!(
        commands.topology_generation(),
        generation_before + 1,
        "topology generation must advance while the worker is still blocked"
    );
    commands
        .send(LayoutCommand::ArmProfile { profile_id: None })
        .unwrap();
    commands
        .send(LayoutCommand::SetRestoreMaximizedWindows { enabled: false })
        .unwrap();
    commands
        .send(LayoutCommand::SetExperimentalDpi { enabled: false })
        .unwrap();
    commands.send(LayoutCommand::Shutdown).unwrap();
    assert_eq!(
        commands.topology_generation(),
        generation_before + 1,
        "non-topology commands must not advance topology generation"
    );

    {
        let (released, wake) = &*capture_released;
        *released.lock().expect("capture release state") = true;
        wake.notify_all();
    }
    service.shutdown_and_join().expect("shutdown layout worker");

    assert!(
        display
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|call| !call.starts_with("display.restore")),
        "queued controls must prevent a stale display restore"
    );
    assert!(
        windows
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|call| !call.starts_with("window.restore")),
        "queued controls must prevent a stale window restore"
    );
    let finished_operations: Vec<_> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            LayoutEvent::OperationFinished { operation, .. } => Some(operation.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        finished_operations,
        vec![
            LayoutOperation::TopologyChanged,
            LayoutOperation::TopologyChanged,
            LayoutOperation::ArmProfile { profile_id: None },
            LayoutOperation::SetRestoreMaximizedWindows { enabled: false },
            LayoutOperation::SetExperimentalDpi { enabled: false },
            LayoutOperation::Shutdown,
        ],
        "the cancellation checkpoint must preserve queued-command FIFO order"
    );
}

#[test]
fn layout_service_newer_manual_restore_suppression_survives_stale_automatic_cancellation() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let clock = AdvancingClock::default();
    let saved_a = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);
    let mut saved_b = saved_a.clone();
    saved_b.entries[0].refresh_rate_millihz = 75_000;
    let (monitor_started_tx, monitor_started_rx) = mpsc::sync_channel(1);
    let monitor_released = Arc::new((Mutex::new(false), Condvar::new()));

    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced,
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_b.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_b.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_b.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_b.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_a.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_a.clone(),
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend((0..8).map(|_| Ok(vec![monitor("A")])));
        state
            .restores
            .extend([successful_display_restore(), successful_display_restore()]);
        state.monitor_block = Some(CaptureBlock {
            call_number: 4,
            started: monitor_started_tx,
            released: monitor_released.clone(),
        });
    }

    let mut store = LayoutProfileStore {
        armed_profile_id: Some("a".into()),
        ..LayoutProfileStore::default()
    };
    store
        .profiles
        .push(profile("a", ProfileScope::DisplaysOnly, saved_a));
    store
        .profiles
        .push(profile("b", ProfileScope::DisplaysOnly, saved_b.clone()));
    let (event_tx, event_rx) = mpsc::channel();
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        FakeWindow::default(),
        clock.clone(),
        move |event| {
            let _ = event_tx.send(event);
        },
    );

    worker.handle_command(LayoutCommand::TopologyChanged);
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();
    clock.advance(Duration::from_millis(500));
    while event_rx.try_recv().is_ok() {}

    let service = spawn_layout_worker(worker).expect("spawn layout worker");
    monitor_started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("stale automatic exact-set read should block");
    service
        .send(LayoutCommand::RestoreProfile {
            profile_id: "b".into(),
            experimental_dpi: false,
            restore_maximized_windows: false,
        })
        .unwrap();
    {
        let (released, wake) = &*monitor_released;
        *released.lock().expect("monitor release state") = true;
        wake.notify_all();
    }

    let manual_result = recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: false,
                },
                ..
            } if profile_id == "b"
        )
    });
    assert!(
        matches!(
            &manual_result,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::RestoreCompleted { report }),
                ..
            } if matches!(report.topology, TopologyOutcome::Applied) && report.warnings.is_empty()
        ),
        "manual B restore must apply before cancellation, got {manual_result:?}"
    );
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: true,
                },
                ..
            } if profile_id == "a"
        )
    });

    service.send(LayoutCommand::TopologyChanged).unwrap();
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::TopologyChanged,
                ..
            }
        )
    });
    clock.advance(Duration::from_millis(1500));
    service
        .send(LayoutCommand::SetExperimentalDpi { enabled: false })
        .unwrap();

    let self_event_result = recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: true,
                },
                ..
            } if profile_id == "a"
        )
    });
    assert!(
        matches!(
            &self_event_result,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::NotRepeated { reason }),
                ..
            } if reason.contains("suppressed self-generated")
        ),
        "expected B self-event suppression, got {self_event_result:?}"
    );
    service.shutdown_and_join().expect("shutdown layout worker");

    assert_eq!(
        display
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.starts_with("display.restore"))
            .count(),
        1,
        "the manual B restore must not be undone by stale automatic A"
    );
}

#[test]
fn layout_service_policy_cancellation_republishes_restore_availability() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let clock = AdvancingClock::default();
    let saved = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);
    let (monitor_started_tx, monitor_started_rx) = mpsc::sync_channel(1);
    let monitor_released = Arc::new((Mutex::new(false), Condvar::new()));

    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced,
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend((0..4).map(|_| Ok(vec![monitor("A")])));
        state.monitor_block = Some(CaptureBlock {
            call_number: 4,
            started: monitor_started_tx,
            released: monitor_released.clone(),
        });
    }

    let mut store = LayoutProfileStore {
        armed_profile_id: Some("a".into()),
        ..LayoutProfileStore::default()
    };
    store
        .profiles
        .push(profile("a", ProfileScope::DisplaysOnly, saved));
    let (event_tx, event_rx) = mpsc::channel();
    let worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        FakeWindow::default(),
        clock.clone(),
        move |event| {
            let _ = event_tx.send(event);
        },
    );
    let service = spawn_layout_worker(worker).expect("spawn layout worker");

    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles[0].restore_availability == ProfileRestoreAvailability::Ready
        )
    });
    service.send(LayoutCommand::TopologyChanged).unwrap();
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if matches!(
                    profiles[0].restore_availability,
                    ProfileRestoreAvailability::Unavailable { .. }
                )
        )
    });
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::TopologyChanged,
                ..
            }
        )
    });

    clock.advance(Duration::from_millis(1500));
    service
        .send(LayoutCommand::SetExperimentalDpi { enabled: true })
        .unwrap();
    monitor_started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("automatic exact-set read should block");
    service
        .send(LayoutCommand::SetExperimentalDpi { enabled: false })
        .unwrap();
    {
        let (released, wake) = &*monitor_released;
        *released.lock().expect("monitor release state") = true;
        wake.notify_all();
    }

    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::SetExperimentalDpi { enabled: false },
                ..
            }
        )
    });
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: true,
                },
                ..
            } if profile_id == "a"
        )
    });
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles[0].restore_availability == ProfileRestoreAvailability::Ready
        )
    });
    service.shutdown_and_join().expect("shutdown layout worker");

    assert!(
        display
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|call| !call.starts_with("display.restore")),
        "policy cancellation must stop stale automatic display mutation"
    );
}

#[test]
fn layout_service_window_only_restore_cancellation_republishes_restore_availability() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let windows = FakeWindow::default();
    let clock = AdvancingClock::default();
    let saved = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);
    let (monitor_started_tx, monitor_started_rx) = mpsc::sync_channel(1);
    let monitor_released = Arc::new((Mutex::new(false), Condvar::new()));

    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced,
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend((0..4).map(|_| Ok(vec![monitor("A")])));
        state.monitor_block = Some(CaptureBlock {
            call_number: 4,
            started: monitor_started_tx,
            released: monitor_released.clone(),
        });
    }
    windows.0.lock().unwrap().restores.push_back(RestoreReport {
        restored_windows: 1,
        ..RestoreReport::default()
    });

    let mut store = LayoutProfileStore {
        armed_profile_id: Some("a".into()),
        ..LayoutProfileStore::default()
    };
    store
        .profiles
        .push(profile("a", ProfileScope::DisplaysOnly, saved.clone()));
    store
        .profiles
        .push(profile("windows", ProfileScope::WindowsOnly, saved));
    let (event_tx, event_rx) = mpsc::channel();
    let worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        windows.clone(),
        clock.clone(),
        move |event| {
            let _ = event_tx.send(event);
        },
    );
    let service = spawn_layout_worker(worker).expect("spawn layout worker");

    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles.iter().all(|profile| {
                    profile.restore_availability == ProfileRestoreAvailability::Ready
                })
        )
    });
    service.send(LayoutCommand::TopologyChanged).unwrap();
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if matches!(
                    profiles[0].restore_availability,
                    ProfileRestoreAvailability::Unavailable { .. }
                )
        )
    });
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::TopologyChanged,
                ..
            }
        )
    });

    clock.advance(Duration::from_millis(1500));
    service
        .send(LayoutCommand::SetExperimentalDpi { enabled: true })
        .unwrap();
    monitor_started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("automatic exact-set read should block");
    service
        .send(LayoutCommand::RestoreProfile {
            profile_id: "windows".into(),
            experimental_dpi: false,
            restore_maximized_windows: false,
        })
        .unwrap();
    {
        let (released, wake) = &*monitor_released;
        *released.lock().expect("monitor release state") = true;
        wake.notify_all();
    }

    let manual_result = recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: false,
                },
                ..
            } if profile_id == "windows"
        )
    });
    assert!(
        matches!(
            manual_result,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::RestoreCompleted { report }),
                ..
            } if report.topology == TopologyOutcome::NotRequested
                && report.restored_windows == 1
        ),
        "queued Windows-only restore must complete before stale cancellation"
    );
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: true,
                },
                ..
            } if profile_id == "a"
        )
    });
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles.iter().all(|profile| {
                    profile.restore_availability == ProfileRestoreAvailability::Ready
                })
        )
    });
    service.shutdown_and_join().expect("shutdown layout worker");

    assert!(
        display
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|call| !call.starts_with("display.restore")),
        "the Windows-only command must cancel stale automatic display mutation"
    );
    assert_eq!(
        windows.0.lock().unwrap().calls,
        vec!["window.restore:false"],
        "the queued manual window action must retain FIFO execution"
    );
}

#[test]
fn layout_service_partial_automatic_restore_preserves_newer_manual_suppression() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let clock = AdvancingClock::default();
    let saved_a = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);
    let mut saved_b = saved_a.clone();
    saved_b.entries[0].refresh_rate_millihz = 75_000;
    let (capture_started_tx, capture_started_rx) = mpsc::sync_channel(1);
    let capture_released = Arc::new((Mutex::new(false), Condvar::new()));

    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced,
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_a.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_b.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_b.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_b.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_b.clone(),
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend((0..7).map(|_| Ok(vec![monitor("A")])));
        state
            .restores
            .extend([successful_display_restore(), successful_display_restore()]);
        state.capture_block = Some(CaptureBlock {
            call_number: 3,
            started: capture_started_tx,
            released: capture_released.clone(),
        });
    }

    let mut store = LayoutProfileStore {
        armed_profile_id: Some("a".into()),
        ..LayoutProfileStore::default()
    };
    store
        .profiles
        .push(profile("a", ProfileScope::DisplaysOnly, saved_a));
    store
        .profiles
        .push(profile("b", ProfileScope::DisplaysOnly, saved_b));
    let (event_tx, event_rx) = mpsc::channel();
    let worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        FakeWindow::default(),
        clock.clone(),
        move |event| {
            let _ = event_tx.send(event);
        },
    );
    let service = spawn_layout_worker(worker).expect("spawn layout worker");

    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles.iter().all(|profile| {
                    profile.restore_availability == ProfileRestoreAvailability::Ready
                })
        )
    });
    service.send(LayoutCommand::TopologyChanged).unwrap();
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles.iter().all(|profile| matches!(
                    profile.restore_availability,
                    ProfileRestoreAvailability::Unavailable { .. }
                ))
        )
    });
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::TopologyChanged,
                ..
            }
        )
    });

    clock.advance(Duration::from_millis(1500));
    service
        .send(LayoutCommand::SetExperimentalDpi { enabled: true })
        .unwrap();
    capture_started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("automatic first settle capture should block after display apply");
    service
        .send(LayoutCommand::RestoreProfile {
            profile_id: "b".into(),
            experimental_dpi: false,
            restore_maximized_windows: false,
        })
        .unwrap();
    {
        let (released, wake) = &*capture_released;
        *released.lock().expect("capture release state") = true;
        wake.notify_all();
    }

    let manual_result = recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: false,
                },
                ..
            } if profile_id == "b"
        )
    });
    assert!(
        matches!(
            &manual_result,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::RestoreCompleted { report }),
                ..
            } if matches!(report.topology, TopologyOutcome::Applied) && report.warnings.is_empty()
        ),
        "manual B restore must apply while automatic A is paused, got {manual_result:?}"
    );
    let automatic_result = recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: true,
                },
                ..
            } if profile_id == "a"
        )
    });
    assert!(
        matches!(
            &automatic_result,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::RestoreCompleted { report }),
                ..
            } if matches!(report.topology, TopologyOutcome::Applied)
                && report.warnings.iter().any(|warning| warning.contains("cancelled"))
        ),
        "automatic A must report its partial display apply, got {automatic_result:?}"
    );
    service.send(LayoutCommand::TopologyChanged).unwrap();
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::TopologyChanged,
                ..
            }
        )
    });
    clock.advance(Duration::from_millis(1500));
    service
        .send(LayoutCommand::SetExperimentalDpi { enabled: false })
        .unwrap();

    let self_event_result = recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: true,
                },
                ..
            } if profile_id == "a"
        )
    });
    assert!(
        matches!(
            &self_event_result,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::NotRepeated { reason }),
                ..
            } if reason.contains("suppressed self-generated")
        ),
        "B suppression must survive stale partial A cancellation, got {self_event_result:?}"
    );
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles.iter().all(|profile| {
                    profile.restore_availability == ProfileRestoreAvailability::Ready
                })
        )
    });
    service.shutdown_and_join().expect("shutdown layout worker");

    assert_eq!(
        display
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.starts_with("display.restore"))
            .count(),
        2,
        "only the partial automatic A and manual B restores should mutate displays"
    );
}

#[test]
fn layout_service_failed_after_apply_restore_requires_fresh_topology_observation() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let clock = AdvancingClock::default();
    let saved_a = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);
    let mut saved_b = saved_a.clone();
    saved_b.entries[0].refresh_rate_millihz = 75_000;
    let (capture_started_tx, capture_started_rx) = mpsc::sync_channel(1);
    let capture_released = Arc::new((Mutex::new(false), Condvar::new()));

    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced,
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_a.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_a.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved_a.clone(),
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend((0..7).map(|_| Ok(vec![monitor("A")])));
        state.restores.extend([
            successful_display_restore(),
            failed_after_apply_display_restore(),
        ]);
        state.capture_block = Some(CaptureBlock {
            call_number: 3,
            started: capture_started_tx,
            released: capture_released.clone(),
        });
    }

    let mut store = LayoutProfileStore {
        armed_profile_id: Some("a".into()),
        ..LayoutProfileStore::default()
    };
    store
        .profiles
        .push(profile("a", ProfileScope::DisplaysOnly, saved_a));
    store
        .profiles
        .push(profile("b", ProfileScope::DisplaysOnly, saved_b));
    let (event_tx, event_rx) = mpsc::channel();
    let worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        FakeWindow::default(),
        clock.clone(),
        move |event| {
            let _ = event_tx.send(event);
        },
    );
    let service = spawn_layout_worker(worker).expect("spawn layout worker");

    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles.iter().all(|profile| {
                    profile.restore_availability == ProfileRestoreAvailability::Ready
                })
        )
    });
    service.send(LayoutCommand::TopologyChanged).unwrap();
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles.iter().all(|profile| matches!(
                    profile.restore_availability,
                    ProfileRestoreAvailability::Unavailable { .. }
                ))
        )
    });
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::TopologyChanged,
                ..
            }
        )
    });

    clock.advance(Duration::from_millis(1500));
    service
        .send(LayoutCommand::SetExperimentalDpi { enabled: true })
        .unwrap();
    capture_started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("automatic first settle capture should block after display apply");
    service
        .send(LayoutCommand::RestoreProfile {
            profile_id: "b".into(),
            experimental_dpi: false,
            restore_maximized_windows: false,
        })
        .unwrap();
    {
        let (released, wake) = &*capture_released;
        *released.lock().expect("capture release state") = true;
        wake.notify_all();
    }

    let manual_result = recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: false,
                },
                ..
            } if profile_id == "b"
        )
    });
    assert!(
        matches!(
            &manual_result,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::RestoreCompleted { report }),
                ..
            } if matches!(report.topology, TopologyOutcome::Failed(_))
                && report.topology_mutation
                    == TopologyMutationProvenance::AttemptedOrUnknown
        ),
        "manual B must report a failed restore after mutation was attempted, got {manual_result:?}"
    );
    let automatic_result = recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: true,
                },
                ..
            } if profile_id == "a"
        )
    });
    assert!(
        matches!(
            &automatic_result,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::RestoreCompleted { report }),
                ..
            } if matches!(report.topology, TopologyOutcome::Applied)
                && report.warnings.iter().any(|warning| warning.contains("cancelled"))
        ),
        "automatic A must report its partial display apply, got {automatic_result:?}"
    );

    service
        .send(LayoutCommand::SetExperimentalDpi { enabled: false })
        .unwrap();
    let mut events_before_barrier = Vec::new();
    loop {
        let event = event_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("receive policy barrier event");
        if matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::SetExperimentalDpi { enabled: false },
                ..
            }
        ) {
            break;
        }
        events_before_barrier.push(event);
    }
    assert!(
        events_before_barrier.iter().all(|event| !matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles.iter().all(|profile| {
                    profile.restore_availability == ProfileRestoreAvailability::Ready
                })
        )),
        "failed-after-apply B must not republish the pre-command Ready state"
    );

    service.send(LayoutCommand::TopologyChanged).unwrap();
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::TopologyChanged,
                ..
            }
        )
    });
    clock.advance(Duration::from_millis(1500));
    service
        .send(LayoutCommand::SetExperimentalDpi { enabled: true })
        .unwrap();

    let fresh_result = recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: true,
                },
                ..
            } if profile_id == "a"
        )
    });
    assert!(
        matches!(
            &fresh_result,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::NoChange { reason }),
                ..
            } if reason.contains("already canonically matches")
        ),
        "fresh A observation must not consume stale-A suppression, got {fresh_result:?}"
    );
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles.iter().all(|profile| {
                    profile.restore_availability == ProfileRestoreAvailability::Ready
                })
        )
    });
    service.shutdown_and_join().expect("shutdown layout worker");

    assert_eq!(
        display
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.starts_with("display.restore"))
            .count(),
        2,
        "fresh observation must not perform a third display restore"
    );
}

#[test]
fn layout_service_completed_automatic_mutation_requires_fresh_topology_observation() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let clock = AdvancingClock::default();
    let saved = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);

    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced,
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend((0..6).map(|_| Ok(vec![monitor("A")])));
        state
            .restores
            .push_back(failed_after_apply_display_restore());
    }

    let mut store = LayoutProfileStore {
        armed_profile_id: Some("a".into()),
        ..LayoutProfileStore::default()
    };
    store
        .profiles
        .push(profile("a", ProfileScope::DisplaysOnly, saved));
    let (event_tx, event_rx) = mpsc::channel();
    let worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        FakeWindow::default(),
        clock.clone(),
        move |event| {
            let _ = event_tx.send(event);
        },
    );
    let service = spawn_layout_worker(worker).expect("spawn layout worker");

    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles[0].restore_availability == ProfileRestoreAvailability::Ready
        )
    });
    service.send(LayoutCommand::TopologyChanged).unwrap();
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if matches!(
                    profiles[0].restore_availability,
                    ProfileRestoreAvailability::Unavailable { .. }
                )
        )
    });
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::TopologyChanged,
                ..
            }
        )
    });

    clock.advance(Duration::from_millis(1500));
    service
        .send(LayoutCommand::SetExperimentalDpi { enabled: true })
        .unwrap();
    let automatic_result = recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: true,
                },
                ..
            } if profile_id == "a"
        )
    });
    assert!(
        matches!(
            &automatic_result,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::RestoreCompleted { report }),
                ..
            } if matches!(report.topology, TopologyOutcome::Failed(_))
                && report.topology_mutation
                    == TopologyMutationProvenance::AttemptedOrUnknown
        ),
        "automatic restore must expose its failed mutation attempt, got {automatic_result:?}"
    );

    service
        .send(LayoutCommand::SetExperimentalDpi { enabled: false })
        .unwrap();
    let mut events_before_barrier = Vec::new();
    loop {
        let event = event_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("receive policy barrier event");
        if matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::SetExperimentalDpi { enabled: false },
                ..
            }
        ) {
            break;
        }
        events_before_barrier.push(event);
    }
    assert!(
        events_before_barrier.iter().all(|event| !matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles[0].restore_availability == ProfileRestoreAvailability::Ready
        )),
        "failed automatic mutation must not republish the pre-apply Ready state"
    );

    service.send(LayoutCommand::TopologyChanged).unwrap();
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::TopologyChanged,
                ..
            }
        )
    });
    clock.advance(Duration::from_millis(1500));
    service
        .send(LayoutCommand::SetExperimentalDpi { enabled: true })
        .unwrap();
    let fresh_result = recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    profile_id,
                    automatic: true,
                },
                ..
            } if profile_id == "a"
        )
    });
    assert!(
        matches!(
            &fresh_result,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::NoChange { reason }),
                ..
            } if reason.contains("already canonically matches")
        ),
        "fresh topology observation must be processed before Ready, got {fresh_result:?}"
    );
    recv_layout_event(&event_rx, |event| {
        matches!(
            event,
            LayoutEvent::ProfilesChanged { profiles, .. }
                if profiles[0].restore_availability == ProfileRestoreAvailability::Ready
        )
    });
    service.shutdown_and_join().expect("shutdown layout worker");

    assert_eq!(
        display
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.starts_with("display.restore"))
            .count(),
        1,
        "the fresh already-matching observation must not restore again"
    );
}

#[test]
fn layout_service_events_cross_app_event_boundary_and_state_holds_only_a_sender() {
    let layout_event = LayoutEvent::OperationStarted {
        operation: LayoutOperation::RefreshProfiles,
    };
    let app_event = AppEvent::from(layout_event.clone());
    assert!(matches!(
        app_event,
        AppEvent::Layout(received) if received == layout_event
    ));

    let (gpui_tx, _gpui_rx) = mpsc::channel();
    let state = AppState::new(Settings::default(), gpui_tx);
    assert!(state.lock().unwrap().layout_tx.is_none());
}

#[test]
fn layout_service_profiles_changed_reports_structured_restore_availability() {
    let cases = [
        (
            Ok(vec![monitor("A")]),
            topology(vec![entry("A", 0, true)]),
            ProfileRestoreAvailability::Ready,
        ),
        (
            Ok(vec![monitor("A")]),
            topology(vec![entry("A", 0, true), entry("B", 1920, false)]),
            ProfileRestoreAvailability::Missing { count: 1 },
        ),
        (
            Ok(vec![monitor("A"), monitor("B")]),
            topology(vec![entry("A", 0, true)]),
            ProfileRestoreAvailability::Extra { count: 1 },
        ),
        (
            Ok(vec![monitor("A"), monitor("A")]),
            topology(vec![entry("A", 0, true)]),
            ProfileRestoreAvailability::Ambiguous,
        ),
        (
            Err(DisplayError::Platform("CCD query unavailable".into())),
            topology(vec![entry("A", 0, true)]),
            ProfileRestoreAvailability::Unavailable {
                reason: "CCD query unavailable".into(),
            },
        ),
    ];

    for (current, saved, expected) in cases {
        let temp = TempStore::new();
        let display = FakeDisplay::default();
        display
            .0
            .lock()
            .unwrap()
            .current_monitors
            .push_back(current);
        let (events, emit) = event_log();
        let mut store = LayoutProfileStore::default();
        store
            .profiles
            .push(profile("display", ProfileScope::DisplaysOnly, saved));
        let mut worker = LayoutWorker::new(
            store,
            temp.path.clone(),
            display,
            FakeWindow::default(),
            ManualClock::default(),
            emit,
        );

        worker.handle_command(LayoutCommand::RefreshProfiles);

        let events = events.lock().unwrap();
        let availability = events.iter().find_map(|event| match event {
            LayoutEvent::ProfilesChanged { profiles, .. } => profiles
                .iter()
                .find(|profile| profile.summary.id == "display")
                .map(|profile| profile.restore_availability.clone()),
            _ => None,
        });
        assert_eq!(availability, Some(expected));
    }
}

#[test]
fn layout_service_window_only_profile_is_ready_without_querying_displays() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let (events, emit) = event_log();
    let mut store = LayoutProfileStore::default();
    store.profiles.push(profile(
        "windows",
        ProfileScope::WindowsOnly,
        DisplaySnapshot::default(),
    ));
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        FakeWindow::default(),
        ManualClock::default(),
        emit,
    );

    worker.handle_command(LayoutCommand::RefreshProfiles);

    assert!(display.0.lock().unwrap().calls.is_empty());
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        LayoutEvent::ProfilesChanged { profiles, .. }
            if profiles[0].restore_availability == ProfileRestoreAvailability::Ready
    )));
}

#[test]
fn layout_service_reemits_availability_after_stable_topology_processing() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let clock = ManualClock::default();
    let observed = topology(vec![entry("A", 0, true)]);
    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: observed.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: observed,
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend([Ok(vec![monitor("A")]), Ok(vec![monitor("A")])]);
    }
    let (events, emit) = event_log();
    let mut store = LayoutProfileStore {
        armed_profile_id: Some("display".into()),
        ..LayoutProfileStore::default()
    };
    store.profiles.push(profile(
        "display",
        ProfileScope::DisplaysOnly,
        topology(vec![entry("A", 0, true), entry("B", 1920, false)]),
    ));
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display,
        FakeWindow::default(),
        clock.clone(),
        emit,
    );

    worker.handle_command(LayoutCommand::TopologyChanged);
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();
    clock.advance(Duration::from_millis(500));
    worker.poll_automatic();

    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        LayoutEvent::ProfilesChanged { profiles, .. }
            if profiles[0].restore_availability
                == ProfileRestoreAvailability::Missing { count: 1 }
    )));
}

#[test]
fn layout_service_recomputes_availability_after_topology_change_without_armed_profile() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let clock = ManualClock::default();
    let observed = topology(vec![entry("A", 0, true)]);
    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: observed.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: observed,
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend([Ok(vec![monitor("A")]), Ok(vec![monitor("A")])]);
    }
    let (events, emit) = event_log();
    let mut store = LayoutProfileStore::default();
    store.profiles.push(profile(
        "display",
        ProfileScope::DisplaysOnly,
        topology(vec![entry("A", 0, true), entry("B", 1920, false)]),
    ));
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display,
        FakeWindow::default(),
        clock.clone(),
        emit,
    );

    worker.handle_command(LayoutCommand::TopologyChanged);
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();
    clock.advance(Duration::from_millis(500));
    worker.poll_automatic();

    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        LayoutEvent::ProfilesChanged { profiles, armed_profile_id: None }
            if profiles[0].restore_availability
                == ProfileRestoreAvailability::Missing { count: 1 }
    )));
}

#[test]
fn layout_service_monitor_query_failure_invalidates_stale_restore_availability() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let clock = ManualClock::default();
    let observed = topology(vec![entry("A", 0, true)]);
    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: observed.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: observed,
                warnings: Vec::new(),
            }),
        ]);
        state.current_monitors.extend([
            Ok(vec![monitor("A")]),
            Err(DisplayError::Platform("monitor query failed".into())),
        ]);
    }
    let (events, emit) = event_log();
    let mut store = LayoutProfileStore::default();
    store.profiles.push(profile(
        "display",
        ProfileScope::DisplaysOnly,
        topology(vec![entry("A", 0, true)]),
    ));
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display,
        FakeWindow::default(),
        clock.clone(),
        emit,
    );

    worker.handle_command(LayoutCommand::TopologyChanged);
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();
    clock.advance(Duration::from_millis(500));
    worker.poll_automatic();

    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        LayoutEvent::ProfilesChanged { profiles, .. }
            if matches!(
                &profiles[0].restore_availability,
                ProfileRestoreAvailability::Unavailable { reason }
                    if reason.contains("monitor query failed")
            )
    )));
}

#[test]
fn layout_service_topology_notification_immediately_invalidates_restore_readiness() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let (events, emit) = event_log();
    let mut store = LayoutProfileStore::default();
    store.profiles.push(profile(
        "display",
        ProfileScope::DisplaysOnly,
        topology(vec![entry("A", 0, true)]),
    ));
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        FakeWindow::default(),
        ManualClock::default(),
        emit,
    );

    worker.handle_command(LayoutCommand::TopologyChanged);

    assert!(display.0.lock().unwrap().calls.is_empty());
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        LayoutEvent::ProfilesChanged { profiles, .. }
            if matches!(
                &profiles[0].restore_availability,
                ProfileRestoreAvailability::Unavailable { reason }
                    if reason.contains("unavailable")
            )
    )));
}

#[test]
fn layout_service_capture_failure_invalidates_stale_restore_availability() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    display
        .0
        .lock()
        .unwrap()
        .captures
        .push_back(Err(DisplayError::Platform(
            "topology capture failed".into(),
        )));
    let clock = ManualClock::default();
    let (events, emit) = event_log();
    let mut store = LayoutProfileStore::default();
    store.profiles.push(profile(
        "display",
        ProfileScope::DisplaysOnly,
        topology(vec![entry("A", 0, true)]),
    ));
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display,
        FakeWindow::default(),
        clock.clone(),
        emit,
    );

    worker.handle_command(LayoutCommand::TopologyChanged);
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();

    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        LayoutEvent::ProfilesChanged { profiles, .. }
            if matches!(
                &profiles[0].restore_availability,
                ProfileRestoreAvailability::Unavailable { reason }
                    if reason.contains("topology capture failed")
            )
    )));
}

#[test]
fn layout_service_dpi_setting_command_updates_automatic_restore_immediately() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let clock = ManualClock::default();
    let saved = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);
    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced,
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend((0..3).map(|_| Ok(vec![monitor("A")])));
        state.restores.push_back(successful_display_restore());
    }
    let (_events, emit) = event_log();
    let mut store = LayoutProfileStore {
        armed_profile_id: Some("display".into()),
        ..LayoutProfileStore::default()
    };
    store
        .profiles
        .push(profile("display", ProfileScope::DisplaysOnly, saved));
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display.clone(),
        FakeWindow::default(),
        clock.clone(),
        emit,
    );

    worker.handle_command(LayoutCommand::SetExperimentalDpi { enabled: true });
    worker.handle_command(LayoutCommand::TopologyChanged);
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();
    clock.advance(Duration::from_millis(500));
    worker.poll_automatic();

    assert!(display
        .0
        .lock()
        .unwrap()
        .calls
        .contains(&"display.restore:true".into()));
}

/// Interrupts an automatic restore right after it changed the displays, then lets the resulting
/// display event settle. Returns the window backend calls.
fn window_calls_after_interrupted_display_restore(interruption: LayoutCommand) -> Vec<String> {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let windows = FakeWindow::default();
    let clock = AdvancingClock::default();
    let saved = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);
    let (settling_tx, settling_rx) = mpsc::sync_channel(1);
    let released = Arc::new((Mutex::new(false), Condvar::new()));
    {
        let mut state = display.0.lock().unwrap();
        let captures = [
            &displaced, &displaced, &saved, &saved, &saved, &saved, &saved,
        ];
        state.captures.extend(captures.map(|snapshot| {
            Ok(DisplayCapture {
                snapshot: snapshot.clone(),
                warnings: Vec::new(),
            })
        }));
        state
            .current_monitors
            .extend((0..12).map(|_| Ok(vec![monitor("A")])));
        state.restores.extend([
            successful_display_restore(),
            RestoreReport {
                topology: TopologyOutcome::AlreadyMatching,
                ..RestoreReport::default()
            },
        ]);
        state.capture_block = Some(CaptureBlock {
            call_number: 3,
            started: settling_tx,
            released: released.clone(),
        });
    }
    let mut store = LayoutProfileStore {
        armed_profile_id: Some("a".into()),
        ..LayoutProfileStore::default()
    };
    store
        .profiles
        .push(profile("a", ProfileScope::DisplaysAndWindows, saved));
    let (event_tx, event_rx) = mpsc::channel();
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display,
        windows.clone(),
        clock.clone(),
        move |event| {
            let _ = event_tx.send(event);
        },
    );
    worker.handle_command(LayoutCommand::TopologyChanged);
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();
    clock.advance(Duration::from_millis(500));

    let automatic_restore_finished = |event: &LayoutEvent| {
        matches!(
            event,
            LayoutEvent::OperationFinished {
                operation: LayoutOperation::RestoreProfile {
                    automatic: true,
                    ..
                },
                ..
            }
        )
    };
    let service = spawn_layout_worker(worker).expect("spawn layout worker");
    settling_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the first settle read should block after the display apply");
    let already_notified = interruption == LayoutCommand::TopologyChanged;
    service.send(interruption).unwrap();
    {
        let (released, wake) = &*released;
        *released.lock().expect("capture release state") = true;
        wake.notify_all();
    }
    recv_layout_event(&event_rx, automatic_restore_finished);
    assert!(
        windows.0.lock().unwrap().calls.is_empty(),
        "the interrupted attempt must stop before moving windows"
    );

    if !already_notified {
        service.send(LayoutCommand::TopologyChanged).unwrap();
        recv_layout_event(&event_rx, |event| {
            matches!(
                event,
                LayoutEvent::OperationFinished {
                    operation: LayoutOperation::TopologyChanged,
                    ..
                }
            )
        });
    }
    clock.advance(Duration::from_millis(1500));
    // Wakes the worker, whose receive timeout runs on real time.
    service.send(LayoutCommand::RefreshProfiles).unwrap();
    recv_layout_event(&event_rx, automatic_restore_finished);
    service.shutdown_and_join().expect("shutdown layout worker");

    let calls = windows.0.lock().unwrap().calls.clone();
    calls
}

#[test]
fn layout_service_restores_windows_after_its_own_display_event_interrupts_the_restore() {
    assert_eq!(
        window_calls_after_interrupted_display_restore(LayoutCommand::TopologyChanged),
        vec!["window.restore:false"]
    );
}

#[test]
fn layout_service_restores_windows_after_a_setting_change_interrupts_the_restore() {
    assert_eq!(
        window_calls_after_interrupted_display_restore(LayoutCommand::SetExperimentalDpi {
            enabled: false
        }),
        vec!["window.restore:false"]
    );
}
