//! Pure layout-profile UI state plus the GPUI tab renderer.

use crate::layout::service::{
    LayoutCommand, LayoutEvent, LayoutOperation, LayoutOperationResult, LayoutOperationSuccess,
    ProfileRestoreAvailability, ProfileStatus,
};
use crate::layout::windows::MISSING_WINDOW_REASON;
use crate::layout::{
    DpiOutcome, ProfileScope, ProfileSummary, RestoreReport, SkippedWindow, TopologyOutcome,
};
use crate::ui::settings_window::SettingsView;
use crate::ui::theme::HideIconsTheme;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::radio::RadioGroup;
use gpui_component::scroll::{Scrollbar, ScrollbarShow};
use gpui_component::switch::Switch;
use gpui_component::{Disableable as _, Sizable as _};
use std::time::Duration;

const ROUTINE_NOTICE_DURATION: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutAction {
    Restore,
    Update,
    ArmToggle,
    Delete,
}

impl LayoutAction {
    /// Actions that throw away a saved layout, which cannot be undone.
    pub fn needs_confirmation(self) -> bool {
        matches!(self, Self::Update | Self::Delete)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StatusTone {
    #[default]
    Neutral,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusDismissal {
    revision: u64,
    delay: Duration,
}

impl StatusDismissal {
    pub fn revision(self) -> u64 {
        self.revision
    }

    pub fn delay(self) -> Duration {
        self.delay
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionState {
    pub enabled: bool,
    pub explanation: Option<String>,
}

impl ActionState {
    fn enabled() -> Self {
        Self {
            enabled: true,
            explanation: None,
        }
    }

    fn disabled(explanation: impl Into<String>) -> Self {
        Self {
            enabled: false,
            explanation: Some(explanation.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutActionError {
    pub message: String,
}

impl LayoutActionError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LayoutsViewModel {
    profiles: Vec<ProfileStatus>,
    armed_profile_id: Option<String>,
    creating: bool,
    create_name: String,
    create_scope: ProfileScope,
    busy_operation: Option<LayoutOperation>,
    confirming: Option<(String, LayoutAction)>,
    status: Option<OperationStatus>,
    status_revision: u64,
}

impl Default for LayoutsViewModel {
    fn default() -> Self {
        Self {
            profiles: Vec::new(),
            armed_profile_id: None,
            creating: false,
            create_name: String::new(),
            create_scope: ProfileScope::DisplaysAndWindows,
            busy_operation: None,
            confirming: None,
            status: None,
            status_revision: 0,
        }
    }
}

impl LayoutsViewModel {
    pub fn profiles(&self) -> &[ProfileStatus] {
        &self.profiles
    }

    pub fn armed_profile_id(&self) -> Option<&str> {
        self.armed_profile_id.as_deref()
    }

    pub fn begin_create(&mut self) {
        self.creating = true;
        self.confirming = None;
        self.set_status(None);
    }

    pub fn cancel_create(&mut self) {
        self.creating = false;
        self.create_name.clear();
        self.create_scope = ProfileScope::DisplaysAndWindows;
    }

    pub fn is_creating(&self) -> bool {
        self.creating
    }

    pub fn set_create_name(&mut self, name: impl Into<String>) {
        self.create_name = name.into();
    }

    pub fn create_name(&self) -> &str {
        &self.create_name
    }

    pub fn set_create_scope(&mut self, scope: ProfileScope) {
        self.create_scope = scope;
    }

    pub fn create_scope(&self) -> ProfileScope {
        self.create_scope
    }

    pub fn is_busy(&self) -> bool {
        self.busy_operation().is_some()
    }

    pub fn busy_operation(&self) -> Option<&LayoutOperation> {
        self.busy_operation.as_ref()
    }

    pub fn status_message(&self) -> Option<&str> {
        self.status.as_ref().map(|status| status.message.as_str())
    }

    /// Specific reasons behind the status message, for people who want to look into a problem.
    pub fn status_details(&self) -> &[String] {
        self.status
            .as_ref()
            .map_or(&[], |status| status.details.as_slice())
    }

    pub fn status_tone(&self) -> StatusTone {
        self.status
            .as_ref()
            .map_or(StatusTone::Neutral, |status| status.tone)
    }

    pub fn set_local_error(&mut self, message: impl Into<String>) {
        self.set_status(Some(OperationStatus::new(StatusTone::Error, message)));
    }

    pub fn close_status(&mut self) {
        self.set_status(None);
    }

    pub fn ask_to_confirm(&mut self, profile_id: &str, action: LayoutAction) {
        self.confirming = Some((profile_id.into(), action));
    }

    pub fn cancel_confirm(&mut self) {
        self.confirming = None;
    }

    pub fn confirming(&self, profile_id: &str) -> Option<LayoutAction> {
        self.confirming
            .as_ref()
            .filter(|(id, _)| id == profile_id)
            .map(|(_, action)| *action)
    }

    pub fn mark_command_sent(&mut self, command: &LayoutCommand) {
        self.confirming = None;
        let operation = match command {
            LayoutCommand::CreateProfile { .. } => LayoutOperation::CreateProfile,
            LayoutCommand::UpdateProfile { profile_id, .. } => LayoutOperation::UpdateProfile {
                profile_id: profile_id.clone(),
            },
            LayoutCommand::RestoreProfile { profile_id, .. } => LayoutOperation::RestoreProfile {
                profile_id: profile_id.clone(),
                automatic: false,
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
        };
        self.start_operation(operation);
    }

    fn start_operation(&mut self, operation: LayoutOperation) {
        if let Some(message) = progress_message(&operation) {
            self.set_status(Some(OperationStatus::new(StatusTone::Neutral, message)));
        }
        self.busy_operation = Some(operation);
    }

    pub fn save_create(&self, experimental_dpi: bool) -> Result<LayoutCommand, LayoutActionError> {
        if self.is_busy() {
            return Err(LayoutActionError::new(
                "Wait for the current change to finish.",
            ));
        }
        let name = self.create_name().trim();
        if name.is_empty() {
            return Err(LayoutActionError::new("Give this layout a name first."));
        }
        Ok(LayoutCommand::CreateProfile {
            name: name.into(),
            scope: self.create_scope,
            experimental_dpi,
        })
    }

    pub fn action_state(&self, profile_id: &str, action: LayoutAction) -> ActionState {
        if self.is_busy() {
            return ActionState::disabled("Wait for the current change to finish.");
        }
        let Some(profile) = self
            .profiles
            .iter()
            .find(|profile| profile.summary.id == profile_id)
        else {
            return ActionState::disabled("This layout no longer exists.");
        };
        match action {
            LayoutAction::Restore => restore_action_state(&profile.restore_availability),
            LayoutAction::ArmToggle if !profile.summary.scope.includes_displays() => {
                ActionState::disabled(
                    "Only layouts that include monitors can restore automatically.",
                )
            }
            LayoutAction::Update | LayoutAction::ArmToggle | LayoutAction::Delete => {
                ActionState::enabled()
            }
        }
    }

    pub fn command_for(
        &self,
        profile_id: &str,
        action: LayoutAction,
        experimental_dpi: bool,
        restore_maximized_windows: bool,
    ) -> Result<LayoutCommand, LayoutActionError> {
        let state = self.action_state(profile_id, action);
        if !state.enabled {
            return Err(LayoutActionError::new(
                state
                    .explanation
                    .unwrap_or_else(|| "This isn't available right now.".into()),
            ));
        }
        Ok(match action {
            LayoutAction::Restore => LayoutCommand::RestoreProfile {
                profile_id: profile_id.into(),
                experimental_dpi,
                restore_maximized_windows,
            },
            LayoutAction::Update => LayoutCommand::UpdateProfile {
                profile_id: profile_id.into(),
                experimental_dpi,
            },
            LayoutAction::ArmToggle => LayoutCommand::ArmProfile {
                profile_id: (self.armed_profile_id.as_deref() != Some(profile_id))
                    .then(|| profile_id.into()),
            },
            LayoutAction::Delete => LayoutCommand::DeleteProfile {
                profile_id: profile_id.into(),
            },
        })
    }

    pub fn apply_event(&mut self, event: LayoutEvent) -> Option<StatusDismissal> {
        match event {
            LayoutEvent::ProfilesChanged {
                profiles,
                armed_profile_id,
            } => {
                self.profiles = profiles;
                self.armed_profile_id = armed_profile_id;
                if let Some((id, _)) = &self.confirming {
                    if !self.profiles.iter().any(|item| &item.summary.id == id) {
                        self.confirming = None;
                    }
                }
                None
            }
            LayoutEvent::OperationStarted { operation } => {
                self.start_operation(operation);
                None
            }
            LayoutEvent::OperationFinished { operation, result } => {
                self.busy_operation = None;
                if matches!(
                    (&operation, &result),
                    (
                        LayoutOperation::CreateProfile,
                        Ok(LayoutOperationSuccess::ProfileCreated { .. })
                    )
                ) {
                    self.cancel_create();
                }
                let status = format_operation_result(&operation, &result)?;
                let routine = status.tone == StatusTone::Neutral && status.details.is_empty();
                self.set_status(Some(status));
                routine.then_some(StatusDismissal {
                    revision: self.status_revision,
                    delay: ROUTINE_NOTICE_DURATION,
                })
            }
        }
    }

    pub fn dismiss_status(&mut self, revision: u64) -> bool {
        if self.status_revision != revision || self.status.is_none() {
            return false;
        }
        self.set_status(None);
        true
    }

    /// Replaces the status and invalidates any pending dismissal of the previous one.
    fn set_status(&mut self, status: Option<OperationStatus>) {
        self.status = status;
        self.status_revision = self.status_revision.wrapping_add(1);
    }
}

fn count(number: usize, noun: &str) -> String {
    format!("{number} {noun}{}", if number == 1 { "" } else { "s" })
}

fn restore_action_state(availability: &ProfileRestoreAvailability) -> ActionState {
    match availability {
        ProfileRestoreAvailability::Ready => ActionState::enabled(),
        ProfileRestoreAvailability::Missing { count: missing } => ActionState::disabled(format!(
            "Connect {} to restore this layout.",
            count(*missing, "more monitor")
        )),
        ProfileRestoreAvailability::Extra { count: extra } => ActionState::disabled(format!(
            "Disconnect {} to restore this layout.",
            count(*extra, "extra monitor")
        )),
        ProfileRestoreAvailability::Ambiguous => {
            ActionState::disabled("Can't tell your monitors apart, so this can't be restored.")
        }
        ProfileRestoreAvailability::Unavailable { .. } => {
            ActionState::disabled("Can't read your monitors right now.")
        }
    }
}

#[derive(Debug, Clone)]
struct OperationStatus {
    message: String,
    details: Vec<String>,
    tone: StatusTone,
}

impl OperationStatus {
    fn new(tone: StatusTone, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            details: Vec::new(),
            tone,
        }
    }

    fn with_details(mut self, details: impl IntoIterator<Item = String>) -> Self {
        self.details.extend(details);
        self
    }
}

/// The message shown while an operation runs, or None for bookkeeping the user did not ask for or
/// can already see reflected in a switch.
fn progress_message(operation: &LayoutOperation) -> Option<&'static str> {
    match operation {
        LayoutOperation::CreateProfile => Some("Saving layout…"),
        LayoutOperation::UpdateProfile { .. } => Some("Updating layout…"),
        LayoutOperation::RestoreProfile { .. } => Some("Restoring layout…"),
        LayoutOperation::DeleteProfile { .. }
        | LayoutOperation::ArmProfile { .. }
        | LayoutOperation::TopologyChanged
        | LayoutOperation::SetExperimentalDpi { .. }
        | LayoutOperation::SetRestoreMaximizedWindows { .. }
        | LayoutOperation::RefreshProfiles
        | LayoutOperation::Shutdown => None,
    }
}

fn failure_message(operation: &LayoutOperation) -> &'static str {
    match operation {
        LayoutOperation::CreateProfile => "Couldn't save the layout.",
        LayoutOperation::UpdateProfile { .. } => "Couldn't update the layout.",
        LayoutOperation::RestoreProfile { .. } => "Couldn't restore the layout.",
        LayoutOperation::DeleteProfile { .. } => "Couldn't delete the layout.",
        LayoutOperation::ArmProfile { .. } => "Couldn't change automatic restore.",
        LayoutOperation::TopologyChanged => "Couldn't check your monitors.",
        LayoutOperation::SetExperimentalDpi { .. }
        | LayoutOperation::SetRestoreMaximizedWindows { .. } => "Couldn't change that option.",
        LayoutOperation::RefreshProfiles => "Couldn't load your layouts.",
        LayoutOperation::Shutdown => "Couldn't stop the layout service.",
    }
}

fn format_operation_result(
    operation: &LayoutOperation,
    result: &LayoutOperationResult,
) -> Option<OperationStatus> {
    let success = match result {
        Ok(success) => success,
        Err(failure) => {
            return Some(
                OperationStatus::new(StatusTone::Error, failure_message(operation))
                    .with_details([failure.message.clone()]),
            );
        }
    };
    Some(match success {
        LayoutOperationSuccess::ProfileCreated { warnings, .. } => {
            saved_status("Layout saved.", warnings)
        }
        LayoutOperationSuccess::ProfileUpdated { warnings, .. } => {
            saved_status("Layout updated.", warnings)
        }
        LayoutOperationSuccess::RestoreCompleted { report } => format_restore_status(report),
        LayoutOperationSuccess::ProfileDeleted { .. } => {
            OperationStatus::new(StatusTone::Neutral, "Layout deleted.")
        }
        LayoutOperationSuccess::WaitingForMonitors { missing } => OperationStatus::new(
            StatusTone::Neutral,
            format!(
                "Your layout will be restored once {} connected.",
                if *missing == 1 {
                    "1 more monitor is".into()
                } else {
                    format!("{missing} more monitors are")
                }
            ),
        ),
        LayoutOperationSuccess::Skipped { reason } => OperationStatus::new(
            StatusTone::Warning,
            "Your layout wasn't restored automatically.",
        )
        .with_details([reason.clone()]),
        LayoutOperationSuccess::NoChange { .. } => {
            OperationStatus::new(StatusTone::Neutral, "Everything is already in place.")
        }
        LayoutOperationSuccess::ArmChanged { .. }
        | LayoutOperationSuccess::ProfilesRefreshed
        | LayoutOperationSuccess::TopologyChangeQueued
        | LayoutOperationSuccess::ExperimentalDpiChanged { .. }
        | LayoutOperationSuccess::RestoreMaximizedWindowsChanged { .. }
        | LayoutOperationSuccess::Shutdown => return None,
    })
}

fn saved_status(message: &str, warnings: &[String]) -> OperationStatus {
    if warnings.is_empty() {
        OperationStatus::new(StatusTone::Neutral, message)
    } else {
        OperationStatus::new(
            StatusTone::Warning,
            format!("{message} Some monitor settings couldn't be read."),
        )
        .with_details(warnings.iter().cloned())
    }
}

fn format_restore_status(report: &RestoreReport) -> OperationStatus {
    match &report.topology {
        TopologyOutcome::Failed(reason) => {
            return OperationStatus::new(StatusTone::Error, "Couldn't rearrange your monitors.")
                .with_details([reason.clone()])
                .with_details(report.warnings.iter().cloned());
        }
        TopologyOutcome::RolledBack => {
            return OperationStatus::new(
                StatusTone::Error,
                "Couldn't rearrange your monitors, so they were put back as they were.",
            )
            .with_details(report.warnings.iter().cloned());
        }
        TopologyOutcome::Skipped(reason) => {
            return OperationStatus::new(
                StatusTone::Warning,
                "Not restored: the connected monitors don't match this layout.",
            )
            .with_details([reason.clone()])
            .with_details(report.warnings.iter().cloned());
        }
        TopologyOutcome::NotRequested
        | TopologyOutcome::AlreadyMatching
        | TopologyOutcome::Applied => {}
    }

    let not_open = report
        .skipped_windows
        .iter()
        .filter(|window| window.reason == MISSING_WINDOW_REASON)
        .count();
    let not_moved = report.skipped_windows.len() - not_open;
    let uncertain = report.indeterminate_windows.len();

    let mut sentences = Vec::new();
    if not_open > 0 && report.restored_windows + not_moved + uncertain == 0 {
        sentences.push("None of the saved windows are open.".into());
    } else if report.restored_windows + report.skipped_windows.len() + uncertain > 0 {
        sentences.push(format!(
            "Put back {}.",
            count(report.restored_windows, "window")
        ));
        if not_open > 0 {
            let verb = if not_open == 1 { "isn't" } else { "aren't" };
            sentences.push(format!("{not_open} {verb} open."));
        }
    } else if matches!(report.topology, TopologyOutcome::Applied) {
        sentences.push("Monitors restored.".into());
    } else {
        sentences.push("Everything is already in place.".into());
    }
    if not_moved > 0 {
        sentences.push(format!("{not_moved} couldn't be moved."));
    }
    if uncertain > 0 {
        sentences.push(format!("{uncertain} may be slightly off."));
    }

    let mut details: Vec<_> = report
        .skipped_windows
        .iter()
        .chain(&report.indeterminate_windows)
        .map(window_detail)
        .collect();
    let dpi_failed = match &report.dpi {
        DpiOutcome::Failed(reason) => {
            sentences.push("Display scaling wasn't restored.".into());
            details.push(reason.clone());
            true
        }
        DpiOutcome::Skipped(reason) => {
            details.push(reason.clone());
            false
        }
        DpiOutcome::NotRequested | DpiOutcome::Applied => false,
    };
    details.extend(report.warnings.iter().cloned());

    let tone = if not_moved > 0 || uncertain > 0 || dpi_failed || !report.warnings.is_empty() {
        StatusTone::Warning
    } else {
        StatusTone::Neutral
    };
    OperationStatus::new(tone, sentences.join(" ")).with_details(details)
}

fn window_detail(window: &SkippedWindow) -> String {
    let title = if window.identity.title.trim().is_empty() {
        window
            .identity
            .executable_path
            .rsplit(['\\', '/'])
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or("Untitled window")
    } else {
        window.identity.title.trim()
    };
    format!("{title}: {}", friendly_window_reason(&window.reason))
}

/// Rewords the common outcomes; anything unusual is passed through so it can still be diagnosed.
fn friendly_window_reason(reason: &str) -> &str {
    if reason == MISSING_WINDOW_REASON {
        "not open"
    } else if reason.contains("open window is ambiguous") {
        "several similar windows are open, so it wasn't clear which one to move"
    } else if reason.contains("opt-in setting") {
        "it was maximized, and restoring maximized windows is turned off in Options"
    } else if reason.contains("unresponsive") {
        "the app isn't responding"
    } else if reason.contains("monitor fingerprint is missing") {
        "its monitor isn't connected"
    } else if reason.contains("SetWindowPlacement failed") {
        "Windows didn't allow it. The app may be running as administrator"
    } else {
        reason
    }
}

pub(crate) struct LayoutsTab {
    pub model: LayoutsViewModel,
    name_input: Entity<InputState>,
    list_scroll: ScrollHandle,
    options_open: bool,
    details_open: bool,
    _name_submitted: Subscription,
}

impl LayoutsTab {
    pub fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Name, for example Work desk"));
        let name_submitted =
            cx.subscribe_in(&name_input, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    save_new_layout(this, cx);
                }
            });
        Self {
            model: LayoutsViewModel::default(),
            name_input,
            list_scroll: ScrollHandle::new(),
            options_open: false,
            details_open: false,
            _name_submitted: name_submitted,
        }
    }

    pub fn apply_event(&mut self, event: LayoutEvent) -> Option<StatusDismissal> {
        let created = matches!(
            &event,
            LayoutEvent::OperationFinished {
                result: Ok(LayoutOperationSuccess::ProfileCreated { .. }),
                ..
            }
        );
        let dismissal = self.model.apply_event(event);
        if self.model.status_details().is_empty() {
            self.details_open = false;
        }
        if created {
            // New layouts are added at the end of the list.
            self.list_scroll.scroll_to_bottom();
        }
        dismissal
    }

    pub fn render(
        &self,
        experimental_dpi_restore: bool,
        restore_maximized_windows: bool,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        let page = if self.model.is_creating() {
            self.render_new_layout(cx)
        } else if self.options_open {
            render_options(experimental_dpi_restore, restore_maximized_windows, cx)
        } else {
            self.render_saved_layouts(cx)
        };
        div()
            .id("layouts-root")
            .size_full()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .gap_3()
            .children(self.render_status(cx))
            .child(page)
            .into_any_element()
    }

    fn render_status(&self, cx: &mut Context<SettingsView>) -> Option<Div> {
        let message = self.model.status_message()?.to_owned();
        let details = self.model.status_details();
        let color = match self.model.status_tone() {
            StatusTone::Error => HideIconsTheme::danger(),
            StatusTone::Warning => HideIconsTheme::warning(),
            StatusTone::Neutral => HideIconsTheme::text_primary(),
        };
        let border = match self.model.status_tone() {
            StatusTone::Neutral => HideIconsTheme::border(),
            _ => color,
        };
        Some(
            div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_2()
                .px_3()
                .py_1p5()
                .rounded_sm()
                .border_1()
                .border_color(border)
                .text_sm()
                .child(
                    div()
                        .id("layout-operation-status")
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_color(color)
                                .child(message),
                        )
                        .when(!details.is_empty(), |row| {
                            row.child(
                                Button::new("layout-status-details")
                                    .ghost()
                                    .small()
                                    .label(if self.details_open {
                                        "Hide details"
                                    } else {
                                        "Details"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.layouts.details_open = !this.layouts.details_open;
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(!self.model.is_busy(), |row| {
                            row.child(
                                Button::new("layout-status-close")
                                    .ghost()
                                    .small()
                                    .label("×")
                                    .tooltip("Dismiss")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.layouts.model.close_status();
                                        this.layouts.details_open = false;
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .when(self.details_open && !details.is_empty(), |status| {
                    status.child(
                        div()
                            .id("layout-status-detail-list")
                            .max_h(px(96.0))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .text_xs()
                            .text_color(HideIconsTheme::text_supporting())
                            .children(
                                details
                                    .iter()
                                    .map(|detail| div().flex_shrink_0().child(detail.clone())),
                            ),
                    )
                }),
        )
    }

    fn render_saved_layouts(&self, cx: &mut Context<SettingsView>) -> Div {
        let busy = self.model.is_busy();
        let profiles = self.model.profiles();
        let header = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_sm()
                    .text_color(HideIconsTheme::text_supporting())
                    .child("Save where everything is now, then put it back with one click."),
            )
            .child(
                Button::new("layout-options")
                    .ghost()
                    .small()
                    .label("Options")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.layouts.options_open = true;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("new-layout-profile")
                    .primary()
                    .small()
                    .label("Save current layout")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.layouts.model.begin_create();
                        this.layouts.name_input.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                            input.focus(window, cx);
                        });
                        cx.notify();
                    })),
            );

        let list = if profiles.is_empty() {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("No layouts yet"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(HideIconsTheme::text_supporting())
                        .child("Arrange your windows how you like them, then save the layout."),
                )
        } else {
            div()
                .relative()
                .flex_1()
                .min_h(px(0.0))
                .child(
                    div()
                        .id("saved-layouts-list")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.list_scroll)
                        .pr_4()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .children(profiles.iter().map(|profile| self.render_card(profile, cx))),
                )
                .child(div().absolute().inset_0().child(
                    Scrollbar::vertical(&self.list_scroll).scrollbar_show(ScrollbarShow::Always),
                ))
        };

        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .gap_3()
            .child(header)
            .child(list)
    }

    fn render_card(&self, profile: &ProfileStatus, cx: &mut Context<SettingsView>) -> Div {
        let summary = &profile.summary;
        let id = summary.id.as_str();
        let automatic = self.model.armed_profile_id() == Some(id);
        // Why it can't be restored, but not the momentary "wait" while something else is running.
        let blocked = restore_action_state(&profile.restore_availability).explanation;

        let actions = match self.model.confirming(id) {
            Some(action) => {
                let (question, label) = match action {
                    LayoutAction::Delete => ("Delete this layout?", "Delete"),
                    _ => ("Replace with what's on screen now?", "Replace"),
                };
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().child(question))
                    .child(self.card_button(id, action, label, cx).map(|button| {
                        if action == LayoutAction::Delete {
                            button.danger()
                        } else {
                            button.primary()
                        }
                    }))
                    .child(
                        Button::new(SharedString::from(format!("layout-cancel-{id}")))
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.layouts.model.cancel_confirm();
                                cx.notify();
                            })),
                    )
            }
            None => div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    self.card_button(id, LayoutAction::Delete, "Delete", cx)
                        .ghost(),
                )
                .child(
                    self.card_button(id, LayoutAction::Update, "Update", cx)
                        .ghost()
                        .tooltip("Replace this layout with what's on screen now"),
                )
                .child(
                    self.card_button(id, LayoutAction::Restore, "Restore", cx)
                        .primary(),
                ),
        };

        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_sm()
            .border_1()
            .border_color(if automatic {
                HideIconsTheme::primary()
            } else {
                HideIconsTheme::border()
            })
            .bg(HideIconsTheme::surface())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .child(
                                div()
                                    // Not truncate(): gpui keeps the unshortened text when
                                    // wrapping is off and the width is flexible.
                                    .line_clamp(1)
                                    .text_ellipsis()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(summary.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(HideIconsTheme::text_supporting())
                                    .child(describe_contents(summary)),
                            ),
                    )
                    .child(div().flex_shrink_0().child(actions)),
            )
            .children(blocked.map(|reason| {
                div()
                    .text_xs()
                    .text_color(HideIconsTheme::warning())
                    .child(reason)
            }))
            .when(summary.scope.includes_displays(), |card| {
                let toggle_id = id.to_owned();
                card.child(
                    Switch::new(SharedString::from(format!("layout-automatic-{id}")))
                        .small()
                        .checked(automatic)
                        .disabled(self.model.is_busy())
                        .label("Restore when monitors reconnect")
                        .text_color(HideIconsTheme::text_supporting())
                        .on_click(cx.listener(move |this, _: &bool, _, cx| {
                            run_action(this, &toggle_id, LayoutAction::ArmToggle, cx);
                        })),
                )
            })
    }

    /// A button that runs `action`, asking for confirmation first when it needs one.
    fn card_button(
        &self,
        profile_id: &str,
        action: LayoutAction,
        label: &'static str,
        cx: &mut Context<SettingsView>,
    ) -> Button {
        let id = profile_id.to_owned();
        Button::new(SharedString::from(format!("layout-{label}-{profile_id}")))
            .small()
            .label(label)
            .disabled(!self.model.action_state(profile_id, action).enabled)
            .on_click(cx.listener(move |this, _, _, cx| {
                let model = &mut this.layouts.model;
                if action.needs_confirmation() && model.confirming(&id) != Some(action) {
                    model.ask_to_confirm(&id, action);
                    cx.notify();
                } else {
                    run_action(this, &id, action, cx);
                }
            }))
    }

    fn render_new_layout(&self, cx: &mut Context<SettingsView>) -> Div {
        let busy = self.model.is_busy();
        let scope = self.model.create_scope();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Save current layout"),
            )
            .child(Input::new(&self.name_input))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(HideIconsTheme::text_supporting())
                            .child("What should it remember?"),
                    )
                    .child(
                        RadioGroup::vertical("layout-profile-scope")
                            .selected_index(
                                SCOPE_CHOICES
                                    .iter()
                                    .position(|(choice, _)| *choice == scope),
                            )
                            .disabled(busy)
                            .on_click(cx.listener(|this, index: &usize, _, cx| {
                                if let Some((scope, _)) = SCOPE_CHOICES.get(*index) {
                                    this.layouts.model.set_create_scope(*scope);
                                    cx.notify();
                                }
                            }))
                            .children(SCOPE_CHOICES.map(|(_, label)| label)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("save-layout-profile")
                            .primary()
                            .small()
                            .label("Save")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| save_new_layout(this, cx))),
                    )
                    .child(
                        Button::new("cancel-layout-profile")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.layouts.model.cancel_create();
                                this.layouts.model.close_status();
                                cx.notify();
                            })),
                    ),
            )
    }
}

const SCOPE_CHOICES: [(ProfileScope, &str); 3] = [
    (ProfileScope::DisplaysAndWindows, "Windows and monitors"),
    (ProfileScope::WindowsOnly, "Only windows"),
    (ProfileScope::DisplaysOnly, "Only monitors"),
];

fn render_options(
    experimental_dpi_restore: bool,
    restore_maximized_windows: bool,
    cx: &mut Context<SettingsView>,
) -> Div {
    let hint = |text: &'static str| {
        div()
            .pl(px(44.0))
            .text_xs()
            .text_color(HideIconsTheme::text_supporting())
            .child(text)
    };
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Options for all layouts"),
                )
                .child(
                    Button::new("layout-options-done")
                        .primary()
                        .small()
                        .label("Done")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.layouts.options_open = false;
                            cx.notify();
                        })),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(SettingsView::render_toggle(
                    "restore-maximized-windows-toggle",
                    restore_maximized_windows,
                    "Restore maximized windows",
                    |this, _, _, cx| {
                        let enabled = !this.settings.restore_maximized_windows;
                        this.settings.restore_maximized_windows = enabled;
                        this.apply_settings();
                        this.send_layout_command(LayoutCommand::SetRestoreMaximizedWindows {
                            enabled,
                        });
                        cx.notify();
                    },
                    cx,
                ))
                .child(hint("These windows may jump to the front when they are restored.")),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(SettingsView::render_toggle(
                    "experimental-dpi-toggle",
                    experimental_dpi_restore,
                    "Restore display scaling (experimental)",
                    |this, _, _, cx| {
                        let enabled = !this.settings.experimental_dpi_restore;
                        this.settings.experimental_dpi_restore = enabled;
                        this.apply_settings();
                        this.send_layout_command(LayoutCommand::SetExperimentalDpi { enabled });
                        cx.notify();
                    },
                    cx,
                ))
                .child(hint(
                    "Also sets each monitor's scale, such as 125%. A Windows update could break this.",
                )),
        )
}

fn save_new_layout(view: &mut SettingsView, cx: &mut Context<SettingsView>) {
    let name = view.layouts.name_input.read(cx).value().to_string();
    let model = &mut view.layouts.model;
    model.set_create_name(name);
    match model.save_create(view.settings.experimental_dpi_restore) {
        Ok(command) => view.send_layout_command(command),
        Err(error) => model.set_local_error(error.message),
    }
    cx.notify();
}

fn run_action(
    view: &mut SettingsView,
    profile_id: &str,
    action: LayoutAction,
    cx: &mut Context<SettingsView>,
) {
    let command = view.layouts.model.command_for(
        profile_id,
        action,
        view.settings.experimental_dpi_restore,
        view.settings.restore_maximized_windows,
    );
    match command {
        Ok(command) => view.send_layout_command(command),
        Err(error) => view.layouts.model.set_local_error(error.message),
    }
    cx.notify();
}

fn describe_contents(summary: &ProfileSummary) -> String {
    let monitors = count(summary.display_count, "monitor");
    let windows = count(summary.window_count, "window");
    match summary.scope {
        ProfileScope::DisplaysOnly => monitors,
        ProfileScope::WindowsOnly => windows,
        ProfileScope::DisplaysAndWindows => format!("{monitors}, {windows}"),
    }
}
