# Layout Restore UI Options Design

## Goal

Improve the Layouts tab in three related ways:

1. Allow users to opt into restoring genuinely maximized windows even though the documented Windows command may activate those windows or change their Z-order.
2. Keep saved layout profiles usable when many profiles exist by giving the profile list its own scroll viewport.
3. Put operation information where it is immediately visible, directly below the settings tabs, and automatically dismiss routine automatic no-change notices.

## Maximized-window restoration

Add `restore_maximized_windows` to regular persisted settings. It is a global boolean, defaults to `false`, and uses Serde's backward-compatible default so existing settings files remain valid.

The Layouts tab exposes the setting as **Restore maximized windows** with text explaining that Windows' documented maximize command activates a window and may alter focus or Z-order. The setting applies to both manual and automatic profile restores.

When the setting is disabled, the existing fail-closed behavior remains unchanged: a saved maximized state that requires mutation is skipped and reported. When enabled, the window backend may pass the documented `SW_SHOWMAXIMIZED` state through `SetWindowPlacement`. This exception applies only to maximized-state restoration. The backend must still:

- revalidate the target window identity;
- reject unresponsive windows;
- restore the saved normal-position rectangle;
- verify the resulting geometry and maximized state; and
- report API failures or unverifiable results.

Focus or Z-order movement caused by this explicitly enabled maximize operation is accepted rather than converted into an indeterminate result. Normal and minimized restoration keep their current nonactivating commands and safety verification.

The layout worker remains the sole owner of the Windows backend. Manual restore commands carry the current setting, while a setting-change command updates the worker's automatic-restore policy immediately. Startup initializes the worker from persisted settings. No layout-profile schema change is required.

## Layout and scrolling

The Layouts content becomes a full-height flex column. Its order is:

1. Current operation status, when present.
2. Saved-layout heading and New profile action.
3. Restore-option toggles and their warnings.
4. The create-profile form, when open.
5. The saved-profile list.

The settings window keeps its existing tab bar. For the Layouts tab, the content viewport owns the available height without an outer vertical scrollbar. The saved-profile list receives the remaining height and uses its own vertical scrollbar. Other settings tabs retain their existing outer scrolling behavior.

Empty-state content occupies the list region without showing a redundant scrollbar.

## Status lifecycle

All warning, error, success, and informational status cards render first in the Layouts content, immediately below the tabs.

An automatic restore result whose outcome is `NoChange` is routine topology feedback. It schedules dismissal after four seconds. Each status update increments a revision token; a timer clears a status only when its token is still current. This prevents an older timer from erasing a newer warning, failure, or operation result.

Manual restore results and non-routine warnings or failures remain visible until another operation replaces them or the existing UI flow clears them.

## Error handling and safety

- The maximize option is never inferred from a saved profile and never enabled automatically.
- Failure to send the live setting to the worker is shown through the existing layout-service error path; the persisted setting is still available on the next launch.
- Enabling the option does not relax process identity, responsiveness, geometry, monitor matching, focus, or Z-order rules for any non-maximized operation.
- The exact-monitor-set requirement remains unchanged.

## Testing

Add focused tests for:

- the new setting's default and serialization round trip;
- command construction and live worker policy updates;
- default rejection versus opt-in acceptance of `SW_SHOWMAXIMIZED`;
- focus/Z-order verification remaining enforced for non-maximized operations;
- automatic no-change notices requesting a four-second dismissal;
- stale dismissal tokens preserving newer messages; and
- source-level UI contracts placing status before controls and confining scrolling to the profile list.

Run the full unit suite, the ignored read-only Windows checks, formatting, strict Clippy for production and unit targets, the Rust 1.88 locked check, and a release build. A running executable that locks Cargo output must not be terminated unless it is first identified as the intended Polterdesk instance; verification may instead use an isolated Cargo target.
