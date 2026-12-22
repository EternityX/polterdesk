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
- **Layouts** save where your windows and monitors are and put them back with one click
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

### Layouts

A layout remembers where your windows and monitors are so you can put them back later. Open
**Settings > Layouts**, select **Save current layout**, give it a name, and choose what it should
remember:

- **Windows and monitors** - monitors are arranged first, then windows are put back
- **Only windows** - position, size, and minimized or maximized state of the windows that are open
- **Only monitors** - resolution, orientation, refresh rate, main display, and arrangement

Each saved layout has these actions:

- **Restore** puts everything back.
- **Update** replaces the layout with what is on screen now. It asks first.
- **Delete** removes it. It asks first.
- **Restore when monitors reconnect** restores the layout by itself after a display change, for
  example when you dock a laptop. One layout at a time can do this, and it must include monitors.

**Options** apply to every layout:

- **Restore maximized windows** - off by default, because Windows may bring these windows to the
  front while restoring them. When off, a window that was saved maximized is left alone.
- **Restore display scaling (experimental)** - also sets each monitor's scale, such as 125%. It uses
  undocumented Windows behavior that an update could break.

Good to know:

- **Snapped windows** return to the exact place they were snapped to. Windows offers no way to
  re-create the snap itself, so afterwards they behave like ordinary windows of that size. A window
  that was snapped and then minimized is saved at its size from before it was snapped.
- **Closed apps stay closed.** Only windows that are already open are moved. Windows on other
  virtual desktops are not included.
- **Apps running as administrator** usually can't be moved unless Polterdesk is too.
- **Monitors must match.** A layout that includes monitors can only be restored when exactly the same
  monitors are connected. They are recognized by their built-in ID, so changing ports or docks is
  fine. Mirrored displays are not supported.
- After a restore, **Details** lists any window that wasn't moved and why.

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
