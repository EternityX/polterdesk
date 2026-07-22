//! Pure layout-profile UI state plus the GPUI tab renderer.

use crate::layout::service::{
    LayoutCommand, LayoutEvent, LayoutOperation, LayoutOperationResult, LayoutOperationSuccess,
    ProfileRestoreAvailability, ProfileStatus,
};
use crate::layout::ProfileScope;
use crate::ui::settings_window::SettingsView;
use crate::ui::theme::HideIconsTheme;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::input::{Input, InputState};
use gpui_component::radio::RadioGroup;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutAction {
    Restore,
    Update,
    ArmToggle,
    Delete,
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
    status_message: Option<String>,
    status_is_error: bool,
}

impl Default for LayoutsViewModel {
    fn default() -> Self {
        Self {
            profiles: Vec::new(),
            armed_profile_id: None,
            creating: false,
            create_name: String::new(),
            create_scope: ProfileScope::DisplaysOnly,
            busy_operation: None,
            status_message: None,
            status_is_error: false,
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
        self.status_message = None;
    }

    pub fn cancel_create(&mut self) {
        self.creating = false;
        self.create_name.clear();
        self.create_scope = ProfileScope::DisplaysOnly;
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
        self.busy_operation.is_some()
    }

    pub fn status_message(&self) -> Option<&str> {
        self.status_message.as_deref()
    }

    pub fn status_is_error(&self) -> bool {
        self.status_is_error
    }

    pub fn set_local_error(&mut self, message: impl Into<String>) {
        self.status_is_error = true;
        self.status_message = Some(message.into());
    }

    pub fn mark_command_sent(&mut self, command: &LayoutCommand) {
        self.busy_operation = Some(match command {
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
            LayoutCommand::RefreshProfiles => LayoutOperation::RefreshProfiles,
            LayoutCommand::Shutdown => LayoutOperation::Shutdown,
        });
        self.status_is_error = false;
        self.status_message = Some("Layout command queued…".into());
    }

    pub fn save_create(&self, experimental_dpi: bool) -> Result<LayoutCommand, LayoutActionError> {
        if self.is_busy() {
            return Err(LayoutActionError::new(
                "Another layout operation is already in progress.",
            ));
        }
        let name = self.create_name().trim();
        if name.is_empty() {
            return Err(LayoutActionError::new(
                "Enter a profile name before saving.",
            ));
        }
        Ok(LayoutCommand::CreateProfile {
            name: name.into(),
            scope: self.create_scope,
            experimental_dpi,
        })
    }

    pub fn action_state(&self, profile_id: &str, action: LayoutAction) -> ActionState {
        if self.is_busy() {
            return ActionState::disabled("Another layout operation is in progress.");
        }
        let Some(profile) = self
            .profiles
            .iter()
            .find(|profile| profile.summary.id == profile_id)
        else {
            return ActionState::disabled("This profile is no longer available.");
        };
        match action {
            LayoutAction::Restore => restore_action_state(&profile.restore_availability),
            LayoutAction::ArmToggle if !profile.summary.scope.includes_displays() => {
                ActionState::disabled("A window-only profile cannot be armed.")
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
    ) -> Result<LayoutCommand, LayoutActionError> {
        let state = self.action_state(profile_id, action);
        if !state.enabled {
            return Err(LayoutActionError::new(
                state
                    .explanation
                    .unwrap_or_else(|| "This action is unavailable.".into()),
            ));
        }
        Ok(match action {
            LayoutAction::Restore => LayoutCommand::RestoreProfile {
                profile_id: profile_id.into(),
                experimental_dpi,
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

    pub fn apply_event(&mut self, event: LayoutEvent) {
        match event {
            LayoutEvent::ProfilesChanged {
                profiles,
                armed_profile_id,
            } => {
                self.profiles = profiles;
                self.armed_profile_id = armed_profile_id;
            }
            LayoutEvent::OperationStarted { operation } => {
                self.busy_operation = Some(operation.clone());
                self.status_is_error = false;
                self.status_message =
                    Some(format!("{}…", operation_present_participle(&operation)));
            }
            LayoutEvent::OperationFinished { operation, result } => {
                self.busy_operation = None;
                self.status_is_error = result.is_err();
                self.status_message = Some(format_operation_result(&operation, &result));
            }
        }
    }
}

fn restore_action_state(availability: &ProfileRestoreAvailability) -> ActionState {
    match availability {
        ProfileRestoreAvailability::Ready => ActionState::enabled(),
        ProfileRestoreAvailability::Missing { count } => ActionState::disabled(format!(
            "Restore requires {count} required monitor(s) that are not connected."
        )),
        ProfileRestoreAvailability::Extra { count } => ActionState::disabled(format!(
            "Restore requires the exact saved monitor set; {count} extra monitor(s) are connected."
        )),
        ProfileRestoreAvailability::Ambiguous => ActionState::disabled(
            "Restore is disabled because the connected monitor identity is ambiguous.",
        ),
        ProfileRestoreAvailability::Unavailable { reason } => ActionState::disabled(format!(
            "Restore availability could not be checked: {reason}"
        )),
    }
}

fn operation_present_participle(operation: &LayoutOperation) -> &'static str {
    match operation {
        LayoutOperation::CreateProfile => "Saving profile",
        LayoutOperation::UpdateProfile { .. } => "Updating profile",
        LayoutOperation::RestoreProfile {
            automatic: true, ..
        } => "Automatically restoring layout",
        LayoutOperation::RestoreProfile {
            automatic: false, ..
        } => "Restoring layout",
        LayoutOperation::DeleteProfile { .. } => "Deleting profile",
        LayoutOperation::ArmProfile { .. } => "Updating auto-restore",
        LayoutOperation::TopologyChanged => "Checking display changes",
        LayoutOperation::SetExperimentalDpi { .. } => "Updating DPI restore setting",
        LayoutOperation::RefreshProfiles => "Refreshing profiles",
        LayoutOperation::Shutdown => "Stopping layout service",
    }
}

fn format_operation_result(operation: &LayoutOperation, result: &LayoutOperationResult) -> String {
    match result {
        Err(failure) => format!("{} failed: {}", operation_label(operation), failure.message),
        Ok(success) => format_success(success),
    }
}

fn operation_label(operation: &LayoutOperation) -> &'static str {
    match operation {
        LayoutOperation::CreateProfile => "Create profile",
        LayoutOperation::UpdateProfile { .. } => "Update profile",
        LayoutOperation::RestoreProfile { .. } => "Restore layout",
        LayoutOperation::DeleteProfile { .. } => "Delete profile",
        LayoutOperation::ArmProfile { .. } => "Auto-restore change",
        LayoutOperation::TopologyChanged => "Display-change check",
        LayoutOperation::SetExperimentalDpi { .. } => "DPI restore setting change",
        LayoutOperation::RefreshProfiles => "Profile refresh",
        LayoutOperation::Shutdown => "Layout service shutdown",
    }
}

fn format_success(success: &LayoutOperationSuccess) -> String {
    match success {
        LayoutOperationSuccess::ProfileCreated { warnings, .. } => {
            with_warnings("Profile saved.", warnings)
        }
        LayoutOperationSuccess::ProfileUpdated { warnings, .. } => {
            with_warnings("Profile updated.", warnings)
        }
        LayoutOperationSuccess::RestoreCompleted { report } => {
            let message = format!(
                "Restore finished: {} window(s) restored, {} skipped.",
                report.restored_windows,
                report.skipped_windows.len() + report.indeterminate_windows.len()
            );
            with_warnings(&message, &report.warnings)
        }
        LayoutOperationSuccess::ProfileDeleted { .. } => "Profile deleted.".into(),
        LayoutOperationSuccess::ArmChanged {
            profile_id: Some(_),
        } => "Automatic restore armed.".into(),
        LayoutOperationSuccess::ArmChanged { profile_id: None } => {
            "Automatic restore disarmed.".into()
        }
        LayoutOperationSuccess::ProfilesRefreshed => "Profiles refreshed.".into(),
        LayoutOperationSuccess::TopologyChangeQueued => "Display change queued.".into(),
        LayoutOperationSuccess::ExperimentalDpiChanged { enabled: true } => {
            "Experimental DPI restoration enabled.".into()
        }
        LayoutOperationSuccess::ExperimentalDpiChanged { enabled: false } => {
            "Experimental DPI restoration disabled.".into()
        }
        LayoutOperationSuccess::WaitingForMonitors { missing } => {
            format!("Waiting for {missing} missing monitor(s).")
        }
        LayoutOperationSuccess::Skipped { reason }
        | LayoutOperationSuccess::NoChange { reason } => reason.clone(),
        LayoutOperationSuccess::Shutdown => "Layout service stopped.".into(),
    }
}

fn with_warnings(message: &str, warnings: &[String]) -> String {
    if warnings.is_empty() {
        message.into()
    } else {
        format!("{message} Warning: {}", warnings.join("; "))
    }
}

pub(crate) struct LayoutsTab {
    pub model: LayoutsViewModel,
    name_input: Entity<InputState>,
}

impl LayoutsTab {
    pub fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Profile name, e.g. Work desk"));
        Self {
            model: LayoutsViewModel::default(),
            name_input,
        }
    }

    pub fn apply_event(&mut self, event: LayoutEvent) {
        self.model.apply_event(event);
    }

    pub fn reset_create_form(&mut self, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.model.cancel_create();
        self.name_input
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    pub fn render(&self, experimental_dpi_restore: bool, cx: &mut Context<SettingsView>) -> Div {
        let busy = self.model.is_busy();
        let profiles = self.model.profiles().to_vec();
        let creating = self.model.is_creating();
        let scope = self.model.create_scope();
        let status = self.model.status_message().map(str::to_owned);
        let status_is_error = self.model.status_is_error();

        let mut content = div()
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
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Saved layouts"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(HideIconsTheme::text_secondary())
                                    .child("Capture and safely restore monitor and window arrangements."),
                            ),
                    )
                    .child(action_button(
                        "new-layout-profile",
                        "New profile",
                        !busy && !creating,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.layouts.model.begin_create();
                            cx.notify();
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .rounded_sm()
                    .border_1()
                    .border_color(HideIconsTheme::border())
                    .bg(HideIconsTheme::surface())
                    .child(SettingsView::render_toggle(
                        "experimental-dpi-toggle",
                        experimental_dpi_restore,
                        "Use experimental DPI restoration",
                        |this, _, _, cx| {
                            this.settings.experimental_dpi_restore =
                                !this.settings.experimental_dpi_restore;
                            let enabled = this.settings.experimental_dpi_restore;
                            this.apply_settings();
                            this.send_layout_command(LayoutCommand::SetExperimentalDpi { enabled });
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(HideIconsTheme::text_secondary())
                            .child("Warning: this opt-in uses unsupported Windows display APIs. A Windows update or display driver may reject or change the result."),
                    ),
            );

        if creating {
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_3()
                    .rounded_sm()
                    .border_1()
                    .border_color(HideIconsTheme::primary())
                    .bg(HideIconsTheme::surface())
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Create a layout profile"),
                    )
                    .child(Input::new(&self.name_input))
                    .child(
                        RadioGroup::horizontal("layout-profile-scope")
                            .selected_index(Some(scope_index(scope)))
                            .disabled(busy)
                            .on_click(cx.listener(|this, index: &usize, _, cx| {
                                this.layouts
                                    .model
                                    .set_create_scope(scope_from_index(*index));
                                cx.notify();
                            }))
                            .child("Displays")
                            .child("Windows")
                            .child("Displays + windows"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(action_button(
                                "save-layout-profile",
                                "Save",
                                !busy,
                                None,
                                cx.listener(|this, _, window, cx| {
                                    let name = this.layouts.name_input.read(cx).value().to_string();
                                    this.layouts.model.set_create_name(name);
                                    match this
                                        .layouts
                                        .model
                                        .save_create(this.settings.experimental_dpi_restore)
                                    {
                                        Ok(command) => {
                                            this.send_layout_command(command);
                                            this.layouts.reset_create_form(window, cx);
                                        }
                                        Err(error) => {
                                            this.layouts.model.set_local_error(error.message);
                                        }
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(action_button(
                                "cancel-layout-profile",
                                "Cancel",
                                !busy,
                                None,
                                cx.listener(|this, _, window, cx| {
                                    this.layouts.reset_create_form(window, cx);
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        }

        if profiles.is_empty() {
            content = content.child(
                div()
                    .p_4()
                    .rounded_sm()
                    .border_1()
                    .border_color(HideIconsTheme::border())
                    .text_sm()
                    .text_color(HideIconsTheme::text_secondary())
                    .child(
                        "No saved layouts yet. Create one from the arrangement you are using now.",
                    ),
            );
        } else {
            content = content.children(profiles.into_iter().map(|profile| {
                let profile_id = profile.summary.id.clone();
                let restore = self.model.action_state(&profile_id, LayoutAction::Restore);
                let update = self.model.action_state(&profile_id, LayoutAction::Update);
                let arm = self
                    .model
                    .action_state(&profile_id, LayoutAction::ArmToggle);
                let delete = self.model.action_state(&profile_id, LayoutAction::Delete);
                let armed = self.model.armed_profile_id() == Some(profile_id.as_str());
                let restore_explanation = restore.explanation.clone();
                let arm_explanation = arm.explanation.clone();

                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_sm()
                    .border_1()
                    .border_color(if armed {
                        HideIconsTheme::primary()
                    } else {
                        HideIconsTheme::border()
                    })
                    .bg(HideIconsTheme::surface())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(profile.summary.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(HideIconsTheme::text_secondary())
                                            .child(format!(
                                                "{} · {} monitor(s) · {} window(s)",
                                                scope_label(profile.summary.scope),
                                                profile.summary.display_count,
                                                profile.summary.window_count
                                            )),
                                    ),
                            )
                            .when(armed, |row| {
                                row.child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .text_xs()
                                        .text_color(HideIconsTheme::primary())
                                        .child("Armed"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .flex_wrap()
                            .child(profile_action_button(
                                &profile_id,
                                LayoutAction::Restore,
                                "Restore",
                                restore,
                                cx,
                            ))
                            .child(profile_action_button(
                                &profile_id,
                                LayoutAction::Update,
                                "Update",
                                update,
                                cx,
                            ))
                            .child(profile_action_button(
                                &profile_id,
                                LayoutAction::ArmToggle,
                                if armed { "Disarm" } else { "Arm" },
                                arm,
                                cx,
                            ))
                            .child(profile_action_button(
                                &profile_id,
                                LayoutAction::Delete,
                                "Delete",
                                delete,
                                cx,
                            )),
                    )
                    .children(
                        [restore_explanation, arm_explanation]
                            .into_iter()
                            .flatten()
                            .map(|explanation| {
                                div()
                                    .text_xs()
                                    .text_color(HideIconsTheme::text_secondary())
                                    .child(explanation)
                            }),
                    )
            }));
        }

        content.children(status.map(|message| {
            div()
                .p_2()
                .rounded_sm()
                .border_1()
                .border_color(if status_is_error {
                    HideIconsTheme::primary()
                } else {
                    HideIconsTheme::border()
                })
                .text_sm()
                .text_color(if status_is_error {
                    HideIconsTheme::primary()
                } else {
                    HideIconsTheme::text_secondary()
                })
                .child(message)
        }))
    }
}

fn profile_action_button(
    profile_id: &str,
    action: LayoutAction,
    label: &'static str,
    state: ActionState,
    cx: &mut Context<SettingsView>,
) -> Stateful<Div> {
    let id = profile_id.to_string();
    action_button(
        SharedString::from(format!("layout-{label}-{profile_id}")),
        label,
        state.enabled,
        state.explanation.as_deref(),
        cx.listener(move |this, _, _, cx| {
            let experimental_dpi = this.settings.experimental_dpi_restore;
            match this
                .layouts
                .model
                .command_for(&id, action, experimental_dpi)
            {
                Ok(command) => this.send_layout_command(command),
                Err(error) => this.layouts.model.set_local_error(error.message),
            }
            cx.notify();
        }),
    )
}

fn action_button(
    id: impl Into<ElementId>,
    label: &'static str,
    enabled: bool,
    _explanation: Option<&str>,
    listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_sm()
        .border_1()
        .border_color(HideIconsTheme::border())
        .bg(HideIconsTheme::background())
        .text_sm()
        .opacity(if enabled { 1.0 } else { 0.45 })
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.bg(HideIconsTheme::border()))
                .on_mouse_down(MouseButton::Left, listener)
        })
        .child(label)
}

fn scope_index(scope: ProfileScope) -> usize {
    match scope {
        ProfileScope::DisplaysOnly => 0,
        ProfileScope::WindowsOnly => 1,
        ProfileScope::DisplaysAndWindows => 2,
    }
}

fn scope_from_index(index: usize) -> ProfileScope {
    match index {
        1 => ProfileScope::WindowsOnly,
        2 => ProfileScope::DisplaysAndWindows,
        _ => ProfileScope::DisplaysOnly,
    }
}

fn scope_label(scope: ProfileScope) -> &'static str {
    match scope {
        ProfileScope::DisplaysOnly => "Displays",
        ProfileScope::WindowsOnly => "Windows",
        ProfileScope::DisplaysAndWindows => "Displays + windows",
    }
}
