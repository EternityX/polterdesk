//! Operator-driven Windows integration scenarios for display layout profiles.
//!
//! Every test is ignored and intentionally calls no Polterdesk display or window backend. Run a
//! scenario once to print its checklist, perform the steps manually, then rerun with
//! `POLTERDESK_MANUAL_LAYOUT_CASE` set to that scenario's case ID to record acknowledgement.

#![cfg(windows)]

const ACKNOWLEDGEMENT_ENV: &str = "POLTERDESK_MANUAL_LAYOUT_CASE";

fn manual_checklist(case_id: &str, checklist: &str) {
    eprintln!("\nManual case: {case_id}\n\n{checklist}\n");
    assert_eq!(
        std::env::var(ACKNOWLEDGEMENT_ENV).as_deref(),
        Ok(case_id),
        "after completing the checklist, set {ACKNOWLEDGEMENT_ENV}={case_id} and rerun this test"
    );
}

#[test]
#[ignore = "manual checklist only; performs no automatic display or window mutations"]
fn manual_same_layout_noop() {
    manual_checklist(
        "same_layout_noop",
        r#"Prerequisite: use an extended desktop and record the current monitor and window geometry.
1. In Settings > Layouts, save a "Windows and monitors" layout.
2. Do not move, resize, minimize, maximize, connect, or disconnect anything.
3. Select Restore for the new profile.
4. Verify the message reports every open window as put back and no monitor problem.
5. Verify the screens do not reconfigure and every observed window keeps the same geometry, focus,
   and Z-order. A window may be counted as handled, but no visible placement should occur."#,
    );
}

#[test]
#[ignore = "manual checklist only; performs no automatic display or window mutations"]
fn manual_edid_port_swap() {
    manual_checklist(
        "edid_port_swap",
        r#"Prerequisite: use two physical monitors with distinct, readable EDIDs.
1. Capture a Displays profile and note which physical monitor is primary and each monitor's position.
2. Exit Polterdesk, then move the same monitors to different GPU or dock ports without adding or
   removing a physical monitor.
3. Start Polterdesk and confirm the profile remains available rather than missing or extra.
4. Change the primary display or positions in Windows, then select Restore.
5. Verify the saved physical monitors return to their saved roles and positions despite new ports.
6. If Windows exposes indistinguishable EDIDs, verify restore fails closed as ambiguous instead of
   guessing; record that limitation rather than forcing a mutation."#,
    );
}

#[test]
#[ignore = "manual checklist only; performs no automatic display or window mutations"]
fn manual_disconnect_reconnect_automatic_restore() {
    manual_checklist(
        "disconnect_reconnect_automatic_restore",
        r#"Prerequisite: capture a Displays profile for at least two monitors and turn on
   "Restore when monitors reconnect".
1. Disconnect one saved monitor and wait beyond the display-change debounce period.
2. Verify the armed profile reports that it is waiting for a missing monitor and applies nothing.
3. Reconnect the same physical monitor, keeping the exact saved physical monitor set connected.
4. Let Windows finish enumerating the displays and wait for stable topology readings.
5. Verify automatic restore makes one attempt and returns the saved primary display and positions.
6. Keep the topology unchanged and verify notification churn does not cause repeated attempts."#,
    );
}

#[test]
#[ignore = "manual checklist only; performs no automatic display or window mutations"]
fn manual_primary_and_position_restore() {
    manual_checklist(
        "primary_and_position_restore",
        r#"Prerequisite: use a connected, non-overlapping extended desktop with at least two monitors.
1. Capture a Displays profile and record the primary monitor and signed desktop coordinates.
2. In Windows Display Settings, choose a different primary monitor and rearrange the displays while
   keeping a valid extended desktop.
3. Select Restore for the profile.
4. Verify the report says applied and the saved monitor is primary at (0, 0).
5. Verify every monitor returns to its saved relative position, orientation, mode, and refresh rate.
6. Select Restore again and verify the second attempt is reported as already matching/no-op."#,
    );
}

#[test]
#[ignore = "manual checklist only; performs no automatic display or window mutations"]
fn manual_extra_and_missing_monitor_gating() {
    manual_checklist(
        "extra_and_missing_monitor_gating",
        r#"Prerequisite: capture a Displays profile and record the current topology.
1. Disconnect one saved monitor, then verify Restore is disabled with a missing-monitor explanation.
2. Verify an armed profile waits and neither rearranges the remaining display nor restores windows.
3. Reconnect the saved set, add a physical monitor that was not captured, and wait for enumeration.
4. Verify Restore is disabled with an exact-set/extra-monitor explanation and automatic restore does
   not apply.
5. Remove the extra monitor, reconnect the exact unambiguous saved set, and verify Restore becomes
   available again. Confirm no mutation occurred during either gated state."#,
    );
}

#[test]
#[ignore = "manual checklist only; performs no automatic display or window mutations"]
fn manual_mixed_dpi_restore() {
    manual_checklist(
        "mixed_dpi_restore",
        r#"Prerequisite: use at least two extended monitors with different Windows scaling values.
1. With "Restore display scaling" off, save "Windows and monitors" with ordinary test windows on
   both monitors, including one window spanning neither monitor boundary nor snap group.
2. Move the windows and change only monitor positions, then restore the profile.
3. Verify window rectangles return to equivalent physical locations and sizes on their target
   monitors without focus theft; display scaling itself must remain unchanged.
4. Read the report and verify all skips, warnings, or indeterminate windows are explicit.
5. Optionally turn on "Restore display scaling", update the profile, change scaling, and restore.
6. Verify scaling returns only when supported; otherwise verify a DPI skip/failure warning is shown.
   Treat this step as experimental because it uses undocumented Windows CCD behavior."#,
    );
}

#[test]
#[ignore = "manual checklist only; performs no automatic display or window mutations"]
fn manual_elevated_and_focus_safe_window_skips() {
    manual_checklist(
        "elevated_and_focus_safe_window_skips",
        r#"Prerequisite: run Polterdesk normally; open one ordinary test window and one elevated test
window. Capture a Windows profile while both are open.
1. Move both windows and focus an unrelated ordinary window.
2. Restore the profile without elevating Polterdesk.
3. Verify the ordinary eligible window restores without stealing focus or changing Z-order.
4. Verify the elevated window is skipped with a nonfatal reason and is not counted as restored.
5. Maximize an ordinary captured window whose saved state requires a non-noop maximized placement,
   restore again, and verify it is skipped if no documented no-activate command can perform it.
6. Close a captured test application and restore once more; verify Polterdesk does not relaunch it.
7. Verify the report distinguishes restored, skipped, and any indeterminate placement outcomes."#,
    );
}
