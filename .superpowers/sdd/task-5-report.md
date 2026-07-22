# Task 5 implementation report

## Result

Implemented broadcast display notifications and a GPUI Layouts tab. The notification window and UI
remain command-only clients of the dedicated layout worker; display/window capture and restore work
never runs in the Win32 message procedure or GPUI code.

## Behavior

- Replaced the message-only `HWND_MESSAGE` window with an unshown, zero-sized top-level window so it
  receives broadcast `WM_DISPLAYCHANGE` notifications while retaining the existing tray, hotkey,
  mouse-hook, timer, and custom-message behavior.
- Registers `GUID_DEVINTERFACE_MONITOR` notifications when available and explicitly unregisters the
  handle during message-loop cleanup. The window context owns a dedicated layout sender, so
  monitor-interface arrival/removal and `WM_DISPLAYCHANGE` enqueue
  `LayoutCommand::TopologyChanged` without locking shared application state.
- Extended `ProfilesChanged` with worker-computed transient restore availability: ready, missing,
  extra, ambiguous, or unavailable. Display profiles fail closed; window-only profiles remain ready
  without querying the display backend. Availability is refreshed after profile changes/refreshes
  and after stable topology processing, including when no profile is armed.
- Added a Layouts tab between System and About with an inline name/scope create form, profile counts,
  Restore/Update/Arm/Disarm/Delete actions, visible safety explanations, operation status, and an
  empty state. Busy operations disable competing actions.
- Added the persisted experimental-DPI toggle with explicit unsupported-Windows-API warning copy.
  Its `SetExperimentalDpi` command updates the worker's live automatic-restore setting immediately;
  GPUI sends commands only and does not access display/window backends.
- Increased the fixed settings window to 680 × 560 while retaining its scrollable content region.
  `open_settings` now returns both the GPUI window handle and `Entity<SettingsView>`; `LayoutEvent`
  values are routed into that entity on the GPUI thread.
- Added an explicit WinAPI-thread lifecycle handle. Startup publishes the notification HWND and
  owning thread ID only after setup is ready; normal exit posts the custom shutdown message, falls
  back to `WM_QUIT` on the owning thread, and never joins a live thread that could not be signaled.

## Test-first evidence

The pure view-model/action, structured availability, and notification-policy tests were written
first. The initial focused run failed to compile on the deliberately missing
`ProfileRestoreAvailability`, `ProfileStatus`, `LayoutsViewModel`, and
`should_enqueue_topology` contracts. Minimal implementations then made those cases green.

A follow-up test for availability refresh after stable topology processing failed because the
worker emitted no new profile state; the worker was updated to re-emit using the stable connected
fingerprints. A second RED case showed that an unarmed worker cancelled topology observation before
refreshing UI safety state; it now performs stable reads and refreshes availability even without an
armed profile.

Review regressions were also added before their fixes. They covered stale availability after
capture/query errors, message-procedure lock avoidance, immediate DPI-setting propagation, normal
exit cleanup, and the shutdown signaling race. The last test initially failed to compile on a
deliberately missing join-policy helper, then passed after the guarded shutdown implementation.

## Review

The first independent review identified message-procedure locking, stale error-state availability,
non-live DPI configuration, and missing normal-exit cleanup. A second pass identified the possible
join-after-failed-post race. Each finding received a regression test and fix. The final independent
review reported no remaining Critical or Important findings.

## Fresh verification

- `cargo test --test unit`: 133 passed, 4 ignored.
- `cargo fmt --all -- --check`: passed.
- `cargo check`: passed.
- `cargo clippy --lib --bin polterdesk -- -D warnings`: passed.
- `cargo clippy --test unit -- -D warnings -A clippy::field-reassign-with-default -A clippy::cloned-ref-to-slice-refs`: passed. The two allowed lint classes are pre-existing in older test modules; the Task 5 tests are clean for both.
- `git diff --check`: passed.

Interactive startup/UI smoke was not run because an unrelated `polterdesk.exe` (PID 15400) was
already running and the application enforces a single-instance mutex. Per task coordination, that
process was not stopped; automated Windows compilation and tests were used for this task.

Unrelated pre-existing working-tree changes and formatting-only hunks are excluded from the Task 5
commit.
