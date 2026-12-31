//! Dedicated layout-profile worker and command/event protocol.

use super::coordinator::{
    AutoRestoreCoordinator, AutoRestoreDecision, TopologyObservation, TOPOLOGY_STABLE_INTERVAL,
};
use super::display::{canonical_layout_matches, DisplayBackend, WindowsDisplayBackend};
use super::matching::{match_monitors, MonitorMatchError};
use super::windows::{WindowBackend, WindowRestorePolicy, WindowsWindowBackend};
use super::{
    DisplaySnapshot, LayoutProfile, LayoutProfileStore, ProfileScope, ProfileSummary,
    RestoreReport, TopologyMutationProvenance, TopologyOutcome,
};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutCommand {
    CreateProfile {
        name: String,
        scope: ProfileScope,
        experimental_dpi: bool,
    },
    UpdateProfile {
        profile_id: String,
        experimental_dpi: bool,
    },
    RenameProfile {
        profile_id: String,
        name: String,
    },
    RestoreProfile {
        profile_id: String,
        experimental_dpi: bool,
        restore_maximized_windows: bool,
    },
    DeleteProfile {
        profile_id: String,
    },
    ArmProfile {
        profile_id: Option<String>,
    },
    TopologyChanged,
    SetExperimentalDpi {
        enabled: bool,
    },
    SetRestoreMaximizedWindows {
        enabled: bool,
    },
    RefreshProfiles,
    Shutdown,
}

/// Cloneable command-only access to the layout worker.
///
/// Topology notifications advance shared sender-side state before they are queued so an
/// automatic restore can invalidate backend observations even while the worker is blocked.
#[derive(Debug, Clone)]
pub struct LayoutCommandSender {
    commands: Sender<LayoutCommand>,
    topology_generation: Arc<AtomicU64>,
}

impl LayoutCommandSender {
    pub fn new(commands: Sender<LayoutCommand>) -> Self {
        Self {
            commands,
            topology_generation: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn send(&self, command: LayoutCommand) -> Result<(), mpsc::SendError<LayoutCommand>> {
        if matches!(&command, LayoutCommand::TopologyChanged) {
            self.topology_generation.fetch_add(1, Ordering::SeqCst);
        }
        self.commands.send(command)
    }

    pub fn topology_generation(&self) -> u64 {
        self.topology_generation.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutOperation {
    CreateProfile,
    UpdateProfile { profile_id: String },
    RenameProfile { profile_id: String },
    RestoreProfile { profile_id: String, automatic: bool },
    DeleteProfile { profile_id: String },
    ArmProfile { profile_id: Option<String> },
    TopologyChanged,
    SetExperimentalDpi { enabled: bool },
    SetRestoreMaximizedWindows { enabled: bool },
    RefreshProfiles,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutOperationFailure {
    pub message: String,
}

impl LayoutOperationFailure {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutOperationSuccess {
    ProfileCreated {
        profile_id: String,
        warnings: Vec<String>,
    },
    ProfileUpdated {
        profile_id: String,
        warnings: Vec<String>,
    },
    ProfileRenamed {
        profile_id: String,
    },
    RestoreCompleted {
        report: RestoreReport,
    },
    ProfileDeleted {
        profile_id: String,
    },
    ArmChanged {
        profile_id: Option<String>,
    },
    ProfilesRefreshed,
    TopologyChangeQueued,
    ExperimentalDpiChanged {
        enabled: bool,
    },
    RestoreMaximizedWindowsChanged {
        enabled: bool,
    },
    WaitingForMonitors {
        missing: usize,
    },
    Skipped {
        reason: String,
    },
    NoChange {
        reason: String,
    },
    /// An automatic restore had nothing new to do, so what the previous one reported still stands.
    NotRepeated {
        reason: String,
    },
    Shutdown,
}

pub type LayoutOperationResult = Result<LayoutOperationSuccess, LayoutOperationFailure>;

/// Transient safety state for a profile restore against the currently connected monitors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileRestoreAvailability {
    Ready,
    Missing { count: usize },
    Extra { count: usize },
    Ambiguous,
    Unavailable { reason: String },
}

/// A persisted profile summary paired with worker-computed transient restore safety.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileStatus {
    pub summary: ProfileSummary,
    pub restore_availability: ProfileRestoreAvailability,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutEvent {
    ProfilesChanged {
        profiles: Vec<ProfileStatus>,
        armed_profile_id: Option<String>,
    },
    OperationStarted {
        operation: LayoutOperation,
    },
    OperationFinished {
        operation: LayoutOperation,
        result: LayoutOperationResult,
    },
}

pub trait Clock: Send + Sync + 'static {
    fn monotonic(&self) -> Duration;
    fn unix_millis(&self) -> u64;
    fn sleep(&self, duration: Duration);
}

pub struct SystemClock {
    started: Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self {
            started: Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn monotonic(&self) -> Duration {
        self.started.elapsed()
    }

    fn unix_millis(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerControl {
    Continue,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutomaticCheckpoint {
    Proceed,
    Cancel(AutomaticCancellation),
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AutomaticCancellation {
    observation_invalidated: bool,
    block_stale_suppression: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AutomaticCommandEffects {
    observation_invalidated: bool,
    newer_display_apply_owns_suppression: bool,
}

impl AutomaticCommandEffects {
    fn merge(&mut self, other: Self) {
        self.observation_invalidated |= other.observation_invalidated;
        self.newer_display_apply_owns_suppression |= other.newer_display_apply_owns_suppression;
    }
}

enum Interruptible<T> {
    Complete(T),
    Cancelled(T, AutomaticCancellation),
    Shutdown(T),
}

struct AutomaticCommandContext<'a> {
    commands: &'a Receiver<LayoutCommand>,
    topology_generation: &'a AtomicU64,
    attempt_generation: u64,
    handled_topology_generation: &'a mut u64,
}

const ALREADY_MATCHING_REASON: &str =
    "current topology already canonically matches the armed profile";

pub struct LayoutWorker<D, W, C, E>
where
    D: DisplayBackend,
    W: WindowBackend,
    C: Clock,
    E: Fn(LayoutEvent),
{
    store: LayoutProfileStore,
    store_path: PathBuf,
    display: D,
    windows: W,
    clock: C,
    emit: E,
    coordinator: AutoRestoreCoordinator,
    automatic_experimental_dpi: bool,
    automatic_restore_maximized_windows: bool,
    next_profile_sequence: u64,
    persistence_failure: Option<String>,
}

struct CapturedScope {
    display_snapshot: Option<DisplaySnapshot>,
    window_snapshots: Vec<super::WindowSnapshot>,
    warnings: Vec<String>,
}

impl<D, W, C, E> LayoutWorker<D, W, C, E>
where
    D: DisplayBackend,
    W: WindowBackend,
    C: Clock,
    E: Fn(LayoutEvent),
{
    pub fn new(
        store: LayoutProfileStore,
        store_path: PathBuf,
        display: D,
        windows: W,
        clock: C,
        emit: E,
    ) -> Self {
        Self {
            store,
            store_path,
            display,
            windows,
            clock,
            emit,
            coordinator: AutoRestoreCoordinator::new(),
            automatic_experimental_dpi: false,
            automatic_restore_maximized_windows: false,
            next_profile_sequence: 0,
            persistence_failure: None,
        }
    }

    pub fn with_automatic_experimental_dpi(mut self, enabled: bool) -> Self {
        self.automatic_experimental_dpi = enabled;
        self
    }

    pub fn with_automatic_restore_maximized_windows(mut self, enabled: bool) -> Self {
        self.automatic_restore_maximized_windows = enabled;
        self
    }

    /// Keeps a worker operational for read-only/status commands while rejecting all mutations.
    /// Used when the on-disk store could not be loaded safely (for example, a newer schema).
    pub fn with_unavailable_persistence(mut self, failure: impl Into<String>) -> Self {
        self.persistence_failure = Some(failure.into());
        self
    }

    pub fn handle_command(&mut self, command: LayoutCommand) -> WorkerControl {
        self.handle_command_with_effects(command).0
    }

    fn handle_command_with_effects(
        &mut self,
        command: LayoutCommand,
    ) -> (WorkerControl, AutomaticCommandEffects) {
        let operation = operation_for_command(&command, false);
        self.emit(LayoutEvent::OperationStarted {
            operation: operation.clone(),
        });

        let (result, control, profiles_changed) = match command {
            LayoutCommand::CreateProfile {
                name,
                scope,
                experimental_dpi,
            } => (
                self.create_profile(name, scope, experimental_dpi),
                WorkerControl::Continue,
                true,
            ),
            LayoutCommand::UpdateProfile {
                profile_id,
                experimental_dpi,
            } => (
                self.update_profile(&profile_id, experimental_dpi),
                WorkerControl::Continue,
                true,
            ),
            LayoutCommand::RenameProfile { profile_id, name } => (
                self.rename_profile(&profile_id, &name),
                WorkerControl::Continue,
                true,
            ),
            LayoutCommand::RestoreProfile {
                profile_id,
                experimental_dpi,
                restore_maximized_windows,
            } => (
                self.restore_profile_command(
                    &profile_id,
                    experimental_dpi,
                    restore_maximized_windows,
                ),
                WorkerControl::Continue,
                false,
            ),
            LayoutCommand::DeleteProfile { profile_id } => (
                self.delete_profile(&profile_id),
                WorkerControl::Continue,
                true,
            ),
            LayoutCommand::ArmProfile { profile_id } => {
                (self.arm_profile(profile_id), WorkerControl::Continue, true)
            }
            LayoutCommand::TopologyChanged => {
                self.coordinator.topology_changed(self.clock.monotonic());
                // Fail closed while the debounced/stable connected set is being recomputed.
                self.emit_profiles_with_current(None);
                (
                    Ok(LayoutOperationSuccess::TopologyChangeQueued),
                    WorkerControl::Continue,
                    false,
                )
            }
            LayoutCommand::SetExperimentalDpi { enabled } => {
                self.automatic_experimental_dpi = enabled;
                (
                    Ok(LayoutOperationSuccess::ExperimentalDpiChanged { enabled }),
                    WorkerControl::Continue,
                    false,
                )
            }
            LayoutCommand::SetRestoreMaximizedWindows { enabled } => {
                self.automatic_restore_maximized_windows = enabled;
                (
                    Ok(LayoutOperationSuccess::RestoreMaximizedWindowsChanged { enabled }),
                    WorkerControl::Continue,
                    false,
                )
            }
            LayoutCommand::RefreshProfiles => (
                Ok(LayoutOperationSuccess::ProfilesRefreshed),
                WorkerControl::Continue,
                true,
            ),
            LayoutCommand::Shutdown => (
                Ok(LayoutOperationSuccess::Shutdown),
                WorkerControl::Shutdown,
                false,
            ),
        };

        let restore_report = match &result {
            Ok(LayoutOperationSuccess::RestoreCompleted { report }) => Some(report),
            _ => None,
        };
        let newer_display_apply_owns_suppression = restore_report
            .is_some_and(|report| matches!(report.topology, TopologyOutcome::Applied));
        let effects = AutomaticCommandEffects {
            // Availability depends on the connected set. Restores that never applied a topology
            // leave the stable monitor observation trustworthy.
            observation_invalidated: matches!(operation, LayoutOperation::TopologyChanged)
                || restore_report.is_some_and(|report| {
                    report.topology_mutation == TopologyMutationProvenance::AttemptedOrUnknown
                }),
            newer_display_apply_owns_suppression,
        };

        if profiles_changed && result.is_ok() {
            self.emit_profiles();
        }
        self.emit(LayoutEvent::OperationFinished { operation, result });
        (control, effects)
    }

    fn handle_received_command(
        &mut self,
        command: LayoutCommand,
        handled_topology_generation: &mut u64,
    ) -> WorkerControl {
        self.handle_received_command_with_effects(command, handled_topology_generation)
            .0
    }

    fn handle_received_command_with_effects(
        &mut self,
        command: LayoutCommand,
        handled_topology_generation: &mut u64,
    ) -> (WorkerControl, AutomaticCommandEffects) {
        let is_topology_change = matches!(&command, LayoutCommand::TopologyChanged);
        let (control, effects) = self.handle_command_with_effects(command);
        if is_topology_change {
            *handled_topology_generation = handled_topology_generation.wrapping_add(1);
        }
        (control, effects)
    }

    fn drain_queued_commands(
        &mut self,
        commands: &Receiver<LayoutCommand>,
        handled_topology_generation: &mut u64,
    ) -> (bool, AutomaticCommandEffects, WorkerControl) {
        let mut processed = false;
        let mut effects = AutomaticCommandEffects::default();
        loop {
            match commands.try_recv() {
                Ok(command) => {
                    processed = true;
                    let (control, command_effects) = self
                        .handle_received_command_with_effects(command, handled_topology_generation);
                    effects.merge(command_effects);
                    if control == WorkerControl::Shutdown {
                        return (processed, effects, WorkerControl::Shutdown);
                    }
                }
                Err(TryRecvError::Empty) => {
                    return (processed, effects, WorkerControl::Continue);
                }
                Err(TryRecvError::Disconnected) => {
                    return (processed, effects, WorkerControl::Shutdown);
                }
            }
        }
    }

    fn automatic_checkpoint(
        &mut self,
        context: Option<&mut AutomaticCommandContext<'_>>,
    ) -> AutomaticCheckpoint {
        let Some(context) = context else {
            return AutomaticCheckpoint::Proceed;
        };
        let generation_changed_before =
            context.topology_generation.load(Ordering::SeqCst) != context.attempt_generation;
        let (processed, command_effects, control) =
            self.drain_queued_commands(context.commands, context.handled_topology_generation);
        if control == WorkerControl::Shutdown {
            return AutomaticCheckpoint::Shutdown;
        }
        let generation_changed_after =
            context.topology_generation.load(Ordering::SeqCst) != context.attempt_generation;
        let generation_changed = generation_changed_before || generation_changed_after;
        let observation_invalidated = generation_changed || command_effects.observation_invalidated;
        if processed || observation_invalidated {
            AutomaticCheckpoint::Cancel(AutomaticCancellation {
                observation_invalidated,
                block_stale_suppression: observation_invalidated
                    || command_effects.newer_display_apply_owns_suppression,
            })
        } else {
            AutomaticCheckpoint::Proceed
        }
    }

    pub fn poll_automatic(&mut self) {
        let _ = self.poll_automatic_inner(None);
    }

    fn poll_automatic_with_commands(
        &mut self,
        commands: &Receiver<LayoutCommand>,
        topology_generation: &AtomicU64,
        attempt_generation: u64,
        handled_topology_generation: &mut u64,
    ) -> WorkerControl {
        let mut context = AutomaticCommandContext {
            commands,
            topology_generation,
            attempt_generation,
            handled_topology_generation,
        };
        self.poll_automatic_inner(Some(&mut context))
    }

    fn poll_automatic_inner(
        &mut self,
        mut command_context: Option<&mut AutomaticCommandContext<'_>>,
    ) -> WorkerControl {
        let now = self.clock.monotonic();
        if self
            .coordinator
            .next_deadline()
            .is_none_or(|deadline| now < deadline)
        {
            return WorkerControl::Continue;
        }

        if !self
            .store
            .profiles
            .iter()
            .any(|profile| profile.scope.includes_displays())
        {
            self.coordinator.cancel_pending();
            self.emit_profiles_with_current(None);
            return WorkerControl::Continue;
        };
        let armed_profile_id = self.store.armed_profile_id.clone();
        let operation =
            armed_profile_id
                .as_ref()
                .map_or(LayoutOperation::TopologyChanged, |profile_id| {
                    LayoutOperation::RestoreProfile {
                        profile_id: profile_id.clone(),
                        automatic: true,
                    }
                });
        match self.automatic_checkpoint(command_context.as_deref_mut()) {
            AutomaticCheckpoint::Proceed => {}
            AutomaticCheckpoint::Cancel(_) => return WorkerControl::Continue,
            AutomaticCheckpoint::Shutdown => return WorkerControl::Shutdown,
        }
        let capture = self.display.capture(false);
        match self.automatic_checkpoint(command_context.as_deref_mut()) {
            AutomaticCheckpoint::Proceed => {}
            AutomaticCheckpoint::Cancel(_) => return WorkerControl::Continue,
            AutomaticCheckpoint::Shutdown => return WorkerControl::Shutdown,
        }
        let capture = match capture {
            Ok(capture) => capture,
            Err(error) => {
                self.coordinator.cancel_pending();
                let reason = error.to_string();
                let availability_error =
                    Err(super::display::DisplayError::Platform(reason.clone()));
                self.emit_profiles_with_current(Some(&availability_error));
                self.emit(LayoutEvent::OperationStarted {
                    operation: operation.clone(),
                });
                self.emit(LayoutEvent::OperationFinished {
                    operation,
                    result: Err(LayoutOperationFailure::new(format!(
                        "automatic topology read failed: {reason}"
                    ))),
                });
                return WorkerControl::Continue;
            }
        };
        let connected_monitors = self.display.current_monitors();
        match self.automatic_checkpoint(command_context.as_deref_mut()) {
            AutomaticCheckpoint::Proceed => {}
            AutomaticCheckpoint::Cancel(_) => return WorkerControl::Continue,
            AutomaticCheckpoint::Shutdown => return WorkerControl::Shutdown,
        }
        let connected_monitors = match connected_monitors {
            Ok(monitors) => monitors,
            Err(error) => {
                self.coordinator.cancel_pending();
                let reason = error.to_string();
                let availability_error =
                    Err(super::display::DisplayError::Platform(reason.clone()));
                self.emit_profiles_with_current(Some(&availability_error));
                self.emit(LayoutEvent::OperationStarted {
                    operation: operation.clone(),
                });
                self.emit(LayoutEvent::OperationFinished {
                    operation,
                    result: Err(LayoutOperationFailure::new(format!(
                        "automatic connected-monitor read failed: {reason}"
                    ))),
                });
                return WorkerControl::Continue;
            }
        };
        let observed_at = self.clock.monotonic();
        let TopologyObservation::Stable(observed) =
            self.coordinator
                .record_read(observed_at, capture.snapshot, connected_monitors)
        else {
            return WorkerControl::Continue;
        };

        let Some(profile_id) = armed_profile_id else {
            let current_monitors = Ok(observed.connected_monitors);
            self.emit_profiles_with_current(Some(&current_monitors));
            return WorkerControl::Continue;
        };

        self.emit(LayoutEvent::OperationStarted {
            operation: operation.clone(),
        });
        let mut observation_invalidated = false;
        let mut control = WorkerControl::Continue;
        let result = match self
            .store
            .profiles
            .iter()
            .find(|profile| profile.id == profile_id)
            .cloned()
        {
            None => Err(LayoutOperationFailure::new(format!(
                "armed profile {profile_id} was not found"
            ))),
            Some(profile) if !profile.scope.includes_displays() => Err(
                LayoutOperationFailure::new("window-only profiles cannot be armed"),
            ),
            Some(profile) => {
                match profile.display_snapshot.as_ref() {
                    None => Err(LayoutOperationFailure::new(
                        "armed display profile has no display snapshot",
                    )),
                    Some(saved) => match self.coordinator.evaluate(observed_at, &observed, saved) {
                        AutoRestoreDecision::RestoreWindows if !profile.scope.includes_windows() => {
                            Ok(LayoutOperationSuccess::NoChange {
                                reason: ALREADY_MATCHING_REASON.into(),
                            })
                        }
                        AutoRestoreDecision::Restore | AutoRestoreDecision::RestoreWindows => {
                            match self.restore_profile_command_interruptible(
                                &profile.id,
                                self.automatic_experimental_dpi,
                                self.automatic_restore_maximized_windows,
                                command_context,
                            ) {
                                Interruptible::Complete(result) => {
                                    observation_invalidated = matches!(
                                        &result,
                                        Ok(LayoutOperationSuccess::RestoreCompleted { report })
                                            if report.topology_mutation
                                                == TopologyMutationProvenance::AttemptedOrUnknown
                                    );
                                    result
                                }
                                Interruptible::Cancelled(result, cancellation) => {
                                    observation_invalidated = cancellation.observation_invalidated;
                                    result
                                }
                                Interruptible::Shutdown(result) => {
                                    observation_invalidated = true;
                                    control = WorkerControl::Shutdown;
                                    result
                                }
                            }
                        }
                        AutoRestoreDecision::WaitingForMonitors { missing } => {
                            Ok(LayoutOperationSuccess::WaitingForMonitors { missing })
                        }
                        AutoRestoreDecision::ExtraMonitors { extra } => {
                            Ok(LayoutOperationSuccess::Skipped {
                                reason: format!(
                                    "automatic restore requires the exact monitor set; {extra} extra monitor(s) present"
                                ),
                            })
                        }
                        AutoRestoreDecision::AmbiguousMonitors => {
                            Ok(LayoutOperationSuccess::Skipped {
                                reason: "automatic restore monitor identity is ambiguous".into(),
                            })
                        }
                        AutoRestoreDecision::AlreadyMatching => {
                            Ok(LayoutOperationSuccess::NoChange {
                                reason: ALREADY_MATCHING_REASON.into(),
                            })
                        }
                        AutoRestoreDecision::AlreadyAttempted => {
                            Ok(LayoutOperationSuccess::NotRepeated {
                                reason: "automatic restore was already attempted for this topology"
                                    .into(),
                            })
                        }
                        AutoRestoreDecision::SuppressedSelfEvent => {
                            Ok(LayoutOperationSuccess::NotRepeated {
                                reason: "suppressed self-generated topology event".into(),
                            })
                        }
                    },
                }
            }
        };
        self.emit(LayoutEvent::OperationFinished { operation, result });
        if !observation_invalidated {
            let current_monitors = Ok(observed.connected_monitors);
            self.emit_profiles_with_current(Some(&current_monitors));
        }
        control
    }

    fn create_profile(
        &mut self,
        name: String,
        scope: ProfileScope,
        experimental_dpi: bool,
    ) -> LayoutOperationResult {
        self.require_persistence()?;
        let name = name.trim();
        if name.is_empty() {
            return Err(LayoutOperationFailure::new("profile name cannot be empty"));
        }
        let CapturedScope {
            display_snapshot,
            window_snapshots,
            warnings,
        } = self.capture_scope(scope, experimental_dpi)?;
        let profile_id = self.next_profile_id();
        let profile = LayoutProfile {
            id: profile_id.clone(),
            name: name.to_string(),
            scope,
            captured_at: self.clock.unix_millis(),
            display_snapshot,
            window_snapshots,
        };
        let mut updated = self.store.clone();
        updated.profiles.push(profile);
        self.persist(updated)?;
        Ok(LayoutOperationSuccess::ProfileCreated {
            profile_id,
            warnings,
        })
    }

    fn update_profile(
        &mut self,
        profile_id: &str,
        experimental_dpi: bool,
    ) -> LayoutOperationResult {
        self.require_persistence()?;
        let Some(index) = self
            .store
            .profiles
            .iter()
            .position(|profile| profile.id == profile_id)
        else {
            return Err(LayoutOperationFailure::new(format!(
                "profile {profile_id} was not found"
            )));
        };
        let scope = self.store.profiles[index].scope;
        let CapturedScope {
            display_snapshot,
            window_snapshots,
            warnings,
        } = self.capture_scope(scope, experimental_dpi)?;
        let mut updated = self.store.clone();
        updated.profiles[index].captured_at = self.clock.unix_millis();
        updated.profiles[index].display_snapshot = display_snapshot;
        updated.profiles[index].window_snapshots = window_snapshots;
        self.persist(updated)?;
        if self.store.armed_profile_id.as_deref() == Some(profile_id) {
            self.coordinator.profile_changed();
        }
        Ok(LayoutOperationSuccess::ProfileUpdated {
            profile_id: profile_id.to_string(),
            warnings,
        })
    }

    /// Changes only the name, so what was captured and any automatic restore stay as they are.
    fn rename_profile(&mut self, profile_id: &str, name: &str) -> LayoutOperationResult {
        self.require_persistence()?;
        let name = name.trim();
        if name.is_empty() {
            return Err(LayoutOperationFailure::new("profile name cannot be empty"));
        }
        let mut updated = self.store.clone();
        let Some(profile) = updated
            .profiles
            .iter_mut()
            .find(|profile| profile.id == profile_id)
        else {
            return Err(LayoutOperationFailure::new(format!(
                "profile {profile_id} was not found"
            )));
        };
        profile.name = name.to_string();
        self.persist(updated)?;
        Ok(LayoutOperationSuccess::ProfileRenamed {
            profile_id: profile_id.to_string(),
        })
    }

    fn delete_profile(&mut self, profile_id: &str) -> LayoutOperationResult {
        self.require_persistence()?;
        let Some(index) = self
            .store
            .profiles
            .iter()
            .position(|profile| profile.id == profile_id)
        else {
            return Err(LayoutOperationFailure::new(format!(
                "profile {profile_id} was not found"
            )));
        };
        let was_armed = self.store.armed_profile_id.as_deref() == Some(profile_id);
        let mut updated = self.store.clone();
        updated.profiles.remove(index);
        if was_armed {
            updated.armed_profile_id = None;
        }
        self.persist(updated)?;
        if was_armed {
            self.coordinator.profile_changed();
        }
        Ok(LayoutOperationSuccess::ProfileDeleted {
            profile_id: profile_id.to_string(),
        })
    }

    fn arm_profile(&mut self, profile_id: Option<String>) -> LayoutOperationResult {
        self.require_persistence()?;
        if let Some(requested) = profile_id.as_deref() {
            let Some(profile) = self
                .store
                .profiles
                .iter()
                .find(|profile| profile.id == requested)
            else {
                return Err(LayoutOperationFailure::new(format!(
                    "profile {requested} was not found"
                )));
            };
            if !profile.scope.includes_displays() {
                return Err(LayoutOperationFailure::new(
                    "window-only profiles cannot be armed",
                ));
            }
        }
        if self.store.armed_profile_id == profile_id {
            return Ok(LayoutOperationSuccess::ArmChanged { profile_id });
        }
        let mut updated = self.store.clone();
        updated.armed_profile_id = profile_id.clone();
        self.persist(updated)?;
        self.coordinator.profile_changed();
        Ok(LayoutOperationSuccess::ArmChanged { profile_id })
    }

    fn capture_scope(
        &mut self,
        scope: ProfileScope,
        experimental_dpi: bool,
    ) -> Result<CapturedScope, LayoutOperationFailure> {
        let (display_snapshot, warnings) = if scope.includes_displays() {
            let capture = self.display.capture(experimental_dpi).map_err(|error| {
                LayoutOperationFailure::new(format!("display capture failed: {error}"))
            })?;
            (Some(capture.snapshot), capture.warnings)
        } else {
            (None, Vec::new())
        };
        let window_snapshots = if scope.includes_windows() {
            self.windows.capture().map_err(|error| {
                LayoutOperationFailure::new(format!("window capture failed: {error}"))
            })?
        } else {
            Vec::new()
        };
        Ok(CapturedScope {
            display_snapshot,
            window_snapshots,
            warnings,
        })
    }

    fn restore_profile_command(
        &mut self,
        profile_id: &str,
        experimental_dpi: bool,
        restore_maximized_windows: bool,
    ) -> LayoutOperationResult {
        match self.restore_profile_command_interruptible(
            profile_id,
            experimental_dpi,
            restore_maximized_windows,
            None,
        ) {
            Interruptible::Complete(result) => result,
            Interruptible::Cancelled(_, _) | Interruptible::Shutdown(_) => {
                unreachable!("manual restores do not use automatic cancellation checkpoints")
            }
        }
    }

    fn restore_profile_command_interruptible(
        &mut self,
        profile_id: &str,
        experimental_dpi: bool,
        restore_maximized_windows: bool,
        command_context: Option<&mut AutomaticCommandContext<'_>>,
    ) -> Interruptible<LayoutOperationResult> {
        let Some(profile) = self
            .store
            .profiles
            .iter()
            .find(|profile| profile.id == profile_id)
            .cloned()
        else {
            return Interruptible::Complete(Err(LayoutOperationFailure::new(format!(
                "profile {profile_id} was not found"
            ))));
        };
        match self.restore_profile_interruptible(
            &profile,
            experimental_dpi,
            restore_maximized_windows,
            command_context,
        ) {
            Interruptible::Complete(report) => {
                Interruptible::Complete(Ok(LayoutOperationSuccess::RestoreCompleted { report }))
            }
            Interruptible::Cancelled(report, cancellation) => Interruptible::Cancelled(
                interrupted_restore_result(
                    report,
                    "automatic restore cancelled because a newer command was processed",
                ),
                cancellation,
            ),
            Interruptible::Shutdown(report) => Interruptible::Shutdown(interrupted_restore_result(
                report,
                "automatic restore cancelled by shutdown",
            )),
        }
    }

    fn restore_profile_interruptible(
        &mut self,
        profile: &LayoutProfile,
        experimental_dpi: bool,
        restore_maximized_windows: bool,
        mut command_context: Option<&mut AutomaticCommandContext<'_>>,
    ) -> Interruptible<RestoreReport> {
        let mut report = RestoreReport::default();
        if profile.scope.includes_displays() {
            let Some(saved) = profile.display_snapshot.as_ref() else {
                report.topology =
                    TopologyOutcome::Failed("display profile has no display snapshot".into());
                return Interruptible::Complete(report);
            };
            let exact_monitor_set = self.require_exact_monitor_set(saved);
            let checkpoint = self.automatic_checkpoint(command_context.as_deref_mut());
            if checkpoint != AutomaticCheckpoint::Proceed {
                return self.interrupt_restore(report, saved, checkpoint);
            }
            if let Err(outcome) = exact_monitor_set {
                report.topology = outcome;
                return Interruptible::Complete(report);
            }

            let checkpoint = self.automatic_checkpoint(command_context.as_deref_mut());
            if checkpoint != AutomaticCheckpoint::Proceed {
                return self.interrupt_restore(report, saved, checkpoint);
            }
            report = self.display.restore(saved, experimental_dpi);
            let checkpoint = self.automatic_checkpoint(command_context.as_deref_mut());
            if checkpoint != AutomaticCheckpoint::Proceed {
                return self.interrupt_restore(report, saved, checkpoint);
            }
            if !matches!(
                report.topology,
                TopologyOutcome::Applied | TopologyOutcome::AlreadyMatching
            ) {
                return Interruptible::Complete(report);
            }

            match self.verify_settled_interruptible(
                saved,
                &mut report.warnings,
                command_context.as_deref_mut(),
            ) {
                Ok(Interruptible::Complete(())) => {}
                Err(error) => {
                    report
                        .warnings
                        .push(format!("window restore skipped: {error}"));
                    return Interruptible::Complete(report);
                }
                Ok(Interruptible::Cancelled((), cancellation)) => {
                    return self.interrupt_restore(
                        report,
                        saved,
                        AutomaticCheckpoint::Cancel(cancellation),
                    );
                }
                Ok(Interruptible::Shutdown(())) => {
                    return self.interrupt_restore(report, saved, AutomaticCheckpoint::Shutdown);
                }
            }
            if matches!(report.topology, TopologyOutcome::Applied) {
                self.coordinator
                    .suppress_next(saved.clone(), self.clock.monotonic());
            }
        }

        if profile.scope.includes_windows() {
            let checkpoint = self.automatic_checkpoint(command_context);
            if checkpoint != AutomaticCheckpoint::Proceed {
                let saved = profile
                    .display_snapshot
                    .as_ref()
                    .expect("automatic window restore profiles include displays");
                return self.interrupt_restore(report, saved, checkpoint);
            }
            merge_window_report(
                &mut report,
                self.windows.restore(
                    &profile.window_snapshots,
                    WindowRestorePolicy {
                        allow_activating_maximize: restore_maximized_windows,
                    },
                ),
            );
        }
        Interruptible::Complete(report)
    }

    fn interrupt_restore(
        &mut self,
        report: RestoreReport,
        saved: &DisplaySnapshot,
        checkpoint: AutomaticCheckpoint,
    ) -> Interruptible<RestoreReport> {
        match checkpoint {
            AutomaticCheckpoint::Proceed => Interruptible::Complete(report),
            AutomaticCheckpoint::Cancel(cancellation) => {
                // evaluate() marks the observation attempted before backend mutation. Reset only
                // that latch, preserving coordinator state installed by commands just drained.
                let displays_applied = matches!(report.topology, TopologyOutcome::Applied);
                let windows_displaced = self
                    .coordinator
                    .automatic_attempt_cancelled(displays_applied);
                // The event caused by our own apply is what brings the displaced windows back.
                if !cancellation.block_stale_suppression && displays_applied && !windows_displaced {
                    self.coordinator
                        .suppress_next(saved.clone(), self.clock.monotonic());
                }
                Interruptible::Cancelled(report, cancellation)
            }
            AutomaticCheckpoint::Shutdown => Interruptible::Shutdown(report),
        }
    }

    fn require_exact_monitor_set(
        &mut self,
        saved: &DisplaySnapshot,
    ) -> Result<(), TopologyOutcome> {
        let current = self
            .display
            .current_monitors()
            .map_err(|error| TopologyOutcome::Failed(format!("monitor query failed: {error}")))?;
        let saved_fingerprints: Vec<_> = saved
            .entries
            .iter()
            .map(|entry| entry.monitor.clone())
            .collect();
        match match_monitors(&saved_fingerprints, &current) {
            Ok(_) => Ok(()),
            Err(MonitorMatchError::Missing { saved_indices }) => Err(TopologyOutcome::Skipped(
                format!("waiting for {} missing monitor(s)", saved_indices.len()),
            )),
            Err(MonitorMatchError::Extra { current_indices }) => {
                Err(TopologyOutcome::Skipped(format!(
                    "exact monitor set required; {} extra monitor(s) present",
                    current_indices.len()
                )))
            }
            Err(MonitorMatchError::Ambiguous { .. }) => Err(TopologyOutcome::Skipped(
                "monitor identity is ambiguous".into(),
            )),
        }
    }

    fn verify_settled_interruptible(
        &mut self,
        saved: &DisplaySnapshot,
        warnings: &mut Vec<String>,
        mut command_context: Option<&mut AutomaticCommandContext<'_>>,
    ) -> Result<Interruptible<()>, String> {
        let first = self.display.capture(false);
        match self.automatic_checkpoint(command_context.as_deref_mut()) {
            AutomaticCheckpoint::Proceed => {}
            AutomaticCheckpoint::Cancel(cancellation) => {
                return Ok(Interruptible::Cancelled((), cancellation));
            }
            AutomaticCheckpoint::Shutdown => return Ok(Interruptible::Shutdown(())),
        }
        let first = match first {
            Ok(first) => first,
            Err(error) => return Err(format!("first settle read failed: {error}")),
        };
        warnings.extend(first.warnings);
        self.clock.sleep(TOPOLOGY_STABLE_INTERVAL);
        match self.automatic_checkpoint(command_context.as_deref_mut()) {
            AutomaticCheckpoint::Proceed => {}
            AutomaticCheckpoint::Cancel(cancellation) => {
                return Ok(Interruptible::Cancelled((), cancellation));
            }
            AutomaticCheckpoint::Shutdown => return Ok(Interruptible::Shutdown(())),
        }
        let second = self.display.capture(false);
        match self.automatic_checkpoint(command_context) {
            AutomaticCheckpoint::Proceed => {}
            AutomaticCheckpoint::Cancel(cancellation) => {
                return Ok(Interruptible::Cancelled((), cancellation));
            }
            AutomaticCheckpoint::Shutdown => return Ok(Interruptible::Shutdown(())),
        }
        let second = match second {
            Ok(second) => second,
            Err(error) => return Err(format!("second settle read failed: {error}")),
        };
        warnings.extend(second.warnings);

        if !canonical_layout_matches(&first.snapshot, &second.snapshot) {
            return Err("display topology did not remain stable for 500 ms".into());
        }
        if !canonical_layout_matches(saved, &second.snapshot) {
            return Err("settled display topology does not match the saved profile".into());
        }
        Ok(Interruptible::Complete(()))
    }

    fn persist(&mut self, updated: LayoutProfileStore) -> Result<(), LayoutOperationFailure> {
        updated.save_to(&self.store_path).map_err(|error| {
            LayoutOperationFailure::new(format!("layout store save failed: {error}"))
        })?;
        self.store = updated;
        Ok(())
    }

    fn require_persistence(&self) -> Result<(), LayoutOperationFailure> {
        match self.persistence_failure.as_deref() {
            Some(failure) => Err(LayoutOperationFailure::new(format!(
                "layout store is unavailable and was left unchanged: {failure}"
            ))),
            None => Ok(()),
        }
    }

    fn next_profile_id(&mut self) -> String {
        loop {
            let candidate = format!(
                "layout-{}-{}",
                self.clock.unix_millis(),
                self.next_profile_sequence
            );
            self.next_profile_sequence = self.next_profile_sequence.saturating_add(1);
            if self
                .store
                .profiles
                .iter()
                .all(|profile| profile.id != candidate)
            {
                return candidate;
            }
        }
    }

    fn emit_profiles(&mut self) {
        let current_monitors = self
            .store
            .profiles
            .iter()
            .any(|profile| profile.scope.includes_displays())
            .then(|| self.display.current_monitors());
        self.emit_profiles_with_current(current_monitors.as_ref());
    }

    fn emit_profiles_with_current(
        &self,
        current_monitors: Option<
            &Result<Vec<super::MonitorFingerprint>, super::display::DisplayError>,
        >,
    ) {
        self.emit(LayoutEvent::ProfilesChanged {
            profiles: self
                .store
                .profiles
                .iter()
                .map(|profile| ProfileStatus {
                    summary: ProfileSummary::from(profile),
                    restore_availability: profile_restore_availability(profile, current_monitors),
                })
                .collect(),
            armed_profile_id: self.store.armed_profile_id.clone(),
        });
    }

    fn emit(&self, event: LayoutEvent) {
        (self.emit)(event);
    }

    fn run(mut self, commands: Receiver<LayoutCommand>, topology_generation: Arc<AtomicU64>) {
        self.emit_profiles();
        let mut handled_topology_generation = 0_u64;
        loop {
            let (_, _, control) =
                self.drain_queued_commands(&commands, &mut handled_topology_generation);
            if control == WorkerControl::Shutdown {
                break;
            }

            // A sender increments before enqueueing TopologyChanged. If it is between those
            // operations, wait for the command instead of starting stale work or busy-spinning.
            if topology_generation.load(Ordering::SeqCst) != handled_topology_generation {
                match commands.recv() {
                    Ok(command) => {
                        if self.handle_received_command(command, &mut handled_topology_generation)
                            == WorkerControl::Shutdown
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
                continue;
            }

            let now = self.clock.monotonic();
            if self
                .coordinator
                .next_deadline()
                .is_some_and(|deadline| now >= deadline)
            {
                let attempt_generation = topology_generation.load(Ordering::SeqCst);
                if attempt_generation != handled_topology_generation {
                    match commands.recv() {
                        Ok(command) => {
                            if self
                                .handle_received_command(command, &mut handled_topology_generation)
                                == WorkerControl::Shutdown
                            {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                    continue;
                }
                if self.poll_automatic_with_commands(
                    &commands,
                    &topology_generation,
                    attempt_generation,
                    &mut handled_topology_generation,
                ) == WorkerControl::Shutdown
                {
                    break;
                }
                continue;
            }

            let command = match self.coordinator.next_deadline() {
                Some(deadline) => {
                    let timeout = deadline.saturating_sub(self.clock.monotonic());
                    match commands.recv_timeout(timeout) {
                        Ok(command) => Some(command),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                None => match commands.recv() {
                    Ok(command) => Some(command),
                    Err(_) => break,
                },
            };
            if let Some(command) = command {
                if self.handle_received_command(command, &mut handled_topology_generation)
                    == WorkerControl::Shutdown
                {
                    break;
                }
            }
        }
    }
}

fn profile_restore_availability(
    profile: &LayoutProfile,
    current_monitors: Option<&Result<Vec<super::MonitorFingerprint>, super::display::DisplayError>>,
) -> ProfileRestoreAvailability {
    if !profile.scope.includes_displays() {
        return ProfileRestoreAvailability::Ready;
    }
    let Some(saved) = profile.display_snapshot.as_ref() else {
        return ProfileRestoreAvailability::Unavailable {
            reason: "display profile has no display snapshot".into(),
        };
    };
    let Some(current_monitors) = current_monitors else {
        return ProfileRestoreAvailability::Unavailable {
            reason: "current monitor state is unavailable".into(),
        };
    };
    let current_monitors = match current_monitors {
        Ok(monitors) => monitors,
        Err(error) => {
            return ProfileRestoreAvailability::Unavailable {
                reason: error.to_string(),
            };
        }
    };
    let saved_monitors: Vec<_> = saved
        .entries
        .iter()
        .map(|entry| entry.monitor.clone())
        .collect();
    match match_monitors(&saved_monitors, current_monitors) {
        Ok(_) => ProfileRestoreAvailability::Ready,
        Err(MonitorMatchError::Missing { saved_indices }) => ProfileRestoreAvailability::Missing {
            count: saved_indices.len(),
        },
        Err(MonitorMatchError::Extra { current_indices }) => ProfileRestoreAvailability::Extra {
            count: current_indices.len(),
        },
        Err(MonitorMatchError::Ambiguous { .. }) => ProfileRestoreAvailability::Ambiguous,
    }
}

fn merge_window_report(report: &mut RestoreReport, windows: RestoreReport) {
    report.restored_windows = report
        .restored_windows
        .saturating_add(windows.restored_windows);
    report.skipped_windows.extend(windows.skipped_windows);
    report
        .indeterminate_windows
        .extend(windows.indeterminate_windows);
    report.warnings.extend(windows.warnings);
}

fn interrupted_restore_result(
    mut report: RestoreReport,
    reason: &'static str,
) -> LayoutOperationResult {
    if matches!(report.topology, TopologyOutcome::NotRequested) {
        Ok(LayoutOperationSuccess::Skipped {
            reason: reason.into(),
        })
    } else {
        report.warnings.push(reason.into());
        Ok(LayoutOperationSuccess::RestoreCompleted { report })
    }
}

fn operation_for_command(command: &LayoutCommand, automatic: bool) -> LayoutOperation {
    match command {
        LayoutCommand::CreateProfile { .. } => LayoutOperation::CreateProfile,
        LayoutCommand::UpdateProfile { profile_id, .. } => LayoutOperation::UpdateProfile {
            profile_id: profile_id.clone(),
        },
        LayoutCommand::RenameProfile { profile_id, .. } => LayoutOperation::RenameProfile {
            profile_id: profile_id.clone(),
        },
        LayoutCommand::RestoreProfile { profile_id, .. } => LayoutOperation::RestoreProfile {
            profile_id: profile_id.clone(),
            automatic,
        },
        LayoutCommand::DeleteProfile { profile_id } => LayoutOperation::DeleteProfile {
            profile_id: profile_id.clone(),
        },
        LayoutCommand::ArmProfile { profile_id } => LayoutOperation::ArmProfile {
            profile_id: profile_id.clone(),
        },
        LayoutCommand::TopologyChanged => LayoutOperation::TopologyChanged,
        LayoutCommand::SetExperimentalDpi { enabled } => {
            LayoutOperation::SetExperimentalDpi { enabled: *enabled }
        }
        LayoutCommand::SetRestoreMaximizedWindows { enabled } => {
            LayoutOperation::SetRestoreMaximizedWindows { enabled: *enabled }
        }
        LayoutCommand::RefreshProfiles => LayoutOperation::RefreshProfiles,
        LayoutCommand::Shutdown => LayoutOperation::Shutdown,
    }
}

pub struct LayoutServiceHandle {
    commands: LayoutCommandSender,
    join: Option<JoinHandle<()>>,
}

impl LayoutServiceHandle {
    pub fn send(&self, command: LayoutCommand) -> Result<(), mpsc::SendError<LayoutCommand>> {
        self.commands.send(command)
    }

    pub fn command_sender(&self) -> LayoutCommandSender {
        self.commands.clone()
    }

    pub fn shutdown_and_join(mut self) -> io::Result<()> {
        let _ = self.commands.send(LayoutCommand::Shutdown);
        if let Some(join) = self.join.take() {
            join.join()
                .map_err(|_| io::Error::other("layout worker panicked"))?;
        }
        Ok(())
    }
}

pub fn spawn_layout_worker<D, W, C, E>(
    worker: LayoutWorker<D, W, C, E>,
) -> io::Result<LayoutServiceHandle>
where
    D: DisplayBackend + Send + 'static,
    W: WindowBackend + Send + 'static,
    C: Clock,
    E: Fn(LayoutEvent) + Send + 'static,
{
    let (commands, receiver) = mpsc::channel();
    let commands = LayoutCommandSender::new(commands);
    let topology_generation = commands.topology_generation.clone();
    let join = thread::Builder::new()
        .name("layout-profile-worker".into())
        .spawn(move || worker.run(receiver, topology_generation))?;
    Ok(LayoutServiceHandle {
        commands,
        join: Some(join),
    })
}

pub fn spawn_windows_layout_worker<E>(
    store_path: PathBuf,
    automatic_experimental_dpi: bool,
    automatic_restore_maximized_windows: bool,
    emit: E,
) -> io::Result<LayoutServiceHandle>
where
    E: Fn(LayoutEvent) + Send + 'static,
{
    let (commands, receiver) = mpsc::channel();
    let commands = LayoutCommandSender::new(commands);
    let topology_generation = commands.topology_generation.clone();
    let join = thread::Builder::new()
        .name("layout-profile-worker".into())
        .spawn(move || {
            let (store, persistence_failure) = match LayoutProfileStore::load_from(&store_path) {
                Ok(store) => (store, None),
                Err(error) => {
                    let operation = LayoutOperation::RefreshProfiles;
                    emit(LayoutEvent::OperationStarted {
                        operation: operation.clone(),
                    });
                    emit(LayoutEvent::OperationFinished {
                        operation,
                        result: Err(LayoutOperationFailure::new(format!(
                            "layout store load failed: {error}"
                        ))),
                    });
                    (LayoutProfileStore::default(), Some(error.to_string()))
                }
            };
            let mut worker = LayoutWorker::new(
                store,
                store_path,
                WindowsDisplayBackend::new(),
                WindowsWindowBackend::new(),
                SystemClock::default(),
                emit,
            )
            .with_automatic_experimental_dpi(automatic_experimental_dpi)
            .with_automatic_restore_maximized_windows(automatic_restore_maximized_windows);
            if let Some(failure) = persistence_failure {
                worker = worker.with_unavailable_persistence(failure);
            }
            worker.run(receiver, topology_generation);
        })?;
    Ok(LayoutServiceHandle {
        commands,
        join: Some(join),
    })
}
