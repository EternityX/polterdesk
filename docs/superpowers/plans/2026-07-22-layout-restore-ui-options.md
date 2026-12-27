# Layout Restore UI Options Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a default-off maximized-window restore option, a scrollable saved-layout list, top-positioned layout status cards, and four-second dismissal of automatic no-change notices.

**Architecture:** Persist one global safety setting and pass it through the layout command protocol into a typed `WindowRestorePolicy` owned by the worker. Keep all ordinary window placement fail-closed; only an explicitly allowed `SW_SHOWMAXIMIZED` operation may accept focus or Z-order movement. Restructure the Layouts renderer as a bounded flex column whose profile-list child owns scrolling, while status expiry uses revision tokens so stale timers cannot erase newer results.

**Tech Stack:** Rust 2021, GPUI 0.2.2, gpui-component 0.5.1, Serde JSON, Win32 `SetWindowPlacement`, Cargo test/Clippy, Windows MSVC toolchain with Rust 1.88 minimum.

## Global Constraints

- `restore_maximized_windows` is global, persisted, and defaults to `false` for old and new settings files.
- Enabling it may activate or reorder only windows whose saved state is maximized; normal and minimized operations retain focus/Z-order verification.
- Window identity, responsiveness, monitor matching, geometry verification, and the exact-monitor-set rule remain unchanged.
- The worker remains the sole owner of display and window backends.
- Status cards render first in the Layouts content; only automatic `NoChange` results expire, after exactly four seconds.
- The saved-profile rows own vertical scrolling; the other Layouts controls remain outside that viewport.
- Preserve the existing uncommitted transient-status changes in `src/ui/layouts_tab.rs`, `src/ui/settings_window.rs`, and `tests/layouts_ui_test.rs`; Task 3 deliberately commits them with the overlapping Layouts UI protocol changes, and Task 4 verifies their behavior while completing layout/scroll structure.
- Do not terminate the currently running debug executable launched through FilePilot. Use `C:\Users\jeram\AppData\Local\Temp\polterdesk-codex-status-tests` as `CARGO_TARGET_DIR` while it holds `target\debug\polterdesk.exe` open.

## File Structure

- `src/settings.rs`: persisted global restore policy.
- `src/layout/windows.rs`: typed window policy and documented activating-maximize exception.
- `src/layout/service.rs`: command/event plumbing and worker-owned automatic policy.
- `src/main.rs`: initializes the worker with persisted policy.
- `src/ui/layouts_tab.rs`: toggle, status lifecycle, fixed controls, and scrollable profile list.
- `src/ui/settings_window.rs`: GPUI dismissal timer and Layouts-specific outer overflow behavior.
- `tests/settings_test.rs`: persistence defaults and round trip.
- `tests/window_layout_test.rs`: show-command and focus/Z-order policy tests.
- `tests/layout_service_test.rs`: manual/automatic worker policy propagation.
- `tests/layouts_ui_test.rs`: command construction and transient-status behavior.
- `tests/release_contract_test.rs`: structural status-order and scrolling contracts.
- `README.md`: operator-facing explanation of the opt-in behavior.

---

### Task 1: Persist the global opt-in setting

**Files:**
- Modify: `src/settings.rs`
- Test: `tests/settings_test.rs`

**Interfaces:**
- Consumes: existing `Settings` Serde/default implementation.
- Produces: `Settings::restore_maximized_windows: bool` with a backward-compatible `false` default.

- [ ] **Step 1: Write failing persistence tests**

Add these tests to `tests/settings_test.rs`:

```rust
#[test]
fn restore_maximized_windows_defaults_off_for_older_settings_json() {
    let settings: Settings = serde_json::from_str(
        r#"{"hotkey":null,"start_with_windows":false,"theme_mode":"dark"}"#,
    )
    .unwrap();

    assert!(!settings.restore_maximized_windows);
}

#[test]
fn restore_maximized_windows_round_trips_when_enabled() {
    let settings = Settings {
        restore_maximized_windows: true,
        ..Settings::default()
    };

    let json = serde_json::to_string(&settings).unwrap();
    let restored: Settings = serde_json::from_str(&json).unwrap();

    assert!(restored.restore_maximized_windows);
}
```

- [ ] **Step 2: Run the tests and verify RED**

Run:

```powershell
$env:CARGO_TARGET_DIR='C:\Users\jeram\AppData\Local\Temp\polterdesk-codex-status-tests'
cargo test --test unit restore_maximized_windows_
```

Expected: compilation fails because `Settings` has no `restore_maximized_windows` field.

- [ ] **Step 3: Add the setting and default**

Add this field after `experimental_dpi_restore` in `Settings`:

```rust
/// Allows documented maximized-state restoration even though it may activate or reorder windows.
#[serde(default)]
pub restore_maximized_windows: bool,
```

Add this initializer in `Settings::default()`:

```rust
restore_maximized_windows: false,
```

- [ ] **Step 4: Run the tests and verify GREEN**

Run the Task 1 command again. Expected: both focused tests pass.

- [ ] **Step 5: Commit Task 1 only**

```powershell
git add -- src/settings.rs tests/settings_test.rs
git diff --cached --check
git commit -m "Add maximized window restore setting"
```

---

### Task 2: Add a typed window restore policy

**Files:**
- Modify: `src/layout/windows.rs`
- Test: `tests/window_layout_test.rs`

**Interfaces:**
- Consumes: saved/current normalized show states and existing placement safety snapshots.
- Produces: `WindowRestorePolicy`, policy-aware `placement_show_command`, policy-aware `restore_window_snapshots`, and `placement_safety_is_acceptable`.

- [ ] **Step 1: Write failing policy tests**

Update the imports in `tests/window_layout_test.rs` to include `WindowRestorePolicy` and `placement_safety_is_acceptable`, then replace the show-command test with:

```rust
#[test]
fn window_show_command_policy_requires_opt_in_for_activating_maximize() {
    let safe = WindowRestorePolicy::default();
    assert_eq!(placement_show_command(1, 1, safe).unwrap(), 8);
    assert_eq!(placement_show_command(2, 2, safe).unwrap(), 8);
    assert_eq!(placement_show_command(1, 2, safe).unwrap(), 4);
    assert_eq!(placement_show_command(2, 1, safe).unwrap(), 7);
    assert!(placement_show_command(3, 1, safe).is_err());

    let opted_in = WindowRestorePolicy {
        allow_activating_maximize: true,
    };
    assert_eq!(placement_show_command(3, 1, opted_in).unwrap(), 3);
    assert_eq!(placement_show_command(3, 3, opted_in).unwrap(), 3);
}

#[test]
fn activating_maximize_is_the_only_focus_and_z_order_exception() {
    let before = PlacementSafetySnapshot {
        foreground_hwnd: 1,
        previous_hwnd: 2,
        next_hwnd: 3,
    };
    let changed = PlacementSafetySnapshot {
        foreground_hwnd: 9,
        previous_hwnd: 8,
        next_hwnd: 7,
    };

    assert!(placement_safety_is_acceptable(3, before, changed));
    assert!(!placement_safety_is_acceptable(8, before, changed));
    assert!(placement_safety_is_acceptable(8, before, before));
}
```

- [ ] **Step 2: Run the focused policy tests and verify RED**

Run:

```powershell
$env:CARGO_TARGET_DIR='C:\Users\jeram\AppData\Local\Temp\polterdesk-codex-status-tests'
cargo test --test unit window_show_command_policy_requires_opt_in_for_activating_maximize
```

Expected: compilation fails because the policy type and new function signatures do not exist.

- [ ] **Step 3: Implement the typed policy and show-command boundary**

Add near the show-state constants in `src/layout/windows.rs`:

```rust
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowRestorePolicy {
    pub allow_activating_maximize: bool,
}
```

Change the show-command function to:

```rust
pub fn placement_show_command(
    saved_show_state: u32,
    current_show_state: u32,
    policy: WindowRestorePolicy,
) -> Result<u32, WindowError> {
    let saved = normalize_show_state(saved_show_state);
    let current = normalize_show_state(current_show_state);
    if saved == MAXIMIZED_SHOW_STATE {
        return if policy.allow_activating_maximize {
            Ok(MAXIMIZED_SHOW_STATE)
        } else {
            Err(WindowError::AccessDenied(
                "maximized-state restore requires the opt-in setting because Windows may activate or reorder the window".into(),
            ))
        };
    }
    if saved == current {
        return Ok(SHOW_CURRENT_NO_ACTIVATE);
    }
    match saved {
        NORMAL_SHOW_STATE => Ok(SHOW_NO_ACTIVATE),
        MINIMIZED_SHOW_STATE => Ok(SHOW_MINIMIZED_NO_ACTIVATE),
        MAXIMIZED_SHOW_STATE => unreachable!("maximized state handled above"),
        _ => unreachable!("show states are normalized above"),
    }
}
```

Add:

```rust
pub fn placement_safety_is_acceptable(
    show_command: u32,
    before: PlacementSafetySnapshot,
    after: PlacementSafetySnapshot,
) -> bool {
    show_command == MAXIMIZED_SHOW_STATE || placement_preserves_focus_and_z(before, after)
}
```

Use `placement_safety_is_acceptable(show_command, safety_before, safety_after)` in `WindowsWindowIo::set_window_placement`.

- [ ] **Step 4: Thread the policy through the pure restore function**

Change the signature to:

```rust
pub fn restore_window_snapshots<B: WindowRestoreIo>(
    backend: &mut B,
    saved: &[WindowSnapshot],
    policy: WindowRestorePolicy,
) -> RestoreReport
```

Pass `policy` into `placement_show_command`. Update every test call in `tests/window_layout_test.rs` to pass `WindowRestorePolicy::default()`. Update the current `WindowsWindowBackend` call to pass `WindowRestorePolicy::default()` until Task 3 exposes the policy through the trait.

- [ ] **Step 5: Run window tests and strict Clippy**

Run:

```powershell
$env:CARGO_TARGET_DIR='C:\Users\jeram\AppData\Local\Temp\polterdesk-codex-status-tests'
cargo test --test unit window_
cargo clippy --test unit -- -D warnings
```

Expected: all window tests pass and Clippy emits no warnings.

- [ ] **Step 6: Commit Task 2 only**

```powershell
git add -- src/layout/windows.rs tests/window_layout_test.rs
git diff --cached --check
git commit -m "Add opt-in maximized window policy"
```

---

### Task 3: Propagate the policy through the worker and toggle

**Files:**
- Modify: `src/layout/windows.rs`
- Modify: `src/layout/service.rs`
- Modify: `src/main.rs`
- Modify: `src/ui/layouts_tab.rs`
- Test: `tests/layout_service_test.rs`
- Test: `tests/layouts_ui_test.rs`

**Interfaces:**
- Consumes: `Settings::restore_maximized_windows` and `WindowRestorePolicy` from Tasks 1-2.
- Produces: `LayoutCommand::SetRestoreMaximizedWindows`, a policy field on `RestoreProfile`, live automatic policy updates, and the Layouts toggle.

- [ ] **Step 1: Write failing worker propagation tests**

Change the fake backend in `tests/layout_service_test.rs` to record the policy:

```rust
fn restore(
    &mut self,
    _saved: &[WindowSnapshot],
    policy: WindowRestorePolicy,
) -> RestoreReport {
    let mut state = self.0.lock().expect("fake window state");
    state
        .calls
        .push(format!("window.restore:{}", policy.allow_activating_maximize));
    state.restores.pop_front().unwrap_or_default()
}
```

Add a test that sends `SetRestoreMaximizedWindows { enabled: true }`, triggers an armed automatic combined-profile restore, and asserts the call log contains `window.restore:true`. Add a manual-restore assertion that `RestoreProfile { restore_maximized_windows: false, .. }` records `window.restore:false` even when the automatic setting is true.

Use this complete test body:

```rust
#[test]
fn layout_service_maximized_window_policy_flows_to_manual_and_automatic_restore() {
    let temp = TempStore::new();
    let display = FakeDisplay::default();
    let windows = FakeWindow::default();
    let clock = ManualClock::default();
    let (_events, emit) = event_log();
    let saved = topology(vec![entry("A", 0, true)]);
    let displaced = topology(vec![entry("A", 100, true)]);
    {
        let mut state = display.0.lock().unwrap();
        state.captures.extend([
            Ok(DisplayCapture {
                snapshot: displaced.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: displaced,
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
            Ok(DisplayCapture {
                snapshot: saved.clone(),
                warnings: Vec::new(),
            }),
        ]);
        state
            .current_monitors
            .extend((0..3).map(|_| Ok(vec![monitor("A")])));
        state.restores.push_back(successful_display_restore());
    }
    windows
        .0
        .lock()
        .unwrap()
        .restores
        .extend([RestoreReport::default(), RestoreReport::default()]);
    let mut store = LayoutProfileStore {
        armed_profile_id: Some("combined".into()),
        ..Default::default()
    };
    store.profiles.extend([
        profile("combined", ProfileScope::DisplaysAndWindows, saved.clone()),
        profile("windows", ProfileScope::WindowsOnly, saved),
    ]);
    let mut worker = LayoutWorker::new(
        store,
        temp.path.clone(),
        display,
        windows.clone(),
        clock.clone(),
        emit,
    );

    worker.handle_command(LayoutCommand::SetRestoreMaximizedWindows { enabled: true });
    worker.handle_command(LayoutCommand::TopologyChanged);
    clock.advance(Duration::from_millis(1500));
    worker.poll_automatic();
    clock.advance(Duration::from_millis(500));
    worker.poll_automatic();
    worker.handle_command(LayoutCommand::RestoreProfile {
        profile_id: "windows".into(),
        experimental_dpi: false,
        restore_maximized_windows: false,
    });

    assert_eq!(
        windows.0.lock().unwrap().calls,
        vec!["window.restore:true", "window.restore:false"]
    );
}
```

- [ ] **Step 2: Write failing UI command tests**

In `tests/layouts_ui_test.rs`, require:

```rust
assert_eq!(
    model.command_for("desk", LayoutAction::Restore, true, true),
    Ok(LayoutCommand::RestoreProfile {
        profile_id: "desk".into(),
        experimental_dpi: true,
        restore_maximized_windows: true,
    })
);
```

Also assert that `mark_command_sent` accepts `LayoutCommand::SetRestoreMaximizedWindows { enabled: true }` and marks the model busy with the corresponding operation.

- [ ] **Step 3: Run focused tests and verify RED**

Run:

```powershell
$env:CARGO_TARGET_DIR='C:\Users\jeram\AppData\Local\Temp\polterdesk-codex-status-tests'
cargo test --test unit layout_service_maximized_window_policy
cargo test --test unit layouts_view_model_turns_actions_into_commands_and_tracks_events
```

Expected: compilation fails because the command variants, worker policy, and backend trait signature are absent.

- [ ] **Step 4: Extend the command/event protocol**

Add `restore_maximized_windows: bool` to `LayoutCommand::RestoreProfile`. Add these variants:

```rust
LayoutCommand::SetRestoreMaximizedWindows { enabled: bool }
LayoutOperation::SetRestoreMaximizedWindows { enabled: bool }
LayoutOperationSuccess::RestoreMaximizedWindowsChanged { enabled: bool }
```

Handle the setting command exactly like `SetExperimentalDpi`: update the worker field, emit success, perform no profile-store mutation, and continue serving.

- [ ] **Step 5: Make the worker own manual and automatic policies**

Add to `LayoutWorker`:

```rust
automatic_restore_maximized_windows: bool,
```

Initialize it to `false` and add:

```rust
pub fn with_automatic_restore_maximized_windows(mut self, enabled: bool) -> Self {
    self.automatic_restore_maximized_windows = enabled;
    self
}
```

Change `WindowBackend::restore` to accept `WindowRestorePolicy`. Make `WindowsWindowBackend::restore` pass that policy to `restore_window_snapshots`.

Change `restore_profile_command` and `restore_profile` to accept `restore_maximized_windows: bool`. Construct:

```rust
WindowRestorePolicy {
    allow_activating_maximize: restore_maximized_windows,
}
```

Use the command field for manual restore and `self.automatic_restore_maximized_windows` for automatic restore.

- [ ] **Step 6: Initialize production startup policy**

Change the production worker factory signature to:

```rust
pub fn spawn_windows_layout_worker<E>(
    store_path: PathBuf,
    automatic_experimental_dpi: bool,
    automatic_restore_maximized_windows: bool,
    emit: E,
) -> io::Result<LayoutServiceHandle>
```

Apply both builder methods when constructing the worker. In `src/main.rs`, pass `settings.restore_maximized_windows` immediately after `settings.experimental_dpi_restore`.

- [ ] **Step 7: Add and wire the Layouts toggle**

Change `LayoutsTab::render` to receive both booleans. Add this toggle beneath the experimental-DPI toggle:

```rust
SettingsView::render_toggle(
    "restore-maximized-windows-toggle",
    restore_maximized_windows,
    "Restore maximized windows",
    |this, _, _, cx| {
        this.settings.restore_maximized_windows =
            !this.settings.restore_maximized_windows;
        let enabled = this.settings.restore_maximized_windows;
        this.apply_settings();
        this.send_layout_command(LayoutCommand::SetRestoreMaximizedWindows { enabled });
        cx.notify();
    },
    cx,
)
```

Render this warning directly below it:

```rust
"Opt in only if needed: Windows may activate or reorder a window while restoring its maximized state."
```

Pass `this.settings.restore_maximized_windows` through `command_for` into manual restore commands. Add labels/status formatting for the new operation and success variant. Update `SettingsView::render` to pass both settings into `LayoutsTab::render`.

- [ ] **Step 8: Run focused and full unit tests**

Run:

```powershell
$env:CARGO_TARGET_DIR='C:\Users\jeram\AppData\Local\Temp\polterdesk-codex-status-tests'
cargo test --test unit layout_service_maximized_window_policy
cargo test --test unit layouts_
cargo test --test unit
```

Expected: focused tests and the full unit suite pass.

- [ ] **Step 9: Commit Task 3 protocol, toggle, and overlapping transient-status files**

Stage the protocol/toggle files together with the already-approved overlapping transient-status implementation and its two tests. Do not include scrolling or status-position changes, which remain Task 4. Commit:

```powershell
git add -- src/layout/windows.rs src/layout/service.rs src/main.rs src/ui/layouts_tab.rs src/ui/settings_window.rs tests/layout_service_test.rs tests/layouts_ui_test.rs
git diff --cached --check
git commit -m "Wire layout restore UI options"
```

---

### Task 4: Reposition statuses and isolate profile scrolling

**Files:**
- Modify: `src/ui/layouts_tab.rs`
- Modify: `src/ui/settings_window.rs`
- Test: `tests/layouts_ui_test.rs`
- Test: `tests/release_contract_test.rs`

**Interfaces:**
- Consumes: existing `LayoutEvent` results and GPUI entity context.
- Produces: `StatusDismissal`, revision-safe four-second expiry, `layouts-root`, `layout-operation-status`, and `saved-layouts-list` UI regions.

- [ ] **Step 1: Re-run the existing transient tests committed by Task 3**

The worktree already contains tests named:

```rust
layouts_automatic_no_change_notice_expires_after_four_seconds
layouts_stale_notice_timer_does_not_clear_a_newer_status
```

Retain their exact requirements: `StatusDismissal::delay()` equals `Duration::from_secs(4)`, matching tokens clear the notice, and stale tokens do not clear a newer status.

- [ ] **Step 2: Add a failing structural UI contract**

Add to `tests/release_contract_test.rs`:

```rust
#[test]
fn layouts_status_precedes_controls_and_only_profile_rows_scroll() {
    let layouts = include_str!("../src/ui/layouts_tab.rs");
    let settings = include_str!("../src/ui/settings_window.rs");
    let status = layouts.find("layout-operation-status").unwrap();
    let heading = layouts.find("new-layout-profile").unwrap();
    let list = layouts.find("saved-layouts-list").unwrap();

    assert!(status < heading && heading < list);
    let list_region = &layouts[list..];
    assert!(list_region.contains("overflow_y_scrollbar"));
    assert!(settings.contains("SettingsTab::Layouts"));
    assert!(settings.contains("overflow_hidden"));
}
```

- [ ] **Step 3: Run the structural test and verify RED**

Run:

```powershell
$env:CARGO_TARGET_DIR='C:\Users\jeram\AppData\Local\Temp\polterdesk-codex-status-tests'
cargo test --test unit layouts_status_precedes_controls_and_only_profile_rows_scroll
```

Expected: the test fails because the new element IDs and Layouts overflow behavior are absent.

- [ ] **Step 4: Finalize revision-safe status expiry**

Keep `AUTOMATIC_NO_CHANGE_NOTICE_DURATION` at four seconds. `LayoutsViewModel::apply_event` returns a `StatusDismissal` only for an automatic `RestoreProfile` whose result is `LayoutOperationSuccess::NoChange`. Every status replacement increments `status_revision`; `dismiss_status(revision)` clears only a matching current status.

In `SettingsView::handle_layout_event`, schedule:

```rust
if let Some(dismissal) = self.layouts.apply_event(event) {
    cx.spawn(async move |view, cx| {
        Timer::after(dismissal.delay()).await;
        let _ = view.update(cx, |view, cx| {
            if view.layouts.model.dismiss_status(dismissal.revision()) {
                cx.notify();
            }
        });
    })
    .detach();
}
cx.notify();
```

- [ ] **Step 5: Make the Layouts root own height and profile rows own scrolling**

Give the root these constraints:

```rust
div()
    .id("layouts-root")
    .size_full()
    .min_h(px(0.0))
    .flex()
    .flex_col()
    .gap_4()
```

Render the optional status card first with `.id("layout-operation-status")`. Render the heading, restore options, and create form next. Wrap only the empty state or profile rows in:

```rust
div()
    .id("saved-layouts-list")
    .flex_1()
    .min_h(px(0.0))
    .overflow_y_scrollbar()
    .pr_1()
    .flex()
    .flex_col()
    .gap_3()
```

Move the current profile-row mapping into that child without changing its buttons or restore-availability explanations.

- [ ] **Step 6: Disable outer scrolling only for Layouts**

Build the settings content container with conditional overflow:

```rust
div()
    .id("settings-content")
    .flex_1()
    .min_h(px(0.0))
    .p_4()
    .when(self.active_tab == SettingsTab::Layouts, |content| {
        content.overflow_hidden()
    })
    .when(self.active_tab != SettingsTab::Layouts, |content| {
        content.overflow_y_scrollbar()
    })
    .child(tab_content)
```

- [ ] **Step 7: Run UI, structural, and full tests**

Run:

```powershell
$env:CARGO_TARGET_DIR='C:\Users\jeram\AppData\Local\Temp\polterdesk-codex-status-tests'
cargo test --test unit layouts_
cargo test --test unit layouts_status_precedes_controls_and_only_profile_rows_scroll
cargo test --test unit
```

Expected: all focused and full unit tests pass.

- [ ] **Step 8: Commit Task 4**

```powershell
git add -- src/ui/layouts_tab.rs src/ui/settings_window.rs tests/layouts_ui_test.rs tests/release_contract_test.rs
git diff --cached --check
git commit -m "Improve layout status and profile scrolling"
```

---

### Task 5: Document and verify the finished behavior

**Files:**
- Modify: `README.md`

**Interfaces:**
- Consumes: completed UI and policy behavior.
- Produces: operator documentation and release evidence.

- [ ] **Step 1: Update the window-restore documentation**

Replace the README statement that maximized placement is always skipped with text that says:

```markdown
By default, a non-noop maximized placement is skipped because Windows has no documented
nonactivating maximize command. **Restore maximized windows** is a global opt-in that allows the
documented activating maximize operation for manual and automatic restores. It may briefly move
focus or alter window Z-order; all other window identity, responsiveness, geometry, and safety
checks remain enabled.
```

Add one sentence explaining that routine automatic no-change notices dismiss after four seconds and that saved profile rows scroll independently.

- [ ] **Step 2: Run the complete verification matrix**

Run:

```powershell
$env:CARGO_TARGET_DIR='C:\Users\jeram\AppData\Local\Temp\polterdesk-codex-status-tests'
cargo fmt --check
cargo test --test unit
cargo test --test unit -- --ignored --test-threads=1
cargo clippy -- -D warnings
cargo clippy --test unit -- -D warnings
cargo +1.88.0 check --locked
cargo build --release
git diff --check 86252f092fd04406e261bf26c764ae20a2f5185e..HEAD
```

Expected: 149 or more regular tests pass, all four ignored read-only Windows checks pass, Clippy is warning-free, the Rust 1.88 check passes, and the release build succeeds.

- [ ] **Step 3: Commit the documentation**

```powershell
git add -- README.md
git diff --cached --check
git commit -m "Document maximized window restore option"
```

- [ ] **Step 4: Request final read-only review**

Ask the reviewer to inspect the range from the pre-feature commit through `HEAD`, confirm default-off persistence, manual and automatic policy propagation, the narrow focus/Z-order exception, timer revision safety, status position, and list scrolling. Fix every Critical or Important finding before completion.

- [ ] **Step 5: Verify final cleanliness**

Run:

```powershell
git status --porcelain=v1
git diff --check 86252f092fd04406e261bf26c764ae20a2f5185e..HEAD
```

Expected: no status output and no whitespace errors.
