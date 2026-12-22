use polterdesk::layout::windows::{
    assign_duplicate_ordinals, capture_window_snapshots, is_shell_or_system_window,
    is_window_eligible, placement_preserves_focus_and_z, placement_safety_is_acceptable,
    placement_show_command, restore_window_snapshots, revalidated_window_identity_matches,
    workspace_to_screen, EligibilityFacts, LiveMonitor, LiveWindow, MatchOutcome, PlacementOutcome,
    PlacementSafetySnapshot, ShellWindowFacts, WindowError, WindowRestoreIo, WindowRestorePolicy,
};
use polterdesk::layout::{
    ExactPlacement, MonitorFingerprint, Rect, WindowGeometry, WindowIdentity, WindowSnapshot,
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
        arranged: false,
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
fn window_shell_classifier_covers_handles_classes_processes_and_regular_apps() {
    let regular = ShellWindowFacts {
        hwnd_hint: 10,
        shell_hwnd_hint: 20,
        desktop_hwnd_hint: 30,
        process_id: 100,
        executable_path: r"C:\Windows\explorer.exe",
        class_name: "CabinetWClass",
    };
    assert!(!is_shell_or_system_window(regular));
    assert!(is_shell_or_system_window(ShellWindowFacts {
        hwnd_hint: 20,
        ..regular
    }));
    assert!(is_shell_or_system_window(ShellWindowFacts {
        process_id: 4,
        ..regular
    }));
    for class_name in [
        "Progman",
        "WorkerW",
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "Windows.UI.Core.CoreWindow",
        "XamlExplorerHostIslandWindow",
        "TopLevelWindowForOverflowXamlIsland",
    ] {
        assert!(is_shell_or_system_window(ShellWindowFacts {
            class_name,
            ..regular
        }));
    }
    for executable_path in [
        r"C:\Windows\SystemApps\ShellExperienceHost.exe",
        r"C:\Windows\SystemApps\StartMenuExperienceHost.exe",
        r"C:\Windows\SystemApps\SearchHost.exe",
        r"C:\Windows\SystemApps\TextInputHost.exe",
    ] {
        assert!(is_shell_or_system_window(ShellWindowFacts {
            executable_path,
            ..regular
        }));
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
fn window_matching_uses_instance_then_exact_title_then_unique_residual() {
    let mut saved_instance = identity(99, 44, 1234, "old title");
    saved_instance.ordinal = 2;
    let same_instance = identity(99, 44, 1234, "new title");
    let mut saved_title = identity(555, 1, 2, "unique title");
    saved_title.ordinal = 7;
    let current_title = identity(777, 8, 9, "unique title");
    let residual = identity(200, 20, 20, "beta");
    let saved_residual = identity(300, 30, 30, "renamed");
    let outcomes = polterdesk::layout::windows::match_windows(
        &[saved_instance, saved_title, saved_residual],
        &[same_instance, current_title, residual],
    );
    assert_eq!(outcomes[0], MatchOutcome::Matched { current_index: 0 });
    assert_eq!(outcomes[1], MatchOutcome::Matched { current_index: 1 });
    assert_eq!(outcomes[2], MatchOutcome::Matched { current_index: 2 });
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
fn window_matching_global_instance_pass_prevents_closed_duplicate_theft() {
    let closed = identity(10, 1, 100, "same");
    let survivor = identity(20, 2, 200, "same");
    let current = survivor.clone();

    assert_eq!(
        polterdesk::layout::windows::match_windows(
            &[closed.clone(), survivor.clone()],
            std::slice::from_ref(&current),
        ),
        vec![
            MatchOutcome::Missing,
            MatchOutcome::Matched { current_index: 0 }
        ]
    );
    assert_eq!(
        polterdesk::layout::windows::match_windows(
            &[survivor, closed],
            std::slice::from_ref(&current),
        ),
        vec![
            MatchOutcome::Matched { current_index: 0 },
            MatchOutcome::Missing
        ]
    );
}

#[test]
fn window_matching_global_title_pass_reserves_before_renamed_residual() {
    let saved_renamed = identity(10, 1, 100, "alpha");
    let saved_exact = identity(20, 2, 200, "beta");
    let current_renamed = identity(30, 3, 300, "zeta");
    let current_exact = identity(40, 4, 400, "beta");

    let first = polterdesk::layout::windows::match_windows(
        &[saved_renamed.clone(), saved_exact.clone()],
        &[current_renamed.clone(), current_exact.clone()],
    );
    let permuted = polterdesk::layout::windows::match_windows(
        &[saved_exact, saved_renamed],
        &[current_exact, current_renamed],
    );

    assert_eq!(
        first,
        vec![
            MatchOutcome::Matched { current_index: 0 },
            MatchOutcome::Matched { current_index: 1 },
        ]
    );
    assert_eq!(
        permuted,
        vec![
            MatchOutcome::Matched { current_index: 0 },
            MatchOutcome::Matched { current_index: 1 },
        ]
    );
}

#[test]
fn window_matching_all_renamed_duplicates_are_ambiguous_across_orders_and_hwnds() {
    let saved_alpha = identity(10, 1, 100, "alpha");
    let saved_beta = identity(20, 2, 200, "beta");
    let current_gamma = identity(300, 30, 3000, "gamma");
    let current_delta = identity(400, 40, 4000, "delta");

    for saved in [
        vec![saved_alpha.clone(), saved_beta.clone()],
        vec![saved_beta.clone(), saved_alpha.clone()],
    ] {
        for current in [
            vec![current_gamma.clone(), current_delta.clone()],
            vec![current_delta.clone(), current_gamma.clone()],
        ] {
            assert_eq!(
                polterdesk::layout::windows::match_windows(&saved, &current),
                vec![MatchOutcome::Ambiguous, MatchOutcome::Ambiguous]
            );
        }
    }
}

#[test]
fn window_revalidation_rejects_hwnd_reuse_but_tolerates_title_changes() {
    let expected = identity(99, 44, 1234, "original");
    assert!(revalidated_window_identity_matches(&expected, &expected));

    // Browsers, chat apps and terminals retitle themselves constantly, which also reshuffles
    // the title-sorted ordinals. Neither says anything about which window this is.
    let mut retitled = expected.clone();
    retitled.title = "(1) original".into();
    retitled.ordinal = 1;
    assert!(revalidated_window_identity_matches(&expected, &retitled));

    for reused in [
        WindowIdentity {
            hwnd_hint: 100,
            ..expected.clone()
        },
        WindowIdentity {
            process_id: 45,
            ..expected.clone()
        },
        WindowIdentity {
            process_creation_hint: 1235,
            ..expected.clone()
        },
        WindowIdentity {
            class_name: "OtherWindow".into(),
            ..expected.clone()
        },
    ] {
        assert!(!revalidated_window_identity_matches(&expected, &reused));
    }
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
            exact: Some(ExactPlacement {
                rect: Rect {
                    x: 630,
                    y: 40,
                    width: 1216,
                    height: 916,
                },
                monitor_width: 2560,
                monitor_height: 1440,
                monitor_dpi: 144,
            }),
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
fn window_show_command_never_raises_windows_and_requires_opt_in_for_maximize() {
    let disabled = WindowRestorePolicy::default();
    let enabled = WindowRestorePolicy {
        allow_activating_maximize: true,
    };
    // SW_SHOWNOACTIVATE and SW_SHOWMINNOACTIVE; SW_SHOWNA (8) would raise the window.
    assert_eq!(placement_show_command(1, disabled), Ok(4));
    assert_eq!(placement_show_command(2, disabled), Ok(7));
    assert!(placement_show_command(3, disabled).is_err());
    assert_eq!(placement_show_command(3, enabled), Ok(3));
}

#[test]
fn activating_maximize_is_the_only_focus_and_z_order_exception() {
    let before = PlacementSafetySnapshot {
        foreground_hwnd: 1,
        previous_hwnd: 2,
        next_hwnd: 3,
    };
    let changed = PlacementSafetySnapshot {
        foreground_hwnd: 9,
        previous_hwnd: 8,
        next_hwnd: 7,
    };

    assert!(placement_safety_is_acceptable(3, before, changed));
    assert!(!placement_safety_is_acceptable(8, before, changed));
    assert!(placement_safety_is_acceptable(8, before, before));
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
    indeterminate: Vec<usize>,
    focus_or_z_changed: Vec<usize>,
    unresponsive: Vec<usize>,
    post_identity_mismatch: Vec<usize>,
    placements: Vec<(usize, Rect, u32)>,
}

impl WindowRestoreIo for FakeRestoreIo {
    fn current_windows(&mut self) -> Result<Vec<LiveWindow>, WindowError> {
        Ok(self.windows.clone())
    }
    fn current_monitors(&mut self) -> Result<Vec<LiveMonitor>, WindowError> {
        Ok(self.monitors.clone())
    }

    fn window_responsive(&mut self, current_index: usize) -> Result<bool, WindowError> {
        Ok(!self.unresponsive.contains(&current_index))
    }
    fn set_window_placement(
        &mut self,
        current_index: usize,
        normal_position: Rect,
        show_state: u32,
    ) -> Result<PlacementOutcome, WindowError> {
        if self.rejected.contains(&current_index) {
            return Err(WindowError::AccessDenied(
                "window rejected placement".into(),
            ));
        }
        self.placements
            .push((current_index, normal_position, show_state));
        if self.indeterminate.contains(&current_index) {
            return Ok(PlacementOutcome::Indeterminate(
                "queued placement timed out before late application".into(),
            ));
        }
        if self.focus_or_z_changed.contains(&current_index) {
            return Ok(PlacementOutcome::Indeterminate(
                "placement changed foreground focus or window Z-order".into(),
            ));
        }
        Ok(PlacementOutcome::Verified)
    }

    fn revalidate_window_identity(
        &mut self,
        current_index: usize,
        _expected: &WindowIdentity,
    ) -> Result<bool, WindowError> {
        Ok(!self.post_identity_mismatch.contains(&current_index))
    }
}

impl FakeRestoreIo {
    fn simulate_late_apply(&self) -> bool {
        !self.placements.is_empty()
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
            exact: None,
        },
        monitor: monitor.fingerprint.clone(),
    }
}

#[test]
fn window_restore_skips_maximized_mutation_without_nonactivating_command() {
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
    let report = restore_window_snapshots(&mut io, &[saved], WindowRestorePolicy::default());
    assert_eq!(report.restored_windows, 0);
    assert_eq!(report.skipped_windows.len(), 1);
    assert!(report.skipped_windows[0].reason.contains("opt-in setting"));
    assert!(io.placements.is_empty());
}

#[test]
fn window_restore_reports_async_timeout_as_indeterminate_even_if_it_applies_late() {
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
        indeterminate: vec![0],
        ..Default::default()
    };

    let report = restore_window_snapshots(&mut io, &[saved], WindowRestorePolicy::default());

    assert_eq!(report.restored_windows, 0);
    assert!(report.skipped_windows.is_empty());
    assert_eq!(report.indeterminate_windows.len(), 1);
    assert!(report.indeterminate_windows[0].reason.contains("timed out"));
    assert!(io.simulate_late_apply());
}

#[test]
fn window_restore_does_not_count_focus_or_z_order_change_as_success() {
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
        focus_or_z_changed: vec![0],
        ..Default::default()
    };

    let report = restore_window_snapshots(&mut io, &[saved], WindowRestorePolicy::default());

    assert_eq!(report.restored_windows, 0);
    assert!(report.skipped_windows.is_empty());
    assert_eq!(report.indeterminate_windows.len(), 1);
    assert!(report.indeterminate_windows[0].reason.contains("focus"));
}

#[test]
fn window_restore_skips_unresponsive_window_before_posting_placement() {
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
        unresponsive: vec![0],
        ..Default::default()
    };

    let report = restore_window_snapshots(&mut io, &[saved], WindowRestorePolicy::default());

    assert_eq!(report.restored_windows, 0);
    assert_eq!(report.skipped_windows.len(), 1);
    assert!(report.skipped_windows[0].reason.contains("unresponsive"));
    assert!(io.placements.is_empty());
}

#[test]
fn window_restore_marks_post_success_identity_change_indeterminate() {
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
        post_identity_mismatch: vec![0],
        ..Default::default()
    };

    let report = restore_window_snapshots(&mut io, &[saved], WindowRestorePolicy::default());

    assert_eq!(report.restored_windows, 0);
    assert!(report.skipped_windows.is_empty());
    assert_eq!(report.indeterminate_windows.len(), 1);
    assert!(report.indeterminate_windows[0]
        .reason
        .contains("identity changed"));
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

    let report = restore_window_snapshots(&mut io, &[saved], WindowRestorePolicy::default());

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

    let report = restore_window_snapshots(&mut io, &[saved], WindowRestorePolicy::default());

    assert_eq!(report.restored_windows, 1);
    assert!(io.placements.is_empty());
}

/// The real-world report: two windows snapped side by side on a 2560x1440 monitor at 125%.
/// `normal_position` is what Windows reports for a snapped window: its rectangle from *before*
/// it was snapped, which here covers the entire monitor.
fn snapped_monitor() -> LiveMonitor {
    let bounds = Rect {
        x: 1008,
        y: -1440,
        width: 2560,
        height: 1440,
    };
    monitor("DELL", bounds, bounds, 120)
}

fn snapped_window(identity: WindowIdentity, window_rect: Rect) -> LiveWindow {
    LiveWindow {
        identity,
        window_rect,
        frame_rect: window_rect,
        normal_position: Rect {
            x: 1009,
            y: -1439,
            width: 2558,
            height: 1438,
        },
        owning_monitor_bounds: snapped_monitor().bounds,
        show_state: 1,
        arranged: true,
        dpi: 120,
    }
}

const RIGHT_HALF: Rect = Rect {
    x: 2281,
    y: -1440,
    width: 1294,
    height: 1447,
};
const LEFT_HALF: Rect = Rect {
    x: 1000,
    y: -1440,
    width: 1296,
    height: 1448,
};

#[test]
fn snapped_windows_return_to_their_snapped_rectangles_not_their_presnap_ones() {
    let target = snapped_monitor();
    let left = snapped_window(identity(10, 1, 100, "left"), LEFT_HALF);
    let right = snapped_window(identity(20, 2, 200, "right"), RIGHT_HALF);
    let saved = capture_window_snapshots(
        &[left.clone(), right.clone()],
        std::slice::from_ref(&target),
    )
    .unwrap();

    // Dragging a snapped window unsnaps it, leaving an ordinary floating window.
    let floating = Rect {
        x: 1500,
        y: -1200,
        width: 900,
        height: 700,
    };
    let moved = [left, right].map(|window| LiveWindow {
        window_rect: floating,
        frame_rect: floating,
        normal_position: floating,
        arranged: false,
        ..window
    });
    let mut io = FakeRestoreIo {
        windows: moved.to_vec(),
        monitors: vec![target],
        ..Default::default()
    };
    let report = restore_window_snapshots(&mut io, &saved, WindowRestorePolicy::default());

    assert_eq!(report.restored_windows, 2);
    assert_eq!(
        io.placements
            .iter()
            .map(|(index, rect, _)| (*index, *rect))
            .collect::<Vec<_>>(),
        vec![(0, LEFT_HALF), (1, RIGHT_HALF)]
    );
}

#[test]
fn window_snapped_elsewhere_is_moved_and_released_from_its_old_snap() {
    let target = snapped_monitor();
    let saved = capture_window_snapshots(
        &[snapped_window(identity(10, 1, 100, "app"), LEFT_HALF)],
        std::slice::from_ref(&target),
    )
    .unwrap();
    // Now snapped to the other half: the pre-snap rectangle is unchanged, so comparing only
    // that would wrongly conclude that nothing moved.
    let mut io = FakeRestoreIo {
        windows: vec![snapped_window(identity(10, 1, 100, "app"), RIGHT_HALF)],
        monitors: vec![target],
        ..Default::default()
    };

    restore_window_snapshots(&mut io, &saved, WindowRestorePolicy::default());

    // SW_SHOWNOACTIVATE (4) ends the snap; SW_SHOWNA (8) would leave Windows believing the
    // window is still snapped.
    assert_eq!(io.placements, vec![(0, LEFT_HALF, 4)]);
}

#[test]
fn window_still_snapped_where_it_was_saved_is_left_alone() {
    let target = snapped_monitor();
    let window = snapped_window(identity(10, 1, 100, "app"), LEFT_HALF);
    let saved =
        capture_window_snapshots(std::slice::from_ref(&window), std::slice::from_ref(&target))
            .unwrap();
    let mut io = FakeRestoreIo {
        windows: vec![window],
        monitors: vec![target],
        ..Default::default()
    };

    let report = restore_window_snapshots(&mut io, &saved, WindowRestorePolicy::default());

    assert_eq!(report.restored_windows, 1);
    assert!(io.placements.is_empty());
}

#[test]
fn saved_pixels_are_only_reused_on_a_monitor_with_the_same_size_and_scale() {
    let target = snapped_monitor();
    let window = snapped_window(identity(10, 1, 100, "app"), LEFT_HALF);
    let saved =
        capture_window_snapshots(std::slice::from_ref(&window), std::slice::from_ref(&target))
            .unwrap();
    let rescaled = LiveMonitor { dpi: 240, ..target };
    let mut io = FakeRestoreIo {
        windows: vec![window],
        monitors: vec![rescaled],
        ..Default::default()
    };

    restore_window_snapshots(&mut io, &saved, WindowRestorePolicy::default());

    let (_, rect, _) = io.placements[0];
    assert_eq!((rect.width, rect.height), (2593, 2895));
}

#[test]
fn maximized_window_on_the_wrong_monitor_is_unmaximized_there_before_maximizing() {
    let target = snapped_monitor();
    let elsewhere = monitor(
        "LG",
        Rect {
            x: 0,
            y: 0,
            width: 3840,
            height: 2160,
        },
        Rect {
            x: 0,
            y: 0,
            width: 3840,
            height: 2088,
        },
        144,
    );
    let normal = Rect {
        x: 1200,
        y: -1300,
        width: 1000,
        height: 800,
    };
    let saved_window = LiveWindow {
        normal_position: normal,
        arranged: false,
        show_state: 3,
        ..snapped_window(identity(10, 1, 100, "app"), target.bounds)
    };
    let current = LiveWindow {
        owning_monitor_bounds: elsewhere.bounds,
        window_rect: elsewhere.bounds,
        ..saved_window.clone()
    };
    let monitors = vec![target, elsewhere];
    let saved = capture_window_snapshots(&[saved_window], &monitors).unwrap();
    let mut io = FakeRestoreIo {
        windows: vec![current],
        monitors,
        ..Default::default()
    };

    let report = restore_window_snapshots(
        &mut io,
        &saved,
        WindowRestorePolicy {
            allow_activating_maximize: true,
        },
    );

    // Windows ignores a new monitor for a window that is already maximized.
    assert_eq!(io.placements, vec![(0, normal, 4), (0, normal, 3)]);
    assert_eq!(report.restored_windows, 1);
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
    let report = restore_window_snapshots(
        &mut io,
        &[missing, ambiguous, rejected],
        WindowRestorePolicy::default(),
    );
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

    let report = restore_window_snapshots(&mut io, &[saved], WindowRestorePolicy::default());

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

    let report = restore_window_snapshots(&mut io, &snapshots, WindowRestorePolicy::default());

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
#[ignore = "read-only capture; requires an interactive Windows desktop"]
fn live_windows_window_capture_returns_only_identified_windows() {
    use polterdesk::layout::windows::{WindowBackend, WindowsWindowBackend};
    use windows::Win32::UI::WindowsAndMessaging::{GetDesktopWindow, GetShellWindow};
    let mut backend = WindowsWindowBackend::new();
    let windows = backend.capture().unwrap();
    let shell = unsafe { GetShellWindow() }.0 as usize as u64;
    let desktop = unsafe { GetDesktopWindow() }.0 as usize as u64;
    assert!(windows
        .iter()
        .all(|window| !window.identity.executable_path.is_empty()
            && !window.identity.class_name.is_empty()
            && window.geometry.dpi != 0
            && !is_shell_or_system_window(ShellWindowFacts {
                hwnd_hint: window.identity.hwnd_hint,
                shell_hwnd_hint: shell,
                desktop_hwnd_hint: desktop,
                process_id: window.identity.process_id,
                executable_path: &window.identity.executable_path,
                class_name: &window.identity.class_name,
            })));
}

#[cfg(windows)]
#[test]
#[ignore = "read-only geometry precondition; requires an interactive Windows desktop"]
fn live_windows_window_capture_returns_well_formed_geometry() {
    use polterdesk::layout::windows::{WindowBackend, WindowsWindowBackend};
    let mut backend = WindowsWindowBackend::new();
    let windows = backend.capture().unwrap();
    assert!(
        !windows.is_empty(),
        "open an ordinary desktop window before running this read-only precondition check"
    );
    assert!(windows.iter().all(|window| window.geometry.width > 0
        && window.geometry.height > 0
        && window.geometry.dpi > 0
        && !window.monitor.edid_hash.is_empty()));
}
