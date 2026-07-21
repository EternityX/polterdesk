use polterdesk::layout::display::{
    canonical_layout_matches, monitor_fingerprint_from_edid, restore_display_topology,
    synthesize_display_paths, CurrentMonitor, CurrentPath, DisplayConfigIo, DisplayError,
    PathIdentity, RollbackTopology,
};
use polterdesk::layout::{
    DisplayEntry, DisplaySnapshot, MonitorFingerprint, Rect, TopologyOutcome,
};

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

struct FakeConfigIo {
    events: Vec<&'static str>,
    rollback_snapshot: DisplaySnapshot,
    current: Vec<CurrentMonitor>,
    after_apply: Result<DisplaySnapshot, DisplayError>,
    rollback_result: Result<(), DisplayError>,
}

impl Default for FakeConfigIo {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            rollback_snapshot: DisplaySnapshot::default(),
            current: Vec::new(),
            after_apply: Ok(DisplaySnapshot::default()),
            rollback_result: Ok(()),
        }
    }
}

impl DisplayConfigIo for FakeConfigIo {
    type RawTopology = u32;

    fn capture_rollback_topology(
        &mut self,
    ) -> Result<RollbackTopology<Self::RawTopology>, DisplayError> {
        self.events.push("capture_rollback");
        Ok(RollbackTopology {
            raw: 42,
            canonical: self.rollback_snapshot.clone(),
        })
    }

    fn query_all_current_monitors(&mut self) -> Result<Vec<CurrentMonitor>, DisplayError> {
        self.events.push("query_all");
        Ok(self.current.clone())
    }

    fn validate(
        &mut self,
        _paths: &[polterdesk::layout::display::SynthesizedPath],
    ) -> Result<(), DisplayError> {
        self.events.push("validate");
        Ok(())
    }

    fn apply_and_save(
        &mut self,
        _paths: &[polterdesk::layout::display::SynthesizedPath],
    ) -> Result<(), DisplayError> {
        self.events.push("apply");
        Ok(())
    }

    fn capture_canonical_active(&mut self) -> Result<DisplaySnapshot, DisplayError> {
        self.events.push("verify");
        self.after_apply.clone()
    }

    fn rollback(&mut self, _topology: &Self::RawTopology) -> Result<(), DisplayError> {
        self.events.push("rollback");
        self.rollback_result.clone()
    }
}

#[test]
fn display_restore_validates_applies_verifies_then_rolls_back_on_mismatch() {
    let saved = DisplaySnapshot {
        entries: vec![entry("A", 0, true)],
    };
    let mut wrong = entry("A", 0, true);
    wrong.bounds.width = 1280;
    let mut io = FakeConfigIo {
        rollback_snapshot: DisplaySnapshot {
            entries: vec![wrong.clone()],
        },
        current: vec![CurrentMonitor {
            fingerprint: fingerprint("A"),
            paths: vec![path(8, 4, 9, true)],
        }],
        after_apply: Ok(DisplaySnapshot {
            entries: vec![wrong],
        }),
        rollback_result: Ok(()),
        ..Default::default()
    };

    let report = restore_display_topology(&mut io, &saved);

    assert_eq!(report.topology, TopologyOutcome::RolledBack);
    assert_eq!(
        io.events,
        vec![
            "capture_rollback",
            "query_all",
            "validate",
            "apply",
            "verify",
            "rollback"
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
    let mut io = FakeConfigIo {
        rollback_snapshot: DisplaySnapshot {
            entries: vec![wrong.clone()],
        },
        current: vec![CurrentMonitor {
            fingerprint: fingerprint("A"),
            paths: vec![path(8, 4, 9, true)],
        }],
        after_apply: Ok(DisplaySnapshot {
            entries: vec![wrong],
        }),
        rollback_result: Err(DisplayError::Platform("rollback rejected".into())),
        ..Default::default()
    };

    let report = restore_display_topology(&mut io, &saved);

    let TopologyOutcome::Failed(message) = report.topology else {
        panic!("expected failed outcome");
    };
    assert!(message.contains("verification mismatch"));
    assert!(message.contains("rollback rejected"));
}

#[cfg(windows)]
#[test]
#[ignore = "requires an interactive Windows desktop and may validate display configuration"]
fn live_windows_display_capture_returns_extended_snapshot() {
    use polterdesk::layout::display::{DisplayBackend, WindowsDisplayBackend};

    let mut backend = WindowsDisplayBackend::new();
    let snapshot = backend.capture(false).unwrap();
    assert!(!snapshot.entries.is_empty());
}

#[cfg(windows)]
#[test]
#[ignore = "requires an interactive Windows desktop; validates a no-op restore"]
fn live_windows_noop_restore_is_already_matching() {
    use polterdesk::layout::display::{DisplayBackend, WindowsDisplayBackend};

    let mut backend = WindowsDisplayBackend::new();
    let snapshot = backend.capture(false).unwrap();
    let report = backend.restore(&snapshot, false);
    assert_eq!(report.topology, TopologyOutcome::AlreadyMatching);
}
