use polterdesk::layout::windows::{
    assign_duplicate_ordinals, capture_window_snapshots, is_window_eligible,
    placement_preserves_focus_and_z, placement_show_command, restore_window_snapshots,
    revalidated_window_identity_matches, workspace_to_screen, EligibilityFacts, LiveMonitor,
    LiveWindow, MatchOutcome, PlacementSafetySnapshot, WindowError, WindowRestoreIo,
};
use polterdesk::layout::{
    MonitorFingerprint, Rect, WindowGeometry, WindowIdentity, WindowSnapshot,
};

fn monitor(serial: &str, bounds: Rect, work_area: Rect, dpi: u32) -> LiveMonitor {
    LiveMonitor {
        fingerprint: MonitorFingerprint {
            edid_manufacturer: "DEL".into(),
            edid_product: 0x1234,
            edid_serial_text: serial.into(),
            edid_serial_number: 0,
            edid_hash: format!("hash-{serial}"),
            friendly_name: format!("Display {serial}"),
        },
        bounds,
        work_area,
        dpi,
    }
}

fn identity(hwnd: u64, pid: u32, created: u64, title: &str) -> WindowIdentity {
    WindowIdentity {
        hwnd_hint: hwnd,
        executable_path: r"C:\Apps\Editor.exe".into(),
        class_name: "EditorWindow".into(),
        title: title.into(),
        ordinal: 0,
        process_id: pid,
        process_creation_hint: created,
    }
}

fn live_window(identity: WindowIdentity, show_state: u32) -> LiveWindow {
    LiveWindow {
        identity,
        window_rect: Rect {
            x: -1930,
            y: 40,
            width: 1216,
            height: 916,
        },
        frame_rect: Rect {
            x: -1922,
            y: 48,
            width: 1200,
            height: 900,
        },
        normal_position: Rect {
            x: -1930,
            y: 0,
            width: 1216,
            height: 916,
        },
        owning_monitor_bounds: Rect {
            x: -2560,
            y: 0,
            width: 2560,
            height: 1440,
        },
        show_state,
        dpi: 144,
    }
}

#[test]
fn window_filter_rejects_each_unsafe_category() {
    let eligible = EligibilityFacts {
        visible: true,
        cloaked: false,
        tool_window: false,
        owned: false,
        shell_or_system: false,
        current_process: false,
        usable_process_identity: true,
    };
    assert!(is_window_eligible(eligible));
    for rejected in [
        EligibilityFacts {
            visible: false,
            ..eligible
        },
        EligibilityFacts {
            cloaked: true,
            ..eligible
        },
        EligibilityFacts {
            tool_window: true,
            ..eligible
        },
        EligibilityFacts {
            owned: true,
            ..eligible
        },
        EligibilityFacts {
            shell_or_system: true,
            ..eligible
        },
        EligibilityFacts {
            current_process: true,
            ..eligible
        },
        EligibilityFacts {
            usable_process_identity: false,
            ..eligible
        },
    ] {
        assert!(!is_window_eligible(rejected));
    }
}

#[test]
fn window_duplicate_ordinals_are_deterministic_and_path_case_insensitive() {
    let mut windows = vec![
        identity(30, 3, 300, "zeta"),
        identity(10, 1, 100, "alpha"),
        identity(20, 2, 200, "alpha"),
    ];
    windows[2].executable_path = r"c:\apps\EDITOR.exe".into();
    assign_duplicate_ordinals(&mut windows);
    assert_eq!(windows[1].ordinal, 0);
    assert_eq!(windows[2].ordinal, 1);
    assert_eq!(windows[0].ordinal, 2);
}

#[test]
fn window_matching_uses_instance_then_exact_title_then_duplicate_ordinal() {
    let mut saved_instance = identity(99, 44, 1234, "old title");
    saved_instance.ordinal = 2;
    let same_instance = identity(99, 44, 1234, "new title");
    let mut saved_title = identity(555, 1, 2, "unique title");
    saved_title.ordinal = 7;
    let current_title = identity(777, 8, 9, "unique title");
    let mut duplicate_a = identity(100, 10, 10, "alpha");
    duplicate_a.ordinal = 0;
    let mut duplicate_b = identity(200, 20, 20, "beta");
    duplicate_b.ordinal = 1;
    let mut saved_duplicate = duplicate_b.clone();
    saved_duplicate.title = "renamed".into();
    let outcomes = polterdesk::layout::windows::match_windows(
        &[saved_instance, saved_title, saved_duplicate],
        &[same_instance, current_title, duplicate_a, duplicate_b],
    );
    assert_eq!(outcomes[0], MatchOutcome::Matched { current_index: 0 });
    assert_eq!(outcomes[1], MatchOutcome::Matched { current_index: 1 });
    assert_eq!(outcomes[2], MatchOutcome::Matched { current_index: 3 });
}

#[test]
fn window_matching_treats_indistinguishable_duplicate_titles_as_ambiguous() {
    let mut saved = identity(999, 99, 99, "renamed");
    saved.ordinal = 1;
    let first = identity(100, 10, 10, "same");
    let mut second = identity(200, 20, 20, "same");
    second.ordinal = 1;

    assert_eq!(
        polterdesk::layout::windows::match_windows(&[saved], &[first, second]),
        vec![MatchOutcome::Ambiguous]
    );
}

#[test]
fn window_matching_never_selects_ambiguous_or_missing_candidates() {
    let saved = identity(1, 1, 1, "same");
    let first = identity(2, 2, 2, "same");
    let second = identity(3, 3, 3, "same");
    let missing = WindowIdentity {
        executable_path: r"C:\Apps\Missing.exe".into(),
        ..identity(4, 4, 4, "missing")
    };
    let outcomes = polterdesk::layout::windows::match_windows(
        &[saved, missing],
        &[first.clone(), second.clone()],
    );
    assert_eq!(
        outcomes,
        vec![MatchOutcome::Ambiguous, MatchOutcome::Missing]
    );
    let mut first_ordinal = first;
    first_ordinal.ordinal = 9;
    let mut second_ordinal = second;
    second_ordinal.ordinal = 9;
    let mut saved_ordinal = identity(9, 9, 9, "changed");
    saved_ordinal.ordinal = 9;
    assert_eq!(
        polterdesk::layout::windows::match_windows(
            &[saved_ordinal],
            &[first_ordinal, second_ordinal]
        ),
        vec![MatchOutcome::Ambiguous]
    );
}

#[test]
fn window_matching_rejects_an_ambiguous_process_instance_hint() {
    let saved = identity(99, 44, 1234, "saved");
    let first = identity(99, 44, 1234, "first");
    let mut second = identity(99, 44, 1234, "second");
    second.ordinal = 1;

    assert_eq!(
        polterdesk::layout::windows::match_windows(&[saved], &[first, second]),
        vec![MatchOutcome::Ambiguous]
    );
}

#[test]
fn window_revalidation_rejects_same_process_hwnd_reuse_with_changed_identity() {
    let expected = identity(99, 44, 1234, "original");
    let mut reused = expected.clone();
    reused.title = "replacement".into();
    assert!(!revalidated_window_identity_matches(&expected, &reused));

    reused.title = expected.title.clone();
    reused.ordinal = 1;
    assert!(!revalidated_window_identity_matches(&expected, &reused));
    assert!(revalidated_window_identity_matches(&expected, &expected));
}

#[test]
fn window_capture_converts_workspace_normal_rect_at_negative_origin_and_144_dpi() {
    let monitor = monitor(
        "A",
        Rect {
            x: -2560,
            y: 0,
            width: 2560,
            height: 1440,
        },
        Rect {
            x: -2560,
            y: 40,
            width: 2560,
            height: 1400,
        },
        144,
    );
    let windows = vec![live_window(identity(10, 1, 100, "doc"), 3)];
    let captured = capture_window_snapshots(&windows, &[monitor]).unwrap();
    assert_eq!(
        captured[0].geometry,
        WindowGeometry {
            x: 420,
            y: 27,
            width: 811,
            height: 611,
            show_state: 3,
            dpi: 144,
        }
    );
}

#[test]
fn window_capture_uses_monitor_dpi_for_physical_geometry_but_saves_window_dpi() {
    let target = monitor(
        "A",
        Rect {
            x: -2560,
            y: 0,
            width: 2560,
            height: 1440,
        },
        Rect {
            x: -2560,
            y: 40,
            width: 2560,
            height: 1400,
        },
        144,
    );
    let mut window = live_window(identity(10, 1, 100, "unaware"), 1);
    window.dpi = 96;

    let captured = capture_window_snapshots(&[window], &[target]).unwrap();

    assert_eq!(
        (captured[0].geometry.x, captured[0].geometry.width),
        (420, 811)
    );
    assert_eq!(captured[0].geometry.dpi, 96);
}

#[test]
fn window_capture_keeps_normal_placement_authoritative_for_iconic_and_maximized_states() {
    let target = monitor(
        "A",
        Rect {
            x: -2560,
            y: 0,
            width: 2560,
            height: 1440,
        },
        Rect {
            x: -2560,
            y: 40,
            width: 2560,
            height: 1400,
        },
        144,
    );
    let mut minimized = live_window(identity(10, 1, 100, "min"), 2);
    minimized.frame_rect = Rect {
        x: -32000,
        y: -32000,
        width: 160,
        height: 28,
    };
    minimized.window_rect = minimized.frame_rect;
    let mut maximized = live_window(identity(20, 2, 200, "max"), 3);
    maximized.frame_rect = target.bounds;
    maximized.window_rect = Rect {
        x: -2568,
        y: -8,
        width: 2576,
        height: 1456,
    };

    let captured = capture_window_snapshots(&[minimized, maximized], &[target]).unwrap();

    assert_eq!(captured[0].geometry.x, captured[1].geometry.x);
    assert_eq!(captured[0].geometry.y, captured[1].geometry.y);
    assert_eq!(captured[0].geometry.width, captured[1].geometry.width);
    assert_eq!(captured[0].geometry.height, captured[1].geometry.height);
    assert_eq!(
        (
            captured[0].geometry.show_state,
            captured[1].geometry.show_state
        ),
        (2, 3)
    );
}

#[test]
fn window_capture_uses_definitive_owning_monitor_with_asymmetric_work_areas() {
    let left = monitor(
        "A",
        Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        },
        Rect {
            x: 0,
            y: 40,
            width: 1920,
            height: 1040,
        },
        96,
    );
    let right = monitor(
        "B",
        Rect {
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080,
        },
        Rect {
            x: 1968,
            y: 0,
            width: 1872,
            height: 1080,
        },
        96,
    );
    let mut window = live_window(identity(10, 1, 100, "right"), 1);
    window.owning_monitor_bounds = right.bounds;
    window.normal_position = Rect {
        x: 1920,
        y: 100,
        width: 800,
        height: 600,
    };
    window.dpi = 96;

    let captured = capture_window_snapshots(&[window], &[left, right.clone()]).unwrap();

    assert_eq!(captured[0].monitor, right.fingerprint);
    assert_eq!((captured[0].geometry.x, captured[0].geometry.y), (48, 100));
}

#[test]
fn window_show_command_policy_uses_no_activate_variants_when_available() {
    assert_eq!(placement_show_command(1, 1).unwrap(), 8); // SW_SHOWNA, no state change
    assert_eq!(placement_show_command(2, 2).unwrap(), 8);
    assert_eq!(placement_show_command(3, 3).unwrap(), 3);
    assert_eq!(placement_show_command(1, 2).unwrap(), 4); // SW_SHOWNOACTIVATE
    assert_eq!(placement_show_command(2, 1).unwrap(), 7); // SW_SHOWMINNOACTIVE
    assert_eq!(placement_show_command(3, 1).unwrap(), 3); // only maximized state command
}

#[test]
fn window_placement_safety_snapshot_detects_focus_or_z_order_changes() {
    let before = PlacementSafetySnapshot {
        foreground_hwnd: 1,
        previous_hwnd: 2,
        next_hwnd: 3,
    };
    assert!(placement_preserves_focus_and_z(before, before));
    for after in [
        PlacementSafetySnapshot {
            foreground_hwnd: 9,
            ..before
        },
        PlacementSafetySnapshot {
            previous_hwnd: 9,
            ..before
        },
        PlacementSafetySnapshot {
            next_hwnd: 9,
            ..before
        },
    ] {
        assert!(!placement_preserves_focus_and_z(before, after));
    }
}

#[test]
fn workspace_and_screen_coordinates_round_trip_with_work_area_offsets() {
    let monitor = monitor(
        "A",
        Rect {
            x: -1920,
            y: -1080,
            width: 1920,
            height: 1080,
        },
        Rect {
            x: -1872,
            y: -1040,
            width: 1872,
            height: 1040,
        },
        120,
    );
    let workspace = Rect {
        x: -1800,
        y: -1000,
        width: 900,
        height: 700,
    };
    let screen = workspace_to_screen(workspace, &monitor).unwrap();
    assert_eq!((screen.x, screen.y), (-1752, -960));
    assert_eq!(
        polterdesk::layout::windows::screen_to_workspace(screen, &monitor).unwrap(),
        workspace
    );
}

#[derive(Default)]
struct FakeRestoreIo {
    windows: Vec<LiveWindow>,
    monitors: Vec<LiveMonitor>,
    rejected: Vec<usize>,
    warned: Vec<usize>,
    placements: Vec<(usize, Rect, u32)>,
}

impl WindowRestoreIo for FakeRestoreIo {
    fn current_windows(&mut self) -> Result<Vec<LiveWindow>, WindowError> {
        Ok(self.windows.clone())
    }
    fn current_monitors(&mut self) -> Result<Vec<LiveMonitor>, WindowError> {
        Ok(self.monitors.clone())
    }
    fn set_window_placement(
        &mut self,
        current_index: usize,
        normal_position: Rect,
        show_state: u32,
    ) -> Result<(), WindowError> {
        if self.rejected.contains(&current_index) {
            return Err(WindowError::AccessDenied(
                "window rejected placement".into(),
            ));
        }
        self.placements
            .push((current_index, normal_position, show_state));
        if self.warned.contains(&current_index) {
            return Err(WindowError::AppliedWithWarning(
                "focus/Z verification changed after apply".into(),
            ));
        }
        Ok(())
    }
}

fn snapshot(identity: WindowIdentity, monitor: &LiveMonitor, show_state: u32) -> WindowSnapshot {
    WindowSnapshot {
        identity,
        geometry: WindowGeometry {
            x: 420,
            y: 27,
            width: 811,
            height: 611,
            show_state,
            dpi: monitor.dpi,
        },
        monitor: monitor.fingerprint.clone(),
    }
}

#[test]
fn window_restore_preserves_show_state_and_converts_frame_to_workspace_placement() {
    let target = monitor(
        "A",
        Rect {
            x: -2560,
            y: 0,
            width: 2560,
            height: 1440,
        },
        Rect {
            x: -2560,
            y: 40,
            width: 2560,
            height: 1400,
        },
        144,
    );
    let current = live_window(identity(10, 1, 100, "doc"), 3);
    let mut saved = snapshot(current.identity.clone(), &target, 3);
    saved.geometry.x += 20;
    let mut io = FakeRestoreIo {
        windows: vec![current],
        monitors: vec![target],
        ..Default::default()
    };
    let report = restore_window_snapshots(&mut io, &[saved]);
    assert_eq!(report.restored_windows, 1);
    assert!(report.skipped_windows.is_empty());
    assert_eq!(io.placements.len(), 1);
    let (_, placement, show_state) = io.placements[0];
    assert_eq!(show_state, 3);
    let expected = Rect {
        x: -1900,
        y: 0,
        width: 1216,
        height: 916,
    };
    assert!((placement.x - expected.x).abs() <= 1);
    assert!((placement.y - expected.y).abs() <= 1);
    assert!((placement.width - expected.width).abs() <= 1);
    assert!((placement.height - expected.height).abs() <= 1);
}

#[test]
fn window_restore_reports_post_apply_safety_failure_as_restored_with_warning() {
    let target = monitor(
        "A",
        Rect {
            x: -2560,
            y: 0,
            width: 2560,
            height: 1440,
        },
        Rect {
            x: -2560,
            y: 40,
            width: 2560,
            height: 1400,
        },
        144,
    );
    let current = live_window(identity(10, 1, 100, "doc"), 1);
    let mut saved = snapshot(current.identity.clone(), &target, 1);
    saved.geometry.x += 20;
    let mut io = FakeRestoreIo {
        windows: vec![current],
        monitors: vec![target],
        warned: vec![0],
        ..Default::default()
    };

    let report = restore_window_snapshots(&mut io, &[saved]);

    assert_eq!(report.restored_windows, 1);
    assert!(report.skipped_windows.is_empty());
    assert_eq!(report.warnings.len(), 1);
}

#[test]
fn window_restore_exact_noop_does_not_call_set_window_placement() {
    let target = monitor(
        "A",
        Rect {
            x: -2560,
            y: 0,
            width: 2560,
            height: 1440,
        },
        Rect {
            x: -2560,
            y: 40,
            width: 2560,
            height: 1400,
        },
        144,
    );
    let current = live_window(identity(10, 1, 100, "doc"), 3);
    let saved = snapshot(current.identity.clone(), &target, 3);
    let mut io = FakeRestoreIo {
        windows: vec![current],
        monitors: vec![target],
        ..Default::default()
    };

    let report = restore_window_snapshots(&mut io, &[saved]);

    assert_eq!(report.restored_windows, 1);
    assert!(report.skipped_windows.is_empty());
    assert!(io.placements.is_empty());
}

#[test]
fn window_restore_noop_compares_96_dpi_geometry_not_diagnostic_saved_dpi() {
    let target = monitor(
        "A",
        Rect {
            x: -2560,
            y: 0,
            width: 2560,
            height: 1440,
        },
        Rect {
            x: -2560,
            y: 40,
            width: 2560,
            height: 1400,
        },
        144,
    );
    let current = live_window(identity(10, 1, 100, "doc"), 1);
    let mut saved = snapshot(current.identity.clone(), &target, 1);
    saved.geometry.dpi = 96;
    let mut io = FakeRestoreIo {
        windows: vec![current],
        monitors: vec![target],
        ..Default::default()
    };

    let report = restore_window_snapshots(&mut io, &[saved]);

    assert_eq!(report.restored_windows, 1);
    assert!(io.placements.is_empty());
}

#[test]
fn window_restore_skips_missing_ambiguous_and_rejected_moves() {
    let target = monitor(
        "A",
        Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        },
        Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        },
        96,
    );
    let first = live_window(identity(1, 1, 1, "same"), 1);
    let second = live_window(identity(2, 2, 2, "same"), 1);
    let rejected = live_window(identity(3, 3, 3, "reject"), 1);
    let mut io = FakeRestoreIo {
        windows: vec![first, second, rejected.clone()],
        monitors: vec![target.clone()],
        rejected: vec![2],
        ..Default::default()
    };
    let mut missing_identity = identity(10, 10, 10, "missing");
    missing_identity.executable_path = r"C:\Apps\Missing.exe".into();
    let missing = snapshot(missing_identity, &target, 1);
    let ambiguous = snapshot(identity(20, 20, 20, "same"), &target, 1);
    let rejected = snapshot(rejected.identity, &target, 2);
    let report = restore_window_snapshots(&mut io, &[missing, ambiguous, rejected]);
    assert_eq!(report.restored_windows, 0);
    assert_eq!(report.skipped_windows.len(), 3);
    assert!(
        report
            .skipped_windows
            .iter()
            .any(|skip| skip.reason.contains("missing")),
        "{report:?}"
    );
    assert!(
        report
            .skipped_windows
            .iter()
            .any(|skip| skip.reason.contains("ambiguous")),
        "{report:?}"
    );
    assert!(
        report
            .skipped_windows
            .iter()
            .any(|skip| skip.reason.contains("rejected")),
        "{report:?}"
    );
    assert!(io.placements.is_empty());
}

#[test]
fn window_restore_requires_a_unique_target_monitor_fingerprint() {
    let target = monitor(
        "A",
        Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        },
        Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        },
        96,
    );
    let current = live_window(identity(1, 1, 1, "doc"), 1);
    let saved = snapshot(current.identity.clone(), &target, 1);
    let mut io = FakeRestoreIo {
        windows: vec![current],
        monitors: vec![target.clone(), target],
        ..Default::default()
    };

    let report = restore_window_snapshots(&mut io, &[saved]);

    assert_eq!(report.restored_windows, 0);
    assert_eq!(report.skipped_windows.len(), 1);
    assert!(report.skipped_windows[0].reason.contains("monitor"));
    assert!(report.skipped_windows[0].reason.contains("ambiguous"));
}

#[test]
fn window_restore_does_not_map_distinct_saved_monitors_to_one_current_monitor() {
    let mut saved_a = monitor(
        "A",
        Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        },
        Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        },
        96,
    );
    let mut saved_b = saved_a.clone();
    let mut saved_c = saved_a.clone();
    saved_a.fingerprint.edid_serial_text.clear();
    saved_a.fingerprint.edid_hash = "saved-a".into();
    saved_b.fingerprint.edid_serial_text.clear();
    saved_b.fingerprint.edid_hash = "saved-b".into();
    saved_c.fingerprint.edid_serial_text.clear();
    saved_c.fingerprint.edid_hash = "saved-c".into();
    let mut current_monitor = saved_a.clone();
    current_monitor.fingerprint.edid_hash = "current".into();
    let first = live_window(identity(1, 1, 1, "one"), 1);
    let second = live_window(identity(2, 2, 2, "two"), 1);
    let third = live_window(identity(3, 3, 3, "three"), 1);
    let snapshots = [
        snapshot(first.identity.clone(), &saved_a, 1),
        snapshot(second.identity.clone(), &saved_b, 1),
        snapshot(third.identity.clone(), &saved_c, 1),
    ];
    let mut io = FakeRestoreIo {
        windows: vec![first, second, third],
        monitors: vec![current_monitor],
        ..Default::default()
    };

    let report = restore_window_snapshots(&mut io, &snapshots);

    assert_eq!(report.restored_windows, 0);
    assert_eq!(report.skipped_windows.len(), 3);
    assert!(report
        .skipped_windows
        .iter()
        .all(|skip| skip.reason.contains("one-to-one")));
    assert!(io.placements.is_empty());
}

#[cfg(windows)]
#[test]
#[ignore = "requires an interactive Windows desktop; capture is read-only"]
fn live_windows_window_capture_returns_only_identified_windows() {
    use polterdesk::layout::windows::{WindowBackend, WindowsWindowBackend};
    let mut backend = WindowsWindowBackend::new();
    let windows = backend.capture().unwrap();
    assert!(windows
        .iter()
        .all(|window| !window.identity.executable_path.is_empty()
            && !window.identity.class_name.is_empty()
            && window.geometry.dpi != 0));
}

#[cfg(windows)]
#[test]
#[ignore = "requires an interactive Windows desktop; restores captured placements as a no-op"]
fn live_windows_window_restore_is_a_strict_noop() {
    use polterdesk::layout::windows::{WindowBackend, WindowsWindowBackend};
    let mut backend = WindowsWindowBackend::new();
    let before = backend.capture().unwrap();
    let report = backend.restore(&before);
    let after = backend.capture().unwrap();
    assert_eq!(
        report.restored_windows + report.skipped_windows.len(),
        before.len()
    );
    assert_eq!(before, after);
}
