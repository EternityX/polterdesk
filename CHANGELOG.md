# Changelog

Notable changes to Polterdesk, newest first. Versions follow [Semantic Versioning](https://semver.org).

## [Unreleased]

### Fixed

- Layouts that restore when monitors reconnect now also put your windows back when the monitors had
  to be rearranged first ([#8](https://github.com/EternityX/polterdesk/issues/8)).
- Polterdesk no longer turns off taskbar auto-hide if you already had it on in Windows
  ([#12](https://github.com/EternityX/polterdesk/issues/12)).

## [1.3.0] - 2026-12-26

### Added

- **Layouts**: save where your windows and monitors are, and put them back with one click.
  - Keep as many layouts as you like, and rename, update or delete each one.
  - Choose what a layout remembers: windows and monitors, only windows, or only monitors.
  - Windows return to their saved position, size, and minimized or maximized state.
  - Monitors return to their saved resolution, orientation, refresh rate, arrangement and main
    display.
  - Turn on **Restore when monitors reconnect** for one layout to bring it back by itself, for
    example when you dock a laptop.
  - Optionally restore maximized windows, and display scaling (experimental).

### Fixed

- Double-clicking inside apps that use the same list control as the desktop, such as Everything, no
  longer hides or shows your icons ([#4](https://github.com/EternityX/polterdesk/issues/4)).
- Debug builds no longer register themselves to start with Windows.

### Changed

- Building from source now needs Rust 1.88 or newer.

## [1.2.0] - 2026-06-14

### Fixed

- Polterdesk now waits for Windows' font system at logon instead of failing to launch.
- Icon and taskbar visibility are read from Windows at startup, so the first toggle does the right
  thing and the tray tooltip stays correct.
- Starting with Windows works when the path to `polterdesk.exe` contains spaces.

## [1.1.0] - 2026-03-26

### Added

- Settings for what the window's minimize and close buttons do.

### Fixed

- Polterdesk now waits for the taskbar to be ready at logon before continuing.

## [1.0.1] - 2026-03-18

Initial release.

[1.3.0]: https://github.com/EternityX/polterdesk/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/EternityX/polterdesk/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/EternityX/polterdesk/compare/v1.0.1...v1.1.0
[1.0.1]: https://github.com/EternityX/polterdesk/releases/tag/v1.0.1
