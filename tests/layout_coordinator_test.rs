use polterdesk::layout::coordinator::{
    AutoRestoreCoordinator, AutoRestoreDecision, ObservedTopology, TopologyObservation,
    AUTO_RESTORE_DEBOUNCE, TOPOLOGY_STABLE_INTERVAL,
};
use polterdesk::layout::{DisplayEntry, DisplaySnapshot, MonitorFingerprint, Rect};
use std::time::Duration;

fn millis(value: u64) -> Duration {
    Duration::from_millis(value)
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

fn connected(snapshot: &DisplaySnapshot) -> Vec<MonitorFingerprint> {
    snapshot
        .entries
        .iter()
        .map(|entry| entry.monitor.clone())
        .collect()
}

#[test]
fn layout_coordinator_restarts_debounce_and_requires_two_stable_reads() {
    let mut coordinator = AutoRestoreCoordinator::new();
    let first = topology(vec![entry("A", 0, true)]);
    let changed = topology(vec![entry("A", 100, true)]);

    coordinator.topology_changed(millis(0));
    assert_eq!(coordinator.next_deadline(), Some(AUTO_RESTORE_DEBOUNCE));
    assert_eq!(
        coordinator.record_read(millis(1499), first.clone(), connected(&first)),
        TopologyObservation::NotDue
    );

    coordinator.topology_changed(millis(1000));
    assert_eq!(coordinator.next_deadline(), Some(millis(2500)));
    assert_eq!(
        coordinator.record_read(millis(2499), first.clone(), connected(&first)),
        TopologyObservation::NotDue
    );
    assert_eq!(
        coordinator.record_read(millis(2500), first.clone(), connected(&first)),
        TopologyObservation::FirstReadRecorded
    );
    assert_eq!(
        coordinator.next_deadline(),
        Some(millis(2500) + TOPOLOGY_STABLE_INTERVAL)
    );

    assert_eq!(
        coordinator.record_read(millis(3000), changed.clone(), connected(&changed)),
        TopologyObservation::Unstable
    );
    assert_eq!(
        coordinator.record_read(millis(3500), changed.clone(), connected(&changed)),
        TopologyObservation::Stable(ObservedTopology::from_snapshot(changed))
    );
    assert_eq!(coordinator.next_deadline(), None);
}

#[test]
fn layout_coordinator_stability_is_canonical_across_path_order() {
    let mut coordinator = AutoRestoreCoordinator::new();
    let ordered = topology(vec![entry("A", 0, true), entry("B", 1920, false)]);
    let reversed = topology(vec![entry("B", 1920, false), entry("A", 0, true)]);

    coordinator.topology_changed(millis(0));
    assert_eq!(
        coordinator.record_read(AUTO_RESTORE_DEBOUNCE, ordered.clone(), connected(&ordered)),
        TopologyObservation::FirstReadRecorded
    );
    assert!(matches!(
        coordinator.record_read(
            AUTO_RESTORE_DEBOUNCE + TOPOLOGY_STABLE_INTERVAL,
            reversed.clone(),
            connected(&reversed),
        ),
        TopologyObservation::Stable(_)
    ));
}

#[test]
fn layout_coordinator_exact_set_gates_missing_extra_and_canonical_noop() {
    let saved = topology(vec![entry("A", 0, true), entry("B", 1920, false)]);
    let missing = ObservedTopology::from_snapshot(topology(vec![entry("A", 0, true)]));
    let extra = ObservedTopology::from_snapshot(topology(vec![
        entry("A", 0, true),
        entry("B", 1920, false),
        entry("C", 3840, false),
    ]));
    let matching = ObservedTopology::from_snapshot(topology(vec![
        entry("B", 1920, false),
        entry("A", 0, true),
    ]));

    let mut coordinator = AutoRestoreCoordinator::new();
    assert_eq!(
        coordinator.evaluate(&missing, &saved),
        AutoRestoreDecision::WaitingForMonitors { missing: 1 }
    );
    assert_eq!(
        coordinator.evaluate(&extra, &saved),
        AutoRestoreDecision::ExtraMonitors { extra: 1 }
    );
    assert_eq!(
        coordinator.evaluate(&matching, &saved),
        AutoRestoreDecision::AlreadyMatching
    );
}

#[test]
fn layout_coordinator_uses_connected_set_when_a_saved_monitor_is_inactive() {
    let saved = topology(vec![entry("A", 0, true), entry("B", 1920, false)]);
    let active = topology(vec![entry("A", 0, true)]);
    let exact_connected = ObservedTopology::from_snapshot_and_monitors(
        active.clone(),
        vec![monitor("A"), monitor("B")],
    );
    let extra_connected = ObservedTopology::from_snapshot_and_monitors(
        active,
        vec![monitor("A"), monitor("B"), monitor("C")],
    );

    let mut coordinator = AutoRestoreCoordinator::new();
    assert_eq!(
        coordinator.evaluate(&exact_connected, &saved),
        AutoRestoreDecision::Restore
    );
    assert_eq!(
        coordinator.evaluate(&extra_connected, &saved),
        AutoRestoreDecision::ExtraMonitors { extra: 1 }
    );
}

#[test]
fn layout_coordinator_connected_set_changes_reset_the_attempt_latch() {
    let saved = topology(vec![entry("A", 0, true), entry("B", 1920, false)]);
    let active = topology(vec![entry("A", 0, true)]);
    let connected = ObservedTopology::from_snapshot_and_monitors(
        active.clone(),
        vec![monitor("A"), monitor("B")],
    );
    let disconnected = ObservedTopology::from_snapshot_and_monitors(active, vec![monitor("A")]);
    let mut coordinator = AutoRestoreCoordinator::new();

    assert_eq!(
        coordinator.evaluate(&connected, &saved),
        AutoRestoreDecision::Restore
    );
    assert_eq!(
        coordinator.evaluate(&connected, &saved),
        AutoRestoreDecision::AlreadyAttempted
    );
    assert_eq!(
        coordinator.evaluate(&disconnected, &saved),
        AutoRestoreDecision::WaitingForMonitors { missing: 1 }
    );
    assert_eq!(
        coordinator.evaluate(&connected, &saved),
        AutoRestoreDecision::Restore
    );
}

#[test]
fn layout_coordinator_attempts_once_per_observed_hash_until_topology_changes() {
    let saved = topology(vec![entry("A", 0, true)]);
    let displaced = ObservedTopology::from_snapshot(topology(vec![entry("A", 100, true)]));
    let other = ObservedTopology::from_snapshot(topology(vec![entry("B", 0, true)]));

    let mut coordinator = AutoRestoreCoordinator::new();
    assert_eq!(
        coordinator.evaluate(&displaced, &saved),
        AutoRestoreDecision::Restore
    );
    assert_eq!(
        coordinator.evaluate(&displaced, &saved),
        AutoRestoreDecision::AlreadyAttempted
    );
    assert_eq!(
        coordinator.evaluate(&other, &saved),
        AutoRestoreDecision::WaitingForMonitors { missing: 1 }
    );
    assert_eq!(
        coordinator.evaluate(&displaced, &saved),
        AutoRestoreDecision::Restore
    );
}

#[test]
fn layout_coordinator_newly_armed_or_updated_profile_gets_a_fresh_attempt() {
    let saved = topology(vec![entry("A", 0, true)]);
    let displaced = ObservedTopology::from_snapshot(topology(vec![entry("A", 100, true)]));
    let mut coordinator = AutoRestoreCoordinator::new();

    assert_eq!(
        coordinator.evaluate(&displaced, &saved),
        AutoRestoreDecision::Restore
    );
    assert_eq!(
        coordinator.evaluate(&displaced, &saved),
        AutoRestoreDecision::AlreadyAttempted
    );
    coordinator.profile_changed();
    assert_eq!(
        coordinator.evaluate(&displaced, &saved),
        AutoRestoreDecision::Restore
    );
}

#[test]
fn layout_coordinator_suppresses_the_expected_self_generated_topology() {
    let saved = topology(vec![entry("A", 0, true)]);
    let observed = ObservedTopology::from_snapshot(saved.clone());
    let mut coordinator = AutoRestoreCoordinator::new();

    coordinator.suppress_next(saved);
    assert_eq!(
        coordinator.evaluate(&observed, &observed.snapshot),
        AutoRestoreDecision::SuppressedSelfEvent
    );
    assert_eq!(
        coordinator.evaluate(&observed, &observed.snapshot),
        AutoRestoreDecision::AlreadyMatching
    );
}

#[test]
fn layout_coordinator_self_suppression_uses_canonical_topology_not_serialized_defaults() {
    let current = topology(vec![entry("A", 0, true)]);
    let mut saved_entry = entry("A", 0, true);
    saved_entry.mode_width = 0;
    saved_entry.mode_height = 0;
    saved_entry.orientation = 0;
    saved_entry.refresh_rate_millihz = 0;
    saved_entry.scaling = 0;
    let saved = topology(vec![saved_entry]);
    let observed = ObservedTopology::from_snapshot(current);
    let mut coordinator = AutoRestoreCoordinator::new();

    coordinator.suppress_next(saved.clone());
    assert_eq!(
        coordinator.evaluate(&observed, &saved),
        AutoRestoreDecision::SuppressedSelfEvent
    );
}
