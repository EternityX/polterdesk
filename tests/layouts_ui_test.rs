use polterdesk::layout::service::{
    LayoutCommand, LayoutCommandSender, LayoutEvent, LayoutOperation, LayoutOperationFailure,
    LayoutOperationSuccess, ProfileRestoreAvailability, ProfileStatus,
};
use polterdesk::layout::{
    DpiOutcome, ProfileScope, ProfileSummary, RestoreReport, SkippedWindow, TopologyOutcome,
    WindowIdentity,
};
use polterdesk::ui::layouts_tab::{LayoutAction, LayoutsViewModel, StatusTone};
use polterdesk::winapi_thread::{
    enqueue_topology_changed, should_enqueue_topology, should_shutdown_winapi,
    shutdown_allows_join, WM_SHUTDOWN,
};
use std::sync::mpsc;
use std::time::Duration;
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
        model.command_for("desk", LayoutAction::Restore, true, true),
        Ok(LayoutCommand::RestoreProfile {
            profile_id: "desk".into(),
            experimental_dpi: true,
            restore_maximized_windows: true,
        })
    );
    assert_eq!(
        model.command_for("desk", LayoutAction::ArmToggle, false, false),
        Ok(LayoutCommand::ArmProfile { profile_id: None })
    );

    model.mark_command_sent(&LayoutCommand::SetRestoreMaximizedWindows { enabled: true });
    assert_eq!(
        model.busy_operation(),
        Some(&LayoutOperation::SetRestoreMaximizedWindows { enabled: true })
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

fn finish_restore(model: &mut LayoutsViewModel, report: RestoreReport) {
    model.apply_event(LayoutEvent::OperationFinished {
        operation: LayoutOperation::RestoreProfile {
            profile_id: "desk".into(),
            automatic: false,
        },
        result: Ok(LayoutOperationSuccess::RestoreCompleted { report }),
    });
}

#[test]
fn layouts_restore_status_surfaces_topology_failure_reason_as_error() {
    let mut model = LayoutsViewModel::default();
    finish_restore(
        &mut model,
        RestoreReport {
            topology: TopologyOutcome::Failed("display driver rejected the layout".into()),
            dpi: DpiOutcome::NotRequested,
            ..Default::default()
        },
    );

    assert_eq!(model.status_tone(), StatusTone::Error);
    let status = model.status_message().unwrap();
    assert!(status.contains("Topology: failed"));
    assert!(status.contains("display driver rejected the layout"));
    assert!(status.contains("DPI: not requested"));
}

#[test]
fn layouts_restore_status_treats_rolled_back_topology_as_error() {
    let mut model = LayoutsViewModel::default();
    finish_restore(
        &mut model,
        RestoreReport {
            topology: TopologyOutcome::RolledBack,
            dpi: DpiOutcome::NotRequested,
            ..Default::default()
        },
    );

    assert_eq!(model.status_tone(), StatusTone::Error);
    assert!(model
        .status_message()
        .unwrap()
        .contains("Topology: rolled back"));
}

#[test]
fn layouts_restore_status_surfaces_skipped_topology_reason_as_warning() {
    let mut model = LayoutsViewModel::default();
    finish_restore(
        &mut model,
        RestoreReport {
            topology: TopologyOutcome::Skipped("saved monitor is disconnected".into()),
            dpi: DpiOutcome::NotRequested,
            ..Default::default()
        },
    );

    assert_eq!(model.status_tone(), StatusTone::Warning);
    let status = model.status_message().unwrap();
    assert!(status.contains("Topology: skipped"));
    assert!(status.contains("saved monitor is disconnected"));
}

#[test]
fn layouts_restore_status_surfaces_dpi_failure_reason_as_warning() {
    let mut model = LayoutsViewModel::default();
    finish_restore(
        &mut model,
        RestoreReport {
            topology: TopologyOutcome::Applied,
            dpi: DpiOutcome::Failed("DPI setter is unavailable".into()),
            ..Default::default()
        },
    );

    assert_eq!(model.status_tone(), StatusTone::Warning);
    let status = model.status_message().unwrap();
    assert!(status.contains("Topology: applied"));
    assert!(status.contains("DPI: failed"));
    assert!(status.contains("DPI setter is unavailable"));
}

#[test]
fn layouts_restore_status_warns_with_warning_and_indeterminate_reasons() {
    let mut model = LayoutsViewModel::default();
    finish_restore(
        &mut model,
        RestoreReport {
            topology: TopologyOutcome::AlreadyMatching,
            dpi: DpiOutcome::Skipped("experimental DPI restore is disabled".into()),
            indeterminate_windows: vec![SkippedWindow {
                identity: WindowIdentity {
                    title: "Editor".into(),
                    ..Default::default()
                },
                reason: "window changed before placement could be verified".into(),
            }],
            warnings: vec!["one elevated window could not be inspected".into()],
            ..Default::default()
        },
    );

    assert_eq!(model.status_tone(), StatusTone::Warning);
    let status = model.status_message().unwrap();
    assert!(status.contains("DPI: skipped"));
    assert!(status.contains("experimental DPI restore is disabled"));
    assert!(status.contains("window changed before placement could be verified"));
    assert!(status.contains("one elevated window could not be inspected"));
}

#[test]
fn layouts_restore_status_keeps_successful_and_noop_outcomes_neutral() {
    for topology in [TopologyOutcome::Applied, TopologyOutcome::AlreadyMatching] {
        let mut model = LayoutsViewModel::default();
        finish_restore(
            &mut model,
            RestoreReport {
                topology,
                dpi: DpiOutcome::Applied,
                ..Default::default()
            },
        );

        assert_eq!(model.status_tone(), StatusTone::Neutral);
    }
}

#[test]
fn layouts_automatic_no_change_notice_expires_after_four_seconds() {
    let mut model = LayoutsViewModel::default();
    let dismissal = model
        .apply_event(LayoutEvent::OperationFinished {
            operation: LayoutOperation::RestoreProfile {
                profile_id: "desk".into(),
                automatic: true,
            },
            result: Ok(LayoutOperationSuccess::NoChange {
                reason: "current topology already canonically matches the armed profile".into(),
            }),
        })
        .expect("automatic no-change notices should be transient");

    assert_eq!(dismissal.delay(), Duration::from_secs(4));
    assert!(model
        .status_message()
        .unwrap()
        .contains("current topology already"));
    assert!(model.dismiss_status(dismissal.revision()));
    assert_eq!(model.status_message(), None);
}

#[test]
fn layouts_stale_notice_timer_does_not_clear_a_newer_status() {
    let mut model = LayoutsViewModel::default();
    let dismissal = model
        .apply_event(LayoutEvent::OperationFinished {
            operation: LayoutOperation::RestoreProfile {
                profile_id: "desk".into(),
                automatic: true,
            },
            result: Ok(LayoutOperationSuccess::NoChange {
                reason: "current topology already canonically matches the armed profile".into(),
            }),
        })
        .expect("automatic no-change notices should be transient");

    model.apply_event(LayoutEvent::OperationStarted {
        operation: LayoutOperation::UpdateProfile {
            profile_id: "desk".into(),
        },
    });

    assert!(!model.dismiss_status(dismissal.revision()));
    assert!(model.status_message().unwrap().contains("Updating profile"));
}

#[test]
fn layouts_create_form_survives_enqueue_and_failed_capture_or_persistence() {
    let mut model = LayoutsViewModel::default();
    model.begin_create();
    model.set_create_name("Studio desk");
    model.set_create_scope(ProfileScope::DisplaysAndWindows);
    let command = model.save_create(false).unwrap();
    model.mark_command_sent(&command);

    assert!(model.is_creating());
    assert_eq!(model.create_name(), "Studio desk");
    assert_eq!(model.create_scope(), ProfileScope::DisplaysAndWindows);

    model.apply_event(LayoutEvent::OperationFinished {
        operation: LayoutOperation::CreateProfile,
        result: Err(LayoutOperationFailure {
            message: "display capture failed".into(),
        }),
    });

    assert!(model.is_creating());
    assert_eq!(model.create_name(), "Studio desk");
    assert_eq!(model.create_scope(), ProfileScope::DisplaysAndWindows);
    assert_eq!(model.status_tone(), StatusTone::Error);
}

#[test]
fn layouts_create_form_resets_only_after_matching_profile_created_success() {
    let mut model = LayoutsViewModel::default();
    model.begin_create();
    model.set_create_name("Studio desk");
    model.set_create_scope(ProfileScope::WindowsOnly);

    model.apply_event(LayoutEvent::OperationFinished {
        operation: LayoutOperation::UpdateProfile {
            profile_id: "existing".into(),
        },
        result: Ok(LayoutOperationSuccess::ProfileCreated {
            profile_id: "new".into(),
            warnings: Vec::new(),
        }),
    });
    assert!(model.is_creating());
    assert_eq!(model.create_name(), "Studio desk");

    model.apply_event(LayoutEvent::OperationFinished {
        operation: LayoutOperation::CreateProfile,
        result: Ok(LayoutOperationSuccess::ProfileCreated {
            profile_id: "new".into(),
            warnings: Vec::new(),
        }),
    });

    assert!(!model.is_creating());
    assert_eq!(model.create_name(), "");
    assert_eq!(model.create_scope(), ProfileScope::DisplaysOnly);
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
    let sender = LayoutCommandSender::new(sender);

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
