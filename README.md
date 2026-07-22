<p align="center">
  <img src="assets/logo.png" alt="Polterdesk" width="128" height="128" />
</p>

<h1 align="center">Polterdesk</h1>

<p align="center">
  Toggle desktop icon and taskbar visibility on Windows with a double-click or hotkey.<br />
  A tiny Windows utility that stays out of your way.
</p>

<p align="center">
  <a href="https://github.com/EternityX/polterdesk/releases">Download</a> &middot;
  <a href="https://github.com/EternityX/polterdesk/issues">Report a Bug</a>
</p>


<div align="center">

[![CI](https://github.com/EternityX/polterdesk/actions/workflows/ci.yml/badge.svg?branch=master&event=push)](https://github.com/EternityX/polterdesk/actions/workflows/ci.yml)
[![Crate Version](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2FEternityX%2Fpolterdesk%2Fmaster%2FCargo.toml&query=$.package.version&label=version)](https://github.com/EternityX/polterdesk)

</div>

---

<p align="center">
  <img src="https://github.com/EternityX/polterdesk/blob/master/assets/image.png" alt="Polterdesk" width="512" height="512" />
</p>

Inspired by [Stardock Fences'](https://www.stardock.com/products/fences/) double-click to hide/show desktop icons feature. **Polterdesk** is a lightweight, open-source, and most importantly, free alternative to that feature.

## Features

- **Double-click** an empty area of your desktop to hide/show all icons
- **Global hotkey** (default `Ctrl+Alt+H`) works from any application
- **Taskbar auto-hide** toggles alongside icons (configurable)
- **Click blocking** prevents accidentally opening files when icons are hidden
- **Named layout profiles** restore display arrangements and already-open windows
- **Tray icon** with right-click menu for quick access

## Requirements

- Windows 10 (1903+) or Windows 11
- [Visual C++ Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe) (if not already installed)

## Usage

1. Download `polterdesk.exe` from the [releases page](https://github.com/EternityX/polterdesk/releases)
2. Run it - a tray icon appears in the notification area
3. **Double-click** the desktop to hide icons, double-click again to show them
4. Or press **Ctrl+Alt+H** from anywhere

### Settings

Right-click the tray icon and select **Open** (or single-click) to access settings:

- **Hotkey** - click the field and press a new key combination to change it
- **Start with Windows** - launch automatically on login
- **Also hide taskbar** - toggle the taskbar alongside icons

### Layout profiles

Open **Settings > Layouts** to save a named snapshot with one of three scopes. Saved profile rows
scroll independently while the status and controls remain visible:

- **Displays** - the connected monitors' resolutions, orientations, refresh rates, primary display,
  and relative positions
- **Windows** - the positions and minimized/restored state of eligible windows that are open when
  the profile is captured
- **Displays + windows** - the display topology first, followed by eligible windows after the
  topology settles

Profiles are manual by default: select **Restore** when you want to apply one. A profile containing
displays can also be **armed** for automatic restore. Only one profile can be armed at a time. After
Windows reports a display change, Polterdesk waits for stable topology readings before attempting
the armed profile. Window-only profiles cannot be armed.

Display restore is deliberately fail-closed. The connected physical monitor set must match the
saved set exactly; a missing monitor, an extra monitor, or ambiguous identity disables restore and
automatic restore does not change anything. Disconnecting a saved monitor leaves an armed profile
waiting. Reconnecting the exact set allows a new automatic attempt after the topology stabilizes.
Restoring a layout that already matches is a no-op.

Monitor matching uses EDID identity rather than GPU source or connector IDs, so moving the same
physical monitors between ports or docks is supported when their EDID data remains available.
A missing or unreadable EDID makes capture or restore availability unavailable with an error.
Multiple monitors with valid but indistinguishable identities are reported as ambiguous instead of
guessed. Both cases fail closed. Only connected, non-overlapping **extended desktop** layouts are
supported; cloned/mirrored displays are not captured as restorable profiles.

Window restore is open-window-only. Polterdesk never launches applications or reopens windows that
have been closed. It excludes hidden, cloaked, tool, owned, shell/system, and unidentified-process
windows. It does not intentionally activate windows or change their Z-order. By default, a non-noop
maximized placement is skipped because Windows has no documented nonactivating maximize command.
**Restore maximized windows** is a global opt-in that allows the documented activating maximize
operation for manual and automatic restores. It may briefly move focus or alter window Z-order; all
other window identity, responsiveness, geometry, and safety checks remain enabled. Elevated
applications normally
cannot be moved by a non-elevated Polterdesk process and are reported as skipped. Snap-group state
and virtual-desktop membership are not captured or restored; a restored rectangle may therefore
lose its Windows snap relationship, and windows on other virtual desktops may be excluded as
cloaked.

Every attempt produces a structured restore report. Routine automatic no-change notices dismiss after
four seconds. Display topology can be already matching,
applied, rolled back, skipped, or failed; window entries are counted as restored, skipped with a
reason, or indeterminate. An indeterminate result means an asynchronous Windows placement may have
been posted but could not be verified safely, so inspect that window manually. Skips and warnings
are nonfatal and do not imply that every requested item was restored.

Window geometry is stored in DPI-independent units so mixed-DPI monitor layouts work without the
experimental setting. **Use experimental DPI restoration** additionally attempts to restore each
display's Windows scaling level. It is off by default because it relies on undocumented Windows CCD
behavior, may stop working after a Windows update, and can be skipped or reported as a warning when
the required API behavior is unavailable. Review the restore report after every experimental DPI
attempt.

The ignored, operator-driven scenarios in `tests/manual_layout_integration.rs` cover the live
Windows safety checklist. The test harness only prints steps and records an explicit acknowledgement;
it never changes a display or window itself.

### Planned
- macOS support

## Building from Source

### Prerequisites

- Rust stable (>= 1.88) with `x86_64-pc-windows-msvc` target
- Visual Studio Build Tools 2022 (MSVC v143)
- Windows SDK 10.0.22621.0+

### Build

```powershell
cargo build --release
```

The binary is at `target\release\polterdesk.exe`.

### Run Tests

```powershell
cargo test --test unit                         # pure automated tests used by CI
cargo test --test manual_layout_integration -- --list  # list ignored manual scenarios
```

Run a manual scenario by its exact test name without setting the acknowledgement variable first;
the failed run prints its checklist. After completing and verifying those steps, rerun it with the
case ID shown in the failure message. For example:

```powershell
$env:POLTERDESK_MANUAL_LAYOUT_CASE = "same_layout_noop"
cargo test --test manual_layout_integration manual_same_layout_noop -- --ignored --nocapture --test-threads=1
```

## License

MIT
