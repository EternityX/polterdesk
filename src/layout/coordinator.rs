//! Pure timing and safety policy for automatic display-layout restoration.

use super::display::canonical_layout_matches;
use super::matching::{match_monitors, MonitorMatchError};
use super::{DisplayEntry, DisplaySnapshot, MonitorFingerprint};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::time::Duration;

pub const AUTO_RESTORE_DEBOUNCE: Duration = Duration::from_millis(1500);
pub const TOPOLOGY_STABLE_INTERVAL: Duration = Duration::from_millis(500);
pub const SELF_EVENT_SUPPRESSION_WINDOW: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedTopology {
    pub hash: String,
    pub snapshot: DisplaySnapshot,
    pub connected_monitors: Vec<MonitorFingerprint>,
}

impl ObservedTopology {
    pub fn from_snapshot(snapshot: DisplaySnapshot) -> Self {
        let connected_monitors = snapshot
            .entries
            .iter()
            .map(|entry| entry.monitor.clone())
            .collect();
        Self::from_snapshot_and_monitors(snapshot, connected_monitors)
    }

    pub fn from_snapshot_and_monitors(
        snapshot: DisplaySnapshot,
        connected_monitors: Vec<MonitorFingerprint>,
    ) -> Self {
        Self {
            hash: observed_topology_hash(&snapshot, &connected_monitors),
            snapshot,
            connected_monitors,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopologyObservation {
    NotDue,
    FirstReadRecorded,
    Unstable,
    Stable(ObservedTopology),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoRestoreDecision {
    Restore,
    /// The displays are arranged as saved, either by Windows after a reconnect or by an attempt that
    /// was cancelled halfway, but the windows that this moved around still have to go back.
    RestoreWindows,
    WaitingForMonitors {
        missing: usize,
    },
    ExtraMonitors {
        extra: usize,
    },
    AmbiguousMonitors,
    AlreadyMatching,
    AlreadyAttempted,
    SuppressedSelfEvent,
}

#[derive(Debug, Default)]
pub struct AutoRestoreCoordinator {
    next_deadline: Option<Duration>,
    first_read: Option<ObservedTopology>,
    observed_hash: Option<String>,
    attempted_observed_hash: bool,
    /// Something moved the windows and no restore has followed since: a saved monitor was gone or an
    /// extra one present, or a cancelled attempt changed the displays without reaching the windows.
    windows_displaced: bool,
    /// The most recent decision started an attempt. Holds the `windows_displaced` it set out to fix.
    attempt: Option<bool>,
    suppression: Option<SelfEventSuppression>,
}

#[derive(Debug)]
struct SelfEventSuppression {
    expected_snapshot: DisplaySnapshot,
    expected_monitors: Vec<MonitorFingerprint>,
    expires_at: Duration,
}

impl AutoRestoreCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn topology_changed(&mut self, now: Duration) {
        self.first_read = None;
        self.next_deadline = Some(now.saturating_add(AUTO_RESTORE_DEBOUNCE));
    }

    pub fn next_deadline(&self) -> Option<Duration> {
        self.next_deadline
    }

    pub fn cancel_pending(&mut self) {
        self.first_read = None;
        self.next_deadline = None;
    }

    pub fn profile_changed(&mut self) {
        self.observed_hash = None;
        self.attempted_observed_hash = false;
        self.windows_displaced = false;
        self.attempt = None;
        self.suppression = None;
    }

    /// Allows a cancelled automatic attempt to retry without disturbing suppression installed by
    /// a newer command that ran at the cancellation checkpoint.
    ///
    /// Applying the displays makes Windows announce a change, which usually cancels the very attempt
    /// that caused it. The next observation then matches the profile, so the windows still have to
    /// be remembered here. Returns whether they are, which is never the case once the profile that
    /// the attempt belonged to has changed.
    pub fn automatic_attempt_cancelled(&mut self, displays_applied: bool) -> bool {
        self.attempted_observed_hash = false;
        if let Some(windows_displaced) = self.attempt.take() {
            self.windows_displaced |= windows_displaced || displays_applied;
        }
        self.windows_displaced
    }

    pub fn record_read(
        &mut self,
        now: Duration,
        snapshot: DisplaySnapshot,
        connected_monitors: Vec<MonitorFingerprint>,
    ) -> TopologyObservation {
        if self.next_deadline.is_none_or(|deadline| now < deadline) {
            return TopologyObservation::NotDue;
        }

        let observed = ObservedTopology::from_snapshot_and_monitors(snapshot, connected_monitors);
        let Some(first) = self.first_read.take() else {
            self.first_read = Some(observed);
            self.next_deadline = Some(now.saturating_add(TOPOLOGY_STABLE_INTERVAL));
            return TopologyObservation::FirstReadRecorded;
        };

        if first.hash != observed.hash {
            self.first_read = Some(observed);
            self.next_deadline = Some(now.saturating_add(TOPOLOGY_STABLE_INTERVAL));
            return TopologyObservation::Unstable;
        }

        self.next_deadline = None;
        TopologyObservation::Stable(observed)
    }

    pub fn suppress_next(&mut self, expected: DisplaySnapshot, now: Duration) {
        let expected_monitors = expected
            .entries
            .iter()
            .map(|entry| entry.monitor.clone())
            .collect();
        self.suppression = Some(SelfEventSuppression {
            expected_snapshot: expected,
            expected_monitors,
            expires_at: now.saturating_add(SELF_EVENT_SUPPRESSION_WINDOW),
        });
    }

    pub fn evaluate(
        &mut self,
        now: Duration,
        observed: &ObservedTopology,
        saved: &DisplaySnapshot,
    ) -> AutoRestoreDecision {
        if self.observed_hash.as_deref() != Some(&observed.hash) {
            self.observed_hash = Some(observed.hash.clone());
            self.attempted_observed_hash = false;
        }
        self.attempt = None;

        let saved_monitors: Vec<_> = saved
            .entries
            .iter()
            .map(|entry| entry.monitor.clone())
            .collect();
        match match_monitors(&saved_monitors, &observed.connected_monitors) {
            Ok(_) => {}
            Err(MonitorMatchError::Missing { saved_indices }) => {
                self.windows_displaced = true;
                return AutoRestoreDecision::WaitingForMonitors {
                    missing: saved_indices.len(),
                };
            }
            Err(MonitorMatchError::Extra { current_indices }) => {
                self.windows_displaced = true;
                return AutoRestoreDecision::ExtraMonitors {
                    extra: current_indices.len(),
                };
            }
            Err(MonitorMatchError::Ambiguous { .. }) => {
                return AutoRestoreDecision::AmbiguousMonitors;
            }
        }
        let windows_displaced = std::mem::take(&mut self.windows_displaced);

        if self
            .suppression
            .as_ref()
            .is_some_and(|suppression| now > suppression.expires_at)
        {
            self.suppression = None;
        }
        let suppresses_observation = self.suppression.as_ref().is_some_and(|suppression| {
            canonical_layout_matches(&suppression.expected_snapshot, &observed.snapshot)
                && match_monitors(&suppression.expected_monitors, &observed.connected_monitors)
                    .is_ok()
        });
        if suppresses_observation {
            self.suppression = None;
            return AutoRestoreDecision::SuppressedSelfEvent;
        }

        if canonical_layout_matches(saved, &observed.snapshot) {
            if windows_displaced {
                self.attempt = Some(true);
                return AutoRestoreDecision::RestoreWindows;
            }
            return AutoRestoreDecision::AlreadyMatching;
        }
        if self.attempted_observed_hash {
            return AutoRestoreDecision::AlreadyAttempted;
        }

        self.attempted_observed_hash = true;
        self.attempt = Some(windows_displaced);
        AutoRestoreDecision::Restore
    }
}

fn observed_topology_hash(
    snapshot: &DisplaySnapshot,
    connected_monitors: &[MonitorFingerprint],
) -> String {
    let mut monitors = connected_monitors.iter().collect::<Vec<_>>();
    monitors.sort_by(|left, right| compare_fingerprints(left, right));

    let mut digest = Sha256::new();
    digest.update(topology_hash(snapshot).as_bytes());
    for monitor in monitors {
        hash_fingerprint(&mut digest, monitor);
    }
    format!("{:x}", digest.finalize())
}

pub fn topology_hash(snapshot: &DisplaySnapshot) -> String {
    let mut entries: Vec<_> = snapshot.entries.iter().collect();
    entries.sort_by(|left, right| compare_entries(left, right));

    let mut digest = Sha256::new();
    for entry in entries {
        hash_fingerprint(&mut digest, &entry.monitor);
        for value in [
            i64::from(entry.bounds.x),
            i64::from(entry.bounds.y),
            i64::from(entry.bounds.width),
            i64::from(entry.bounds.height),
            i64::from(entry.mode_width),
            i64::from(entry.mode_height),
            i64::from(entry.orientation),
            i64::from(entry.refresh_rate_millihz),
            i64::from(entry.scaling),
        ] {
            digest.update(value.to_le_bytes());
        }
        digest.update([u8::from(entry.is_primary)]);
    }
    format!("{:x}", digest.finalize())
}

fn compare_entries(left: &DisplayEntry, right: &DisplayEntry) -> Ordering {
    compare_fingerprints(&left.monitor, &right.monitor)
        .then_with(|| left.bounds.x.cmp(&right.bounds.x))
        .then_with(|| left.bounds.y.cmp(&right.bounds.y))
        .then_with(|| left.bounds.width.cmp(&right.bounds.width))
        .then_with(|| left.bounds.height.cmp(&right.bounds.height))
}

fn compare_fingerprints(left: &MonitorFingerprint, right: &MonitorFingerprint) -> Ordering {
    left.edid_manufacturer
        .cmp(&right.edid_manufacturer)
        .then_with(|| left.edid_product.cmp(&right.edid_product))
        .then_with(|| left.edid_serial_text.cmp(&right.edid_serial_text))
        .then_with(|| left.edid_serial_number.cmp(&right.edid_serial_number))
        .then_with(|| left.edid_hash.cmp(&right.edid_hash))
        .then_with(|| left.friendly_name.cmp(&right.friendly_name))
}

fn hash_fingerprint(digest: &mut Sha256, fingerprint: &MonitorFingerprint) {
    for text in [
        &fingerprint.edid_manufacturer,
        &fingerprint.edid_serial_text,
        &fingerprint.edid_hash,
        &fingerprint.friendly_name,
    ] {
        digest.update((text.len() as u64).to_le_bytes());
        digest.update(text.as_bytes());
    }
    digest.update(fingerprint.edid_product.to_le_bytes());
    digest.update(fingerprint.edid_serial_number.to_le_bytes());
}
