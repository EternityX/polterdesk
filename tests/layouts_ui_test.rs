use polterdesk::layout::service::{
    LayoutCommand, LayoutEvent, LayoutOperation, LayoutOperationSuccess,
    ProfileRestoreAvailability, ProfileStatus,
};
use polterdesk::layout::{ProfileScope, ProfileSummary};
use polterdesk::ui::layouts_tab::{LayoutAction, LayoutsViewModel};
use polterdesk::winapi_thread::{
    enqueue_topology_changed, should_enqueue_topology, should_shutdown_winapi,
    shutdown_allows_join, WM_SHUTDOWN,
};
use std::sync::mpsc;
use windows::Win32::UI::WindowsAndMessaging::{
    DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, DBT_DEVTYP_DEVICEINTERFACE, WM_DEVICECHANGE,
    WM_DISPLAYCHANGE,
};

fn profile(
    id: &str,
    scope: ProfileScope,
    availability: ProfileRestoreAvailability,
) -> ProfileStatus {
    ProfileStatus {
        summary: ProfileSummary {
            id: id.into(),
            name: format!("Profile {id}"),
            scope,
            display_count: usize::from(scope.includes_displays()),
            window_count: usize::from(scope.includes_windows()),
        },
        restore_availability: availability,
    }
}

#[test]
fn layouts_view_model_builds_trimmed_create_command_and_cancel_resets_form() {
    let mut model = LayoutsViewModel::default();
    model.begin_create();
    model.set_create_name("  Work desk  ");
    model.set_create_scope(ProfileScope::DisplaysAndWindows);

    assert_eq!(
        model.save_create(true),
        Ok(LayoutCommand::CreateProfile {
            name: "Work desk".into(),
            scope: ProfileScope::DisplaysAndWindows,
            experimental_dpi: true,
        })
    );

    model.cancel_create();
    assert!(!model.is_creating());
    assert_eq!(model.create_name(), "");
    assert_eq!(model.create_scope(), ProfileScope::DisplaysOnly);
}

#[test]
fn layouts_view_model_disables_unsafe_actions_with_specific_explanations() {
    let profiles = vec![
        profile(
            "windows",
            ProfileScope::WindowsOnly,
            ProfileRestoreAvailability::Ready,
        ),
        profile(
            "missing",
            ProfileScope::DisplaysOnly,
            ProfileRestoreAvailability::Missing { count: 2 },
        ),
        profile(
            "ambiguous",
            ProfileScope::DisplaysOnly,
            ProfileRestoreAvailability::Ambiguous,
        ),
    ];
    let mut model = LayoutsViewModel::default();
    model.apply_event(LayoutEvent::ProfilesChanged {
        profiles,
        armed_profile_id: None,
    });

    let arm = model.action_state("windows", LayoutAction::ArmToggle);
    assert!(!arm.enabled);
    assert!(arm.explanation.unwrap().contains("window-only"));

    let missing = model.action_state("missing", LayoutAction::Restore);
    assert!(!missing.enabled);
    assert!(missing.explanation.unwrap().contains("2 required monitor"));

    let ambiguous = model.action_state("ambiguous", LayoutAction::Restore);
    assert!(!ambiguous.enabled);
    assert!(ambiguous.explanation.unwrap().contains("ambiguous"));
}

#[test]
fn layouts_view_model_turns_actions_into_commands_and_tracks_events() {
    let mut model = LayoutsViewModel::default();
    model.apply_event(LayoutEvent::ProfilesChanged {
        profiles: vec![profile(
            "desk",
            ProfileScope::DisplaysAndWindows,
            ProfileRestoreAvailability::Ready,
        )],
        armed_profile_id: Some("desk".into()),
    });

    assert_eq!(
        model.command_for("desk", LayoutAction::Restore, true),
        Ok(LayoutCommand::RestoreProfile {
            profile_id: "desk".into(),
            experimental_dpi: true,
        })
    );
    assert_eq!(
        model.command_for("desk", LayoutAction::ArmToggle, false),
        Ok(LayoutCommand::ArmProfile { profile_id: None })
    );

    let operation = LayoutOperation::UpdateProfile {
        profile_id: "desk".into(),
    };
    model.apply_event(LayoutEvent::OperationStarted {
        operation: operation.clone(),
    });
    assert!(model.is_busy());
    model.apply_event(LayoutEvent::OperationFinished {
        operation,
        result: Ok(LayoutOperationSuccess::ProfileUpdated {
            profile_id: "desk".into(),
            warnings: vec!["DPI query unavailable".into()],
        }),
    });
    assert!(!model.is_busy());
    assert!(model.status_message().unwrap().contains("updated"));
    assert!(model
        .status_message()
        .unwrap()
        .contains("DPI query unavailable"));
}

#[test]
fn notification_policy_accepts_display_and_monitor_interface_changes_only() {
    assert!(should_enqueue_topology(WM_DISPLAYCHANGE, 0, None, false));
    assert!(should_enqueue_topology(
        WM_DEVICECHANGE,
        DBT_DEVICEARRIVAL,
        Some(DBT_DEVTYP_DEVICEINTERFACE.0),
        true,
    ));
    assert!(should_enqueue_topology(
        WM_DEVICECHANGE,
        DBT_DEVICEREMOVECOMPLETE,
        Some(DBT_DEVTYP_DEVICEINTERFACE.0),
        true,
    ));
    assert!(!should_enqueue_topology(
        WM_DEVICECHANGE,
        DBT_DEVICEARRIVAL,
        Some(DBT_DEVTYP_DEVICEINTERFACE.0),
        false,
    ));
    assert!(!should_enqueue_topology(0x0200, 0, None, false));
}

#[test]
fn topology_enqueue_uses_a_dedicated_command_sender() {
    let (sender, receiver) = mpsc::channel();

    enqueue_topology_changed(Some(&sender));

    assert_eq!(receiver.try_recv(), Ok(LayoutCommand::TopologyChanged));
}

#[test]
fn winapi_shutdown_policy_recognizes_only_the_custom_shutdown_message() {
    assert!(should_shutdown_winapi(WM_SHUTDOWN));
    assert!(!should_shutdown_winapi(WM_DISPLAYCHANGE));
}

#[test]
fn winapi_shutdown_never_joins_a_live_unsignaled_thread() {
    assert!(shutdown_allows_join(false, true, false, false));
    assert!(shutdown_allows_join(false, false, true, false));
    assert!(shutdown_allows_join(false, false, false, true));
    assert!(shutdown_allows_join(true, false, false, false));
    assert!(!shutdown_allows_join(false, false, false, false));
}
