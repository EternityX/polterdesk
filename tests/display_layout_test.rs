use polterdesk::layout::display::{
    canonical_layout_matches, display_config_flags, monitor_fingerprint_from_edid,
    plan_display_mode, read_path_source_mode_indices, restore_display_topology,
    set_path_mode_indices, source_mode_index_candidates, source_mode_index_from_raw,
    source_mode_index_raw, synthesize_display_path_candidates, synthesize_display_paths,
    target_mode_index_raw, CurrentMonitor, CurrentPath, DisplayConfigIo, DisplayError,
    PathIdentity, RollbackTopology, SynthesizedPath,
};
use polterdesk::layout::{
    match_monitors, validate_extended_layout, DisplayEntry, DisplaySnapshot, MonitorFingerprint,
    Rect, TopologyMutationProvenance, TopologyOutcome,
};
use std::collections::VecDeque;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_PATH_INFO, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_SAVE_TO_DATABASE,
    SDC_USE_SUPPLIED_DISPLAY_CONFIG, SDC_VALIDATE, SDC_VIRTUAL_MODE_AWARE,
    SDC_VIRTUAL_REFRESH_RATE_AWARE,
};
use windows::Win32::Graphics::Gdi::DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE;

fn fingerprint(serial: &str) -> MonitorFingerprint {
    MonitorFingerprint {
        edid_manufacturer: "DEL".into(),
        edid_product: 0x1234,
        edid_serial_text: serial.into(),
        edid_serial_number: 0,
        edid_hash: format!("hash-{serial}"),
        friendly_name: format!("Display {serial}"),
    }
}

fn entry(serial: &str, x: i32, primary: bool) -> DisplayEntry {
    DisplayEntry {
        monitor: fingerprint(serial),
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
        orientation: 0,
        refresh_rate_millihz: 60_000,
        scaling: 2,
        dpi_relative_step: Some(1),
    }
}

fn path(adapter: i64, source: u32, target: u32, available: bool) -> CurrentPath {
    CurrentPath {
        identity: PathIdentity {
            adapter_id: adapter,
            source_id: source,
            target_id: target,
        },
        available,
        active: false,
    }
}

#[test]
fn display_synthesis_remaps_saved_monitors_to_current_port_ids() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true), entry("B", 1920, false)],
    };
    let current = vec![
        CurrentMonitor {
            fingerprint: fingerprint("B"),
            paths: vec![path(91, 7, 22, true)],
        },
        CurrentMonitor {
            fingerprint: fingerprint("A"),
            paths: vec![path(91, 3, 18, true)],
        },
    ];

    let synthesized = synthesize_display_paths(&saved, &current).unwrap();

    assert_eq!(
        synthesized[0].identity,
        PathIdentity {
            adapter_id: 91,
            source_id: 3,
            target_id: 18
        }
    );
    assert_eq!(synthesized[0].entry.monitor.edid_serial_text, "A");
    assert_eq!(
        synthesized[1].identity,
        PathIdentity {
            adapter_id: 91,
            source_id: 7,
            target_id: 22
        }
    );
}

#[test]
fn display_edid_parser_extracts_stable_identity_and_hash() {
    let mut edid = vec![0u8; 128];
    edid[..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
    // DEL, product 0x1234, numeric serial 0x78563412.
    edid[8..10].copy_from_slice(&[0x10, 0xac]);
    edid[10..12].copy_from_slice(&[0x34, 0x12]);
    edid[12..16].copy_from_slice(&[0x12, 0x34, 0x56, 0x78]);
    edid[54..59].copy_from_slice(&[0, 0, 0, 0xff, 0]);
    edid[59..72].copy_from_slice(b"SERIAL-42   \n");

    let fingerprint = monitor_fingerprint_from_edid(&edid, "Dell U2723QE").unwrap();

    assert_eq!(fingerprint.edid_manufacturer, "DEL");
    assert_eq!(fingerprint.edid_product, 0x1234);
    assert_eq!(fingerprint.edid_serial_number, 0x7856_3412);
    assert_eq!(fingerprint.edid_serial_text, "SERIAL-42");
    assert_eq!(fingerprint.friendly_name, "Dell U2723QE");
    assert_eq!(fingerprint.edid_hash.len(), 64);
    assert!(monitor_fingerprint_from_edid(&edid[..100], "short").is_none());
}

#[test]
fn display_mode_plan_keeps_source_geometry_and_omits_physical_target_timing() {
    let mut saved = entry("A", 0, true);
    saved.mode_width = 1920;
    saved.mode_height = 1080;
    saved.scaling = 3; // stretched GPU scaling onto any cofunctional target timing
    saved.orientation = 2;
    saved.refresh_rate_millihz = 59_940;

    let plan = plan_display_mode(&saved).unwrap();

    assert_eq!((plan.source_width, plan.source_height), (1920, 1080));
    assert_eq!(plan.rotation, 2);
    assert_eq!(plan.scaling, Some(3));
    assert_eq!(plan.path_refresh.unwrap().numerator, 2_997);
    assert_eq!(plan.path_refresh.unwrap().denominator, 50);
    assert!(!plan.supplies_target_mode);

    saved.orientation = 4;
    assert_eq!(plan_display_mode(&saved).unwrap().rotation, 4);
}

#[test]
fn display_mode_plan_does_not_conflate_virtual_refresh_with_physical_signal() {
    let mut saved = entry("A", 0, true);
    saved.refresh_rate_millihz = 60_000; // virtual path refresh
    let unrelated_physical_refresh_millihz = 120_000;

    let plan = plan_display_mode(&saved).unwrap();

    assert_eq!(plan.path_refresh.unwrap().numerator, 60);
    assert_eq!(plan.path_refresh.unwrap().denominator, 1);
    assert_ne!(
        saved.refresh_rate_millihz,
        unrelated_physical_refresh_millihz
    );
    assert!(!plan.supplies_target_mode);
}

#[test]
fn display_config_flags_relax_synthesized_modes_but_keep_raw_rollback_strict() {
    let validate = display_config_flags(true, true, false, true);
    let synthesized_apply = display_config_flags(true, true, true, true);
    let raw_rollback = display_config_flags(true, true, true, false);
    let awareness = SDC_VIRTUAL_MODE_AWARE.0 | SDC_VIRTUAL_REFRESH_RATE_AWARE.0;
    assert_eq!(
        validate,
        SDC_USE_SUPPLIED_DISPLAY_CONFIG.0 | SDC_VALIDATE.0 | SDC_ALLOW_CHANGES.0 | awareness
    );
    assert_eq!(
        synthesized_apply,
        SDC_USE_SUPPLIED_DISPLAY_CONFIG.0
            | SDC_APPLY.0
            | SDC_SAVE_TO_DATABASE.0
            | SDC_ALLOW_CHANGES.0
            | awareness
    );
    assert_eq!(
        raw_rollback,
        SDC_USE_SUPPLIED_DISPLAY_CONFIG.0 | SDC_APPLY.0 | SDC_SAVE_TO_DATABASE.0 | awareness
    );
}

#[test]
fn display_mode_indices_use_each_paths_virtual_support_flag() {
    let ordinary_flags = 0;
    let virtual_flags = DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE;

    assert_eq!(source_mode_index_raw(ordinary_flags, 7).unwrap(), 7);
    assert_eq!(source_mode_index_from_raw(ordinary_flags, 7), 7);

    let packed = source_mode_index_raw(virtual_flags, 7).unwrap();
    assert_eq!(packed & 0xffff, u32::from(u16::MAX));
    assert_eq!(source_mode_index_from_raw(virtual_flags, packed), 7);

    assert_eq!(
        target_mode_index_raw(ordinary_flags, None).unwrap(),
        u32::MAX
    );
    assert_eq!(
        target_mode_index_raw(virtual_flags, None).unwrap(),
        u32::MAX
    );
    assert_ne!(source_mode_index_from_raw(ordinary_flags, packed), 7);
}

#[test]
fn display_mode_index_fallback_requires_virtual_aware_query_and_exact_sentinel_shape() {
    // Observed from QDC_VIRTUAL_MODE_AWARE on Windows 11: ACTIVE only, but packed 1:FFFF.
    assert_eq!(
        source_mode_index_candidates(true, 0, 0x0001_ffff),
        [Some(0x0001_ffff), Some(1)]
    );
    assert_eq!(
        source_mode_index_candidates(false, 0, 0x0001_ffff),
        [Some(0x0001_ffff), None]
    );
    assert_eq!(
        source_mode_index_candidates(true, DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE, 0x0001_ffff),
        [Some(1), None]
    );
    assert_eq!(source_mode_index_candidates(true, 0, 7), [Some(7), None]);
}

#[test]
fn display_mixed_raw_paths_read_and_write_their_own_union_layouts() {
    let mut ordinary = DISPLAYCONFIG_PATH_INFO {
        flags: 0,
        ..Default::default()
    };
    ordinary.sourceInfo.Anonymous.modeInfoIdx = 7;
    let mut virtual_path = DISPLAYCONFIG_PATH_INFO {
        flags: DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE,
        ..Default::default()
    };
    virtual_path.sourceInfo.Anonymous.modeInfoIdx = 0x0003_ffff;

    assert_eq!(
        read_path_source_mode_indices(false, &ordinary),
        [Some(7), None]
    );
    assert_eq!(
        read_path_source_mode_indices(true, &virtual_path),
        [Some(3), None]
    );

    set_path_mode_indices(&mut ordinary, 11, None).unwrap();
    set_path_mode_indices(&mut virtual_path, 13, None).unwrap();
    assert_eq!(unsafe { ordinary.sourceInfo.Anonymous.modeInfoIdx }, 11);
    assert_eq!(
        unsafe { ordinary.targetInfo.Anonymous.modeInfoIdx },
        u32::MAX
    );
    assert_eq!(
        unsafe { virtual_path.sourceInfo.Anonymous.modeInfoIdx },
        0x000d_ffff
    );
    assert_eq!(
        unsafe { virtual_path.targetInfo.Anonymous.modeInfoIdx },
        u32::MAX
    );
}

#[test]
fn display_synthesis_requires_exact_monitor_set() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true), entry("B", 1920, false)],
    };
    let missing = vec![CurrentMonitor {
        fingerprint: fingerprint("A"),
        paths: vec![path(1, 0, 0, true)],
    }];
    let extra = vec![
        CurrentMonitor {
            fingerprint: fingerprint("A"),
            paths: vec![path(1, 0, 0, true)],
        },
        CurrentMonitor {
            fingerprint: fingerprint("B"),
            paths: vec![path(1, 1, 1, true)],
        },
        CurrentMonitor {
            fingerprint: fingerprint("C"),
            paths: vec![path(1, 2, 2, true)],
        },
    ];

    assert!(matches!(
        synthesize_display_paths(&saved, &missing),
        Err(DisplayError::MonitorSet(_))
    ));
    assert!(matches!(
        synthesize_display_paths(&saved, &extra),
        Err(DisplayError::MonitorSet(_))
    ));
}

#[test]
fn display_synthesis_rejects_unavailable_or_source_colliding_paths() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true), entry("B", 1920, false)],
    };
    let unavailable = vec![
        CurrentMonitor {
            fingerprint: fingerprint("A"),
            paths: vec![path(1, 0, 0, false)],
        },
        CurrentMonitor {
            fingerprint: fingerprint("B"),
            paths: vec![path(1, 1, 1, true)],
        },
    ];
    let colliding = vec![
        CurrentMonitor {
            fingerprint: fingerprint("A"),
            paths: vec![path(1, 4, 0, true)],
        },
        CurrentMonitor {
            fingerprint: fingerprint("B"),
            paths: vec![path(1, 4, 1, true)],
        },
    ];

    assert!(matches!(
        synthesize_display_paths(&saved, &unavailable),
        Err(DisplayError::NoViablePath { saved_index: 0 })
    ));
    assert!(matches!(
        synthesize_display_paths(&saved, &colliding),
        Err(DisplayError::NoUniqueSourceAssignment)
    ));
}

#[test]
fn display_synthesis_enumerates_deterministic_bounded_unique_source_candidates() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true), entry("B", 1920, false)],
    };
    let mut active_a = path(1, 0, 10, true);
    active_a.active = true;
    let current = vec![
        CurrentMonitor {
            fingerprint: fingerprint("A"),
            paths: vec![path(1, 2, 12, true), active_a],
        },
        CurrentMonitor {
            fingerprint: fingerprint("B"),
            paths: vec![path(1, 1, 11, true), path(1, 3, 13, true)],
        },
    ];

    let candidates = synthesize_display_path_candidates(&saved, &current).unwrap();

    assert_eq!(candidates.len(), 4);
    assert_eq!(candidates[0][0].identity.source_id, 0);
    assert_eq!(candidates[0][1].identity.source_id, 1);
    assert_eq!(candidates[1][0].identity.source_id, 0);
    assert_eq!(candidates[1][1].identity.source_id, 3);
    assert_eq!(candidates[2][0].identity.source_id, 2);
}

#[test]
fn display_canonical_comparison_ignores_order_and_transient_capture_ids() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true), entry("B", 1920, false)],
    };
    let mut current_b = entry("B", 1920, false);
    current_b.capture_source_key = Some("adapter:99/source:7".into());
    let mut current_a = entry("A", 0, true);
    current_a.capture_source_key = Some("adapter:12/source:3".into());
    let reordered = DisplaySnapshot {
        entries: vec![current_b.clone(), current_a],
    };

    assert!(canonical_layout_matches(&saved, &reordered));
    let mut changed_scaling = current_b.clone();
    changed_scaling.scaling = 3;
    assert!(!canonical_layout_matches(
        &saved,
        &DisplaySnapshot {
            entries: vec![changed_scaling, entry("A", 0, true)],
        }
    ));
    let mut changed_dpi = current_b.clone();
    changed_dpi.dpi_relative_step = Some(-1);
    assert!(canonical_layout_matches(
        &saved,
        &DisplaySnapshot {
            entries: vec![changed_dpi, entry("A", 0, true)],
        }
    ));
    current_b.bounds.x = 1919;
    assert!(!canonical_layout_matches(
        &saved,
        &DisplaySnapshot {
            entries: vec![current_b, entry("A", 0, true)],
        }
    ));
}

#[test]
fn display_canonical_comparison_normalizes_defaulted_restore_fields() {
    let mut saved_entry = entry("A", 0, true);
    saved_entry.mode_width = 0;
    saved_entry.mode_height = 0;
    saved_entry.orientation = 0;
    saved_entry.scaling = 0;
    saved_entry.refresh_rate_millihz = 0;
    let saved = DisplaySnapshot {
        entries: vec![saved_entry],
    };
    let mut actual_entry = entry("A", 0, true);
    actual_entry.orientation = 1;
    actual_entry.scaling = 3;
    actual_entry.refresh_rate_millihz = 59_940;
    let actual = DisplaySnapshot {
        entries: vec![actual_entry],
    };

    assert!(canonical_layout_matches(&saved, &actual));
}

struct FakeConfigIo {
    events: Vec<&'static str>,
    rollback_capture: Result<RollbackTopology<u32>, DisplayError>,
    current_result: Result<Vec<CurrentMonitor>, DisplayError>,
    validate_results: VecDeque<Result<(), DisplayError>>,
    accepted_candidate: Option<Vec<PathIdentity>>,
    apply_result: Result<(), DisplayError>,
    applied_candidate: Option<Vec<PathIdentity>>,
    capture_results: VecDeque<Result<DisplaySnapshot, DisplayError>>,
    rollback_result: Result<(), DisplayError>,
    capture_count: usize,
}

impl Default for FakeConfigIo {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            rollback_capture: Ok(RollbackTopology {
                raw: 42,
                canonical: DisplaySnapshot::default(),
            }),
            current_result: Ok(Vec::new()),
            validate_results: VecDeque::new(),
            accepted_candidate: None,
            apply_result: Ok(()),
            applied_candidate: None,
            capture_results: VecDeque::new(),
            rollback_result: Ok(()),
            capture_count: 0,
        }
    }
}

fn path_ids(paths: &[SynthesizedPath]) -> Vec<PathIdentity> {
    paths.iter().map(|path| path.identity).collect()
}

fn restore_io(saved: &DisplaySnapshot, rollback: DisplaySnapshot) -> FakeConfigIo {
    FakeConfigIo {
        rollback_capture: Ok(RollbackTopology {
            raw: 42,
            canonical: rollback,
        }),
        current_result: Ok(vec![CurrentMonitor {
            fingerprint: saved.entries[0].monitor.clone(),
            paths: vec![path(8, 4, 9, true)],
        }]),
        ..Default::default()
    }
}

impl DisplayConfigIo for FakeConfigIo {
    type RawTopology = u32;

    fn capture_rollback_topology(
        &mut self,
    ) -> Result<RollbackTopology<Self::RawTopology>, DisplayError> {
        self.events.push("capture_rollback");
        self.rollback_capture.clone()
    }

    fn query_all_current_monitors(&mut self) -> Result<Vec<CurrentMonitor>, DisplayError> {
        self.events.push("query_all");
        self.current_result.clone()
    }

    fn validate(&mut self, paths: &[SynthesizedPath]) -> Result<(), DisplayError> {
        self.events.push("validate");
        let result = self.validate_results.pop_front().unwrap_or(Ok(()));
        if result.is_ok() {
            self.accepted_candidate = Some(path_ids(paths));
        }
        result
    }

    fn apply_and_save(&mut self, paths: &[SynthesizedPath]) -> Result<(), DisplayError> {
        self.events.push("apply");
        let ids = path_ids(paths);
        if self.accepted_candidate.as_ref() != Some(&ids) {
            return Err(DisplayError::Platform(
                "applied candidate was not the validated candidate".into(),
            ));
        }
        self.applied_candidate = Some(ids);
        self.apply_result.clone()
    }

    fn capture_canonical_active(&mut self) -> Result<DisplaySnapshot, DisplayError> {
        self.capture_count += 1;
        self.events.push(if self.capture_count == 1 {
            "verify_apply"
        } else {
            "verify_rollback"
        });
        self.capture_results
            .pop_front()
            .unwrap_or_else(|| Err(DisplayError::Platform("unexpected canonical query".into())))
    }

    fn rollback(&mut self, _topology: &Self::RawTopology) -> Result<(), DisplayError> {
        self.events.push("rollback");
        self.rollback_result.clone()
    }
}

#[test]
fn display_restore_exact_noop_does_not_validate_or_apply() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true)],
    };
    let mut io = restore_io(&saved, saved.clone());

    let report = restore_display_topology(&mut io, &saved);

    assert_eq!(report.topology, TopologyOutcome::AlreadyMatching);
    assert_eq!(
        report.topology_mutation,
        TopologyMutationProvenance::ProvenUnchanged
    );
    assert_eq!(io.events, ["capture_rollback"]);
}

#[test]
fn display_restore_validates_applies_verifies_then_rolls_back_on_mismatch() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true)],
    };
    let mut wrong = entry("A", 0, true);
    wrong.bounds.width = 1280;
    let rollback = DisplaySnapshot {
        entries: vec![wrong.clone()],
    };
    let mut io = restore_io(&saved, rollback.clone());
    io.capture_results = VecDeque::from([
        Ok(DisplaySnapshot {
            entries: vec![wrong],
        }),
        Ok(rollback),
    ]);

    let report = restore_display_topology(&mut io, &saved);

    assert_eq!(report.topology, TopologyOutcome::RolledBack);
    assert_eq!(
        io.events,
        vec![
            "capture_rollback",
            "query_all",
            "validate",
            "apply",
            "verify_apply",
            "rollback",
            "verify_rollback"
        ]
    );
    assert!(report
        .warnings
        .iter()
        .any(|warning| warning.contains("mismatch")));
}

#[test]
fn display_restore_records_post_apply_and_rollback_failures() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true)],
    };
    let mut wrong = entry("A", 0, true);
    wrong.bounds.width = 1280;
    let rollback = DisplaySnapshot {
        entries: vec![wrong.clone()],
    };
    let mut io = restore_io(&saved, rollback);
    io.capture_results = VecDeque::from([Ok(DisplaySnapshot {
        entries: vec![wrong],
    })]);
    io.rollback_result = Err(DisplayError::Platform("rollback rejected".into()));

    let report = restore_display_topology(&mut io, &saved);

    let TopologyOutcome::Failed(message) = report.topology else {
        panic!("expected failed outcome");
    };
    assert_eq!(
        report.topology_mutation,
        TopologyMutationProvenance::AttemptedOrUnknown
    );
    assert!(message.contains("verification mismatch"));
    assert!(message.contains("rollback rejected"));
}

#[test]
fn display_restore_validates_candidates_until_one_succeeds_and_applies_that_candidate() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true)],
    };
    let mut rollback_entry = entry("A", 0, true);
    rollback_entry.bounds.width = 1280;
    let mut io = restore_io(
        &saved,
        DisplaySnapshot {
            entries: vec![rollback_entry],
        },
    );
    io.current_result = Ok(vec![CurrentMonitor {
        fingerprint: fingerprint("A"),
        paths: vec![path(8, 4, 9, true), path(8, 7, 12, true)],
    }]);
    io.validate_results = VecDeque::from([
        Err(DisplayError::Platform("candidate one rejected".into())),
        Ok(()),
    ]);
    io.capture_results = VecDeque::from([Ok(saved.clone())]);

    let report = restore_display_topology(&mut io, &saved);

    assert_eq!(report.topology, TopologyOutcome::Applied);
    assert_eq!(
        io.events
            .iter()
            .filter(|event| **event == "validate")
            .count(),
        2
    );
    assert_eq!(io.applied_candidate.unwrap()[0].source_id, 7);
}

#[test]
fn display_restore_reports_when_all_candidates_fail_validation() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true)],
    };
    let mut rollback_entry = entry("A", 0, true);
    rollback_entry.bounds.width = 1280;
    let mut io = restore_io(
        &saved,
        DisplaySnapshot {
            entries: vec![rollback_entry],
        },
    );
    io.current_result = Ok(vec![CurrentMonitor {
        fingerprint: fingerprint("A"),
        paths: vec![path(8, 4, 9, true), path(8, 7, 12, true)],
    }]);
    io.validate_results = VecDeque::from([
        Err(DisplayError::Platform("first invalid".into())),
        Err(DisplayError::Platform("second invalid".into())),
    ]);

    let report = restore_display_topology(&mut io, &saved);

    let TopologyOutcome::Failed(message) = report.topology else {
        panic!("expected failed outcome");
    };
    assert_eq!(
        report.topology_mutation,
        TopologyMutationProvenance::ProvenUnchanged
    );
    assert!(message.contains("all 2 display path candidates failed validation"));
    assert!(!io.events.contains(&"apply"));
}

#[test]
fn display_restore_verifies_rollback_query_and_canonical_state() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true)],
    };
    let mut rollback_entry = entry("A", 0, true);
    rollback_entry.bounds.width = 1280;
    let rollback = DisplaySnapshot {
        entries: vec![rollback_entry.clone()],
    };
    let mut post_apply = entry("A", 0, true);
    post_apply.bounds.width = 1600;

    for rollback_verification in [
        Err(DisplayError::Platform("rollback query failed".into())),
        Ok(DisplaySnapshot {
            entries: vec![post_apply.clone()],
        }),
    ] {
        let mut io = restore_io(&saved, rollback.clone());
        io.capture_results = VecDeque::from([
            Ok(DisplaySnapshot {
                entries: vec![post_apply.clone()],
            }),
            rollback_verification,
        ]);

        let report = restore_display_topology(&mut io, &saved);

        let TopologyOutcome::Failed(message) = report.topology else {
            panic!("expected rollback verification failure");
        };
        assert!(message.contains("rollback verification"));
        assert_eq!(io.events.last(), Some(&"verify_rollback"));
    }
}

#[test]
fn display_restore_covers_preapply_failure_branches_without_later_calls() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true)],
    };
    let mut rollback_entry = entry("A", 0, true);
    rollback_entry.bounds.width = 1280;
    let rollback = DisplaySnapshot {
        entries: vec![rollback_entry],
    };

    let mut rollback_failure = restore_io(&saved, rollback.clone());
    rollback_failure.rollback_capture = Err(DisplayError::Platform("snapshot failed".into()));
    assert!(matches!(
        restore_display_topology(&mut rollback_failure, &saved).topology,
        TopologyOutcome::Failed(_)
    ));
    assert_eq!(rollback_failure.events, vec!["capture_rollback"]);

    let mut query_failure = restore_io(&saved, rollback.clone());
    query_failure.current_result = Err(DisplayError::Platform("all paths failed".into()));
    assert!(matches!(
        restore_display_topology(&mut query_failure, &saved).topology,
        TopologyOutcome::Skipped(_)
    ));
    assert_eq!(query_failure.events, vec!["capture_rollback", "query_all"]);

    let mut apply_failure = restore_io(&saved, rollback);
    apply_failure.apply_result = Err(DisplayError::Platform("apply rejected".into()));
    assert!(matches!(
        restore_display_topology(&mut apply_failure, &saved),
        polterdesk::layout::RestoreReport {
            topology: TopologyOutcome::Failed(_),
            topology_mutation: TopologyMutationProvenance::AttemptedOrUnknown,
            ..
        }
    ));
    assert_eq!(
        apply_failure.events,
        vec!["capture_rollback", "query_all", "validate", "apply"]
    );
}

#[test]
fn display_restore_covers_verification_query_failure_and_success() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true)],
    };
    let mut rollback_entry = entry("A", 0, true);
    rollback_entry.bounds.width = 1280;
    let rollback = DisplaySnapshot {
        entries: vec![rollback_entry],
    };

    let mut query_failure = restore_io(&saved, rollback.clone());
    query_failure.capture_results = VecDeque::from([
        Err(DisplayError::Platform("verify query failed".into())),
        Ok(rollback.clone()),
    ]);
    assert_eq!(
        restore_display_topology(&mut query_failure, &saved).topology,
        TopologyOutcome::RolledBack
    );
    assert_eq!(query_failure.events.last(), Some(&"verify_rollback"));

    let mut success = restore_io(&saved, rollback);
    success.capture_results = VecDeque::from([Ok(saved.clone())]);
    assert_eq!(
        restore_display_topology(&mut success, &saved).topology,
        TopologyOutcome::Applied
    );
    assert!(!success.events.contains(&"rollback"));
}

#[test]
fn display_restore_successfully_verifies_defaulted_fields() {
    let mut requested = entry("A", 0, true);
    requested.mode_width = 0;
    requested.mode_height = 0;
    requested.orientation = 0;
    requested.scaling = 0;
    requested.refresh_rate_millihz = 0;
    let saved = DisplaySnapshot {
        entries: vec![requested],
    };
    let mut rollback_entry = entry("A", 0, true);
    rollback_entry.bounds.width = 1280;
    let mut io = restore_io(
        &saved,
        DisplaySnapshot {
            entries: vec![rollback_entry],
        },
    );
    io.capture_results = VecDeque::from([Ok(DisplaySnapshot {
        entries: vec![entry("A", 0, true)],
    })]);

    assert_eq!(
        restore_display_topology(&mut io, &saved).topology,
        TopologyOutcome::Applied
    );
}

#[cfg(windows)]
#[test]
#[ignore = "read-only capture; requires an interactive Windows desktop"]
fn live_windows_display_capture_returns_valid_extended_snapshot() {
    use polterdesk::layout::display::{DisplayBackend, WindowsDisplayBackend};

    let mut backend = WindowsDisplayBackend::new();
    let capture = backend.capture(false).unwrap();
    assert!(!capture.snapshot.entries.is_empty());
    validate_extended_layout(&capture.snapshot.entries).unwrap();
}

#[cfg(windows)]
#[test]
#[ignore = "read-only identity precondition; requires an interactive Windows desktop"]
fn live_windows_display_capture_has_unambiguous_monitor_identities() {
    use polterdesk::layout::display::{DisplayBackend, WindowsDisplayBackend};

    let mut backend = WindowsDisplayBackend::new();
    let capture = backend.capture(false).unwrap();
    let fingerprints: Vec<_> = capture
        .snapshot
        .entries
        .iter()
        .map(|entry| entry.monitor.clone())
        .collect();
    match_monitors(&fingerprints, &fingerprints).unwrap();
}
