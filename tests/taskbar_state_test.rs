//! The user's own taskbar auto-hide setting must survive everything Polterdesk does.

use polterdesk::app_state::{hide_taskbar, show_taskbar, AppState, SharedState};
use polterdesk::desktop::taskbar::{Taskbar, ABS_ALWAYSONTOP, ABS_AUTOHIDE};
use polterdesk::settings::Settings;
use std::sync::mpsc;

/// Stands in for the system-wide taskbar state so that tests never touch the real one.
struct FakeTaskbar(u32);

impl Taskbar for FakeTaskbar {
    fn state(&mut self) -> u32 {
        self.0
    }

    fn set_state(&mut self, flags: u32) {
        self.0 = flags;
    }
}

impl FakeTaskbar {
    fn auto_hides(&self) -> bool {
        self.0 & ABS_AUTOHIDE != 0
    }
}

fn app_state() -> SharedState {
    AppState::new(Settings::default(), mpsc::channel().0)
}

#[test]
fn taskbar_that_already_auto_hides_is_never_changed() {
    let state = app_state();
    let mut guard = state.lock().unwrap();
    let mut taskbar = FakeTaskbar(ABS_AUTOHIDE);

    for cycle in 1..=3 {
        hide_taskbar(&mut guard, &mut taskbar);
        assert_eq!(taskbar.0, ABS_AUTOHIDE, "hidden, cycle {cycle}");
        show_taskbar(&mut guard, &mut taskbar);
        assert_eq!(taskbar.0, ABS_AUTOHIDE, "shown, cycle {cycle}");
        assert_eq!(guard.settings.taskbar_original_state, None);
    }
    show_taskbar(&mut guard, &mut taskbar);
    assert_eq!(taskbar.0, ABS_AUTOHIDE);
}

#[test]
fn normal_taskbar_hides_and_returns_on_every_cycle() {
    let state = app_state();
    let mut guard = state.lock().unwrap();
    let mut taskbar = FakeTaskbar(ABS_ALWAYSONTOP);

    for _ in 0..3 {
        assert!(hide_taskbar(&mut guard, &mut taskbar));
        assert!(taskbar.auto_hides());
        // Kept on disk so that a crash while hidden can be recovered from.
        assert_eq!(guard.settings.taskbar_original_state, Some(ABS_ALWAYSONTOP));
        assert!(show_taskbar(&mut guard, &mut taskbar));
        assert!(!taskbar.auto_hides());
        assert_eq!(guard.settings.taskbar_original_state, None);
    }
}

#[test]
fn exiting_while_hidden_brings_the_taskbar_back() {
    let state = app_state();
    let mut guard = state.lock().unwrap();
    let mut taskbar = FakeTaskbar(ABS_ALWAYSONTOP);

    hide_taskbar(&mut guard, &mut taskbar);
    assert!(show_taskbar(&mut guard, &mut taskbar));

    assert!(!taskbar.auto_hides());
    assert!(!guard.taskbar_hidden);
    assert_eq!(guard.settings.taskbar_original_state, None);
}

#[test]
fn auto_hide_turned_on_by_the_user_after_a_cycle_survives_exit() {
    let state = app_state();
    let mut guard = state.lock().unwrap();
    let mut taskbar = FakeTaskbar(ABS_ALWAYSONTOP);

    hide_taskbar(&mut guard, &mut taskbar);
    show_taskbar(&mut guard, &mut taskbar);
    taskbar.set_state(ABS_AUTOHIDE | ABS_ALWAYSONTOP);
    show_taskbar(&mut guard, &mut taskbar);

    assert!(taskbar.auto_hides());
}

#[test]
fn auto_hide_recorded_by_an_older_version_is_given_back_when_showing() {
    // Versions up to 1.3.0 took control of a taskbar that already auto-hid.
    let state = app_state();
    let mut guard = state.lock().unwrap();
    guard.taskbar_hidden = true;
    guard.taskbar_original_state = Some(ABS_AUTOHIDE);
    guard.settings.taskbar_original_state = Some(ABS_AUTOHIDE);
    let mut taskbar = FakeTaskbar(ABS_AUTOHIDE | ABS_ALWAYSONTOP);

    show_taskbar(&mut guard, &mut taskbar);

    assert!(taskbar.auto_hides());
    assert_eq!(guard.settings.taskbar_original_state, None);
}
