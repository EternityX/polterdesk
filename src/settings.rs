use crate::files;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Keyboard modifier keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Modifier {
    Ctrl,
    Alt,
    Shift,
    Win,
}

/// Virtual key for the hotkey binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum VirtualKey {
    Char(char),
    F(u8),
}

impl VirtualKey {
    /// Returns true if this key is F12 (prohibited).
    pub fn is_f12(&self) -> bool {
        matches!(self, VirtualKey::F(12))
    }
}

/// A hotkey binding consisting of modifiers and a primary key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyBinding {
    pub modifiers: Vec<Modifier>,
    pub key: VirtualKey,
}

impl Default for HotkeyBinding {
    fn default() -> Self {
        Self {
            modifiers: vec![Modifier::Ctrl, Modifier::Alt],
            key: VirtualKey::Char('H'),
        }
    }
}

impl HotkeyBinding {
    /// Validates the binding. Returns false if F12 or no modifiers.
    pub fn is_valid(&self) -> bool {
        !self.modifiers.is_empty() && !self.key.is_f12()
    }
}

/// Behavior when the settings window minimize button is clicked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MinimizeBehavior {
    Taskbar,
    #[default]
    Tray,
}

/// Behavior when the settings window close button is clicked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseBehavior {
    Exit,
    #[default]
    Tray,
}

/// UI theme mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

/// User settings persisted to %APPDATA%\Polterdesk\settings.json.
///
/// Fields missing from the file take their value from `Settings::default`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub hotkey: Option<HotkeyBinding>,
    pub start_with_windows: bool,
    pub theme_mode: ThemeMode,
    /// When true, all toggle actions (hotkey + double-click) also toggle taskbar auto-hide.
    pub hide_taskbar_with_icons: bool,
    /// Separate hotkey for taskbar toggle; active only when hide_taskbar_with_icons is false.
    pub taskbar_hotkey: Option<HotkeyBinding>,
    /// When true, the app starts hidden in the system tray (no settings window shown).
    pub start_minimized: bool,
    /// What happens when the minimize button is clicked.
    pub minimize_behavior: MinimizeBehavior,
    /// What happens when the close button is clicked.
    pub close_behavior: CloseBehavior,
    /// Persisted original taskbar state for crash recovery; cleared after restore.
    pub taskbar_original_state: Option<u32>,
    /// Enables the opt-in, unsupported DPI restoration backend for layout profiles.
    pub experimental_dpi_restore: bool,
    /// Allows documented maximized-state restoration even though it may activate or reorder windows.
    pub restore_maximized_windows: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: Some(HotkeyBinding::default()),
            start_with_windows: false,
            theme_mode: ThemeMode::Dark,
            hide_taskbar_with_icons: true,
            start_minimized: false,
            minimize_behavior: MinimizeBehavior::Tray,
            close_behavior: CloseBehavior::Tray,
            taskbar_hotkey: None,
            taskbar_original_state: None,
            experimental_dpi_restore: false,
            restore_maximized_windows: false,
        }
    }
}

impl Settings {
    /// Returns the path to the settings file.
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|appdata| {
            PathBuf::from(appdata)
                .join("Polterdesk")
                .join("settings.json")
        })
    }

    /// Loads settings, creating the file if there is none yet.
    ///
    /// A damaged file is kept under another name, and every setting that can still be read from it
    /// is used. Any other read error is returned without touching the file, which is probably fine
    /// and must not be replaced with defaults.
    pub fn load_from(path: &Path) -> io::Result<Self> {
        let (mut settings, mut changed) = match fs::read(path) {
            Ok(contents) => match serde_json::from_slice(&contents) {
                Ok(settings) => (settings, false),
                Err(error) => {
                    eprintln!("Failed to parse settings: {error}");
                    files::set_aside_corrupt(path)?;
                    (Self::salvage(&contents), true)
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => (Self::default(), true),
            Err(error) => return Err(error),
        };
        changed |= settings.replace_invalid_hotkeys();
        if changed {
            if let Err(error) = settings.save_to(path) {
                eprintln!("Failed to save settings: {error}");
            }
        }
        Ok(settings)
    }

    /// Reads whichever fields are valid and uses the defaults for the rest.
    fn salvage(contents: &[u8]) -> Self {
        let mut settings = Self::default();
        if let Ok(serde_json::Value::Object(fields)) = serde_json::from_slice(contents) {
            let Ok(serde_json::Value::Object(mut accepted)) = serde_json::to_value(&settings)
            else {
                return settings;
            };
            for (name, value) in fields {
                let mut candidate = accepted.clone();
                candidate.insert(name, value);
                if let Ok(valid) = serde_json::from_value(candidate.clone().into()) {
                    settings = valid;
                    accepted = candidate;
                }
            }
        }
        settings
    }

    /// Returns whether anything had to be replaced.
    fn replace_invalid_hotkeys(&mut self) -> bool {
        let invalid = |hotkey: &Option<HotkeyBinding>| {
            hotkey.as_ref().is_some_and(|binding| !binding.is_valid())
        };
        let mut replaced = false;
        if invalid(&self.hotkey) {
            eprintln!("Invalid hotkey in settings, reverting to default");
            self.hotkey = Some(HotkeyBinding::default());
            replaced = true;
        }
        if invalid(&self.taskbar_hotkey) {
            eprintln!("Invalid taskbar hotkey in settings, clearing it");
            self.taskbar_hotkey = None;
            replaced = true;
        }
        replaced
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        files::write_atomically(path, &json)
    }
}
