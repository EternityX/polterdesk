use polterdesk::layout::service::{
    LayoutCommand, LayoutCommandSender, LayoutEvent, LayoutOperation, LayoutOperationFailure,
    LayoutOperationSuccess, ProfileRestoreAvailability, ProfileStatus,
};
use polterdesk::layout::windows::MISSING_WINDOW_REASON;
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

fn two_layouts() -> LayoutsViewModel {
    let mut model = LayoutsViewModel::default();
    model.apply_event(LayoutEvent::ProfilesChanged {
        profiles: ["work", "play"]
            .map(|id| {
                profile(
                    id,
                    ProfileScope::WindowsOnly,
                    ProfileRestoreAvailability::Ready,
                )
            })
            .into(),
        armed_profile_id: None,
    });
    model
}

#[test]
fn layouts_rename_edits_one_layout_until_it_is_saved() {
    let mut model = two_layouts();
    model.ask_to_confirm("work", LayoutAction::Delete);
    model.begin_rename("work");
    assert_eq!(model.renaming(), Some("work"));
    assert_eq!(model.confirming("work"), None);

    let command = LayoutCommand::RenameProfile {
        profile_id: "work".into(),
        name: "Office".into(),
    };
    assert_eq!(model.save_rename("  Office "), Ok(Some(command.clone())));
    model.mark_command_sent(&command);
    assert!(model.is_busy());

    let operation = LayoutOperation::RenameProfile {
        profile_id: "work".into(),
    };
    model.apply_event(LayoutEvent::OperationFinished {
        operation: operation.clone(),
        result: Err(LayoutOperationFailure {
            message: "disk full".into(),
        }),
    });
    assert_eq!(model.renaming(), Some("work"), "a failure keeps the edit");
    assert_eq!(model.status_tone(), StatusTone::Error);

    model.apply_event(LayoutEvent::OperationFinished {
        operation,
        result: Ok(LayoutOperationSuccess::ProfileRenamed {
            profile_id: "work".into(),
        }),
    });
    assert_eq!(model.renaming(), None);
    assert_eq!(model.status_message(), None);
}

#[test]
fn layouts_rename_does_nothing_when_unchanged_and_ends_when_the_layout_is_gone() {
    let mut model = two_layouts();
    model.begin_rename("work");
    assert_eq!(model.save_rename("Profile work"), Ok(None));
    // Changing only the capitalization is a real change, not a clash with itself.
    assert!(matches!(model.save_rename("PROFILE work"), Ok(Some(_))));

    model.apply_event(LayoutEvent::ProfilesChanged {
        profiles: Vec::new(),
        armed_profile_id: None,
    });
    assert_eq!(model.renaming(), None);
}

#[test]
fn layouts_names_must_be_present_and_different_from_other_layouts() {
    let mut model = two_layouts();
    model.begin_rename("work");
    assert!(model.save_rename("  ").is_err());
    let clash = model.save_rename("profile PLAY").unwrap_err();
    assert!(clash.message.contains("already have"));

    model.begin_create();
    assert_eq!(model.renaming(), None);
    model.set_create_name("Profile play ");
    assert!(model.save_create(false).is_err());
    model.set_create_name("Travel");
    assert!(model.save_create(false).is_ok());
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
    assert_eq!(model.create_scope(), ProfileScope::DisplaysAndWindows);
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
    assert!(arm.explanation.unwrap().contains("include monitors"));

    let missing = model.action_state("missing", LayoutAction::Restore);
    assert!(!missing.enabled);
    assert!(missing
        .explanation
        .unwrap()
        .contains("Connect 2 more monitors"));

    let ambiguous = model.action_state("ambiguous", LayoutAction::Restore);
    assert!(!ambiguous.enabled);
    assert!(ambiguous.explanation.unwrap().contains("apart"));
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
    assert_eq!(model.status_details(), ["DPI query unavailable"]);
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

fn window_result(title: &str, reason: &str) -> SkippedWindow {
    SkippedWindow {
        identity: WindowIdentity {
            title: title.into(),
            ..Default::default()
        },
        reason: reason.into(),
    }
}

#[test]
fn layouts_restore_status_explains_monitor_problems_and_keeps_the_reason_in_details() {
    for (topology, tone, reason) in [
        (
            TopologyOutcome::Failed("display driver rejected the layout".into()),
            StatusTone::Error,
            Some("display driver rejected the layout"),
        ),
        (TopologyOutcome::RolledBack, StatusTone::Error, None),
        (
            TopologyOutcome::Skipped("saved monitor is disconnected".into()),
            StatusTone::Warning,
            Some("saved monitor is disconnected"),
        ),
    ] {
        let mut model = LayoutsViewModel::default();
        finish_restore(
            &mut model,
            RestoreReport {
                topology,
                ..Default::default()
            },
        );

        assert_eq!(model.status_tone(), tone);
        assert!(model.status_message().unwrap().contains("monitors"));
        assert_eq!(
            model.status_details().iter().map(String::as_str).next(),
            reason
        );
    }
}

#[test]
fn layouts_restore_status_surfaces_dpi_failure_as_warning() {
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
    assert!(model.status_message().unwrap().contains("scaling"));
    assert_eq!(model.status_details(), ["DPI setter is unavailable"]);
}

#[test]
fn layouts_restore_status_counts_windows_and_lists_each_problem_in_details() {
    let mut model = LayoutsViewModel::default();
    finish_restore(
        &mut model,
        RestoreReport {
            topology: TopologyOutcome::AlreadyMatching,
            restored_windows: 4,
            skipped_windows: vec![
                window_result("Notes", MISSING_WINDOW_REASON),
                window_result("Editor", "SetWindowPlacement failed: denied"),
            ],
            indeterminate_windows: vec![window_result("Chat", "moved late")],
            warnings: vec!["one elevated window could not be inspected".into()],
            ..Default::default()
        },
    );

    assert_eq!(model.status_tone(), StatusTone::Warning);
    assert_eq!(
        model.status_message(),
        Some("Put back 4 windows. 1 isn't open. 1 couldn't be moved. 1 may be slightly off.")
    );
    let details = model.status_details();
    assert!(details[0].contains("Notes") && details[0].contains("not open"));
    assert!(details[1].contains("Editor") && details[1].contains("administrator"));
    assert!(details[2].contains("Chat") && details[2].contains("moved late"));
    assert_eq!(details[3], "one elevated window could not be inspected");
}

#[test]
fn layouts_restore_details_name_the_app_instead_of_an_outdated_title() {
    let closed = |executable: &str, title: &str| SkippedWindow {
        identity: WindowIdentity {
            executable_path: executable.into(),
            title: title.into(),
            ..Default::default()
        },
        reason: MISSING_WINDOW_REASON.into(),
    };
    let terminal = r"C:\Terminal\WindowsTerminal.exe";
    let mut model = LayoutsViewModel::default();
    finish_restore(
        &mut model,
        RestoreReport {
            skipped_windows: vec![
                closed(r"C:\Discord\Discord.exe", "@someone - Discord"),
                closed(terminal, "Prediction logic"),
                closed(
                    r"E:\vs\devenv.exe",
                    "game - Diff - Microsoft Visual Studio (Administrator)",
                ),
                closed(terminal, r"C:\PowerShell\7\pwsh.exe"),
                closed(
                    r"C:\Ide\Antigravity IDE.exe",
                    "site - Antigravity IDE - a.rs",
                ),
                closed(r"C:\Steam\steamwebhelper.exe", "Steam"),
                closed(r"C:\Tern\tern.exe", "Default"),
            ],
            ..Default::default()
        },
    );

    assert_eq!(
        model.status_details(),
        [
            "Discord: not open",
            "Windows Terminal (2 windows): not open",
            "Microsoft Visual Studio: not open",
            "Antigravity IDE: not open",
            "Steam: not open",
            "Tern: not open",
        ]
    );
}

#[test]
fn layouts_restore_status_treats_closed_apps_as_normal() {
    let mut model = LayoutsViewModel::default();
    finish_restore(
        &mut model,
        RestoreReport {
            topology: TopologyOutcome::AlreadyMatching,
            restored_windows: 1,
            skipped_windows: vec![window_result("Notes", MISSING_WINDOW_REASON)],
            ..Default::default()
        },
    );

    assert_eq!(model.status_tone(), StatusTone::Neutral);
    assert_eq!(
        model.status_message(),
        Some("Put back 1 window. 1 isn't open.")
    );

    finish_restore(
        &mut model,
        RestoreReport {
            skipped_windows: vec![window_result("Notes", MISSING_WINDOW_REASON)],
            ..Default::default()
        },
    );
    assert_eq!(
        model.status_message(),
        Some("None of the saved windows are open.")
    );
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
        assert!(model.status_details().is_empty());
    }
}

#[test]
fn layouts_routine_notices_expire_but_problems_and_details_stay() {
    let restore = |automatic| LayoutOperation::RestoreProfile {
        profile_id: "desk".into(),
        automatic,
    };
    let mut model = LayoutsViewModel::default();
    let dismissal = model
        .apply_event(LayoutEvent::OperationFinished {
            operation: restore(true),
            result: Ok(LayoutOperationSuccess::NoChange {
                reason: "current topology already canonically matches the armed profile".into(),
            }),
        })
        .expect("routine notices should be transient");
    assert_eq!(dismissal.delay(), Duration::from_secs(4));
    assert!(model.dismiss_status(dismissal.revision()));
    assert_eq!(model.status_message(), None);

    assert!(model
        .apply_event(LayoutEvent::OperationFinished {
            operation: restore(false),
            result: Err(LayoutOperationFailure {
                message: "store is read-only".into(),
            }),
        })
        .is_none());
    assert_eq!(model.status_tone(), StatusTone::Error);
    assert_eq!(model.status_details(), ["store is read-only"]);

    assert!(model
        .apply_event(LayoutEvent::OperationFinished {
            operation: restore(false),
            result: Ok(LayoutOperationSuccess::RestoreCompleted {
                report: RestoreReport {
                    restored_windows: 1,
                    skipped_windows: vec![window_result("Notes", MISSING_WINDOW_REASON)],
                    ..Default::default()
                },
            }),
        })
        .is_none());

    model.close_status();
    assert_eq!(model.status_message(), None);
}

#[test]
fn layouts_background_operations_do_not_show_or_replace_messages() {
    let mut model = LayoutsViewModel::default();
    model.set_local_error("Give this layout a name first.");

    for (operation, success) in [
        (
            LayoutOperation::TopologyChanged,
            LayoutOperationSuccess::TopologyChangeQueued,
        ),
        (
            LayoutOperation::SetExperimentalDpi { enabled: true },
            LayoutOperationSuccess::ExperimentalDpiChanged { enabled: true },
        ),
    ] {
        model.apply_event(LayoutEvent::OperationStarted {
            operation: operation.clone(),
        });
        assert!(model
            .apply_event(LayoutEvent::OperationFinished {
                operation,
                result: Ok(success),
            })
            .is_none());
        assert_eq!(
            model.status_message(),
            Some("Give this layout a name first.")
        );
        assert!(!model.is_busy());
    }
}

#[test]
fn layouts_replacing_or_deleting_asks_first() {
    let mut model = LayoutsViewModel::default();
    let profiles = vec![profile(
        "desk",
        ProfileScope::DisplaysAndWindows,
        ProfileRestoreAvailability::Ready,
    )];
    model.apply_event(LayoutEvent::ProfilesChanged {
        profiles,
        armed_profile_id: None,
    });

    for action in [LayoutAction::Update, LayoutAction::Delete] {
        assert!(action.needs_confirmation());
        model.ask_to_confirm("desk", action);
        assert_eq!(model.confirming("desk"), Some(action));
        assert_eq!(model.confirming("other"), None);
        model.cancel_confirm();
        assert_eq!(model.confirming("desk"), None);
    }
    assert!(!LayoutAction::Restore.needs_confirmation());
    assert!(!LayoutAction::ArmToggle.needs_confirmation());

    model.ask_to_confirm("desk", LayoutAction::Delete);
    model.apply_event(LayoutEvent::ProfilesChanged {
        profiles: Vec::new(),
        armed_profile_id: None,
    });
    assert_eq!(model.confirming("desk"), None);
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
    assert!(model.status_message().unwrap().contains("Updating layout"));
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
    assert_eq!(model.create_scope(), ProfileScope::DisplaysAndWindows);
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

#[test]
fn layouts_skipped_repeat_keeps_the_previous_restore_result() {
    let restore = || LayoutOperation::RestoreProfile {
        profile_id: "desk".into(),
        automatic: true,
    };
    let repeat = |model: &mut LayoutsViewModel| {
        model.apply_event(LayoutEvent::OperationStarted {
            operation: restore(),
        });
        model.apply_event(LayoutEvent::OperationFinished {
            operation: restore(),
            result: Ok(LayoutOperationSuccess::NotRepeated {
                reason: "automatic restore was already attempted for this topology".into(),
            }),
        })
    };

    let mut model = LayoutsViewModel::default();
    assert!(repeat(&mut model).is_none());
    assert_eq!(model.status_message(), None);
    assert!(!model.is_busy());

    model.apply_event(LayoutEvent::OperationStarted {
        operation: restore(),
    });
    model.apply_event(LayoutEvent::OperationFinished {
        operation: restore(),
        result: Err(LayoutOperationFailure {
            message: "driver refused the mode".into(),
        }),
    });
    assert!(repeat(&mut model).is_none());
    assert_eq!(model.status_tone(), StatusTone::Error);
    assert_eq!(model.status_details(), ["driver refused the mode"]);
}

#[test]
fn layouts_routine_notice_still_expires_after_a_skipped_repeat() {
    let restore = || LayoutOperation::RestoreProfile {
        profile_id: "desk".into(),
        automatic: true,
    };
    let mut model = LayoutsViewModel::default();
    model.apply_event(LayoutEvent::OperationFinished {
        operation: restore(),
        result: Ok(LayoutOperationSuccess::WaitingForMonitors { missing: 1 }),
    });
    model.apply_event(LayoutEvent::OperationStarted {
        operation: restore(),
    });
    let dismissal = model
        .apply_event(LayoutEvent::OperationFinished {
            operation: restore(),
            result: Ok(LayoutOperationSuccess::NotRepeated {
                reason: "suppressed self-generated topology event".into(),
            }),
        })
        .expect("the notice that came back must expire again");
    assert!(model.status_message().is_some());
    assert!(model.dismiss_status(dismissal.revision()));
}
