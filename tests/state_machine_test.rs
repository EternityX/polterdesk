use polterdesk::app_state::{
    adopt_listview, icons_to_show_on_exit, AppState, SharedState, ToggleState,
};
use polterdesk::settings::Settings;
use std::sync::mpsc;

fn make_test_state() -> SharedState {
    let (tx, _rx) = mpsc::channel();
    AppState::new(Settings::default(), tx)
}

#[test]
fn initial_state_is_visible() {
    let state = make_test_state();
    let guard = state.lock().unwrap();
    assert_eq!(guard.toggle_state, ToggleState::Visible);
    assert_eq!(guard.listview_hwnd, None);
}

#[test]
fn icons_shown_by_a_restarted_explorer_are_no_longer_considered_hidden() {
    let state = make_test_state();
    let mut guard = state.lock().unwrap();
    guard.toggle_state = ToggleState::Hidden;
    guard.listview_hwnd = Some(1);

    // The old desktop is gone and the new one does not exist yet.
    adopt_listview(&mut guard, None);
    assert_eq!(guard.listview_hwnd, None);
    assert_eq!(guard.toggle_state, ToggleState::Hidden);

    adopt_listview(&mut guard, Some((2, true)));
    assert_eq!(guard.listview_hwnd, Some(2));
    assert_eq!(guard.toggle_state, ToggleState::Visible);
}

#[test]
fn icons_that_a_new_desktop_keeps_hidden_are_adopted_as_hidden() {
    let state = make_test_state();
    let mut guard = state.lock().unwrap();

    adopt_listview(&mut guard, Some((2, false)));

    assert_eq!(guard.toggle_state, ToggleState::Hidden);
}

/// What exiting shows, for icons in the given state while Windows' own "Show desktop icons" is
/// turned off or on.
fn shown_on_exit(toggle_state: ToggleState, hidden_in_windows: bool) -> Option<isize> {
    let state = make_test_state();
    let mut guard = state.lock().unwrap();
    guard.listview_hwnd = Some(1);
    guard.toggle_state = toggle_state;
    icons_to_show_on_exit(&guard, hidden_in_windows)
}

#[test]
fn icons_hidden_through_windows_stay_hidden_on_exit() {
    assert_eq!(shown_on_exit(ToggleState::Hidden, true), None);
}

#[test]
fn icons_only_the_app_has_hidden_are_shown_on_exit() {
    // Also covers icons that a crash left hidden: they are adopted as hidden at the next start.
    assert_eq!(shown_on_exit(ToggleState::Hidden, false), Some(1));
}

#[test]
fn visible_icons_are_left_alone_on_exit() {
    assert_eq!(shown_on_exit(ToggleState::Visible, false), None);
    assert_eq!(shown_on_exit(ToggleState::Visible, true), None);
}
