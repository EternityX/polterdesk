use polterdesk::app_state::{adopt_listview, AppState, SharedState, ToggleState};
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
