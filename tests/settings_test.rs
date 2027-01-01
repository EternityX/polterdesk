use polterdesk::app_state::{change_settings, AppState};
use polterdesk::settings::{HotkeyBinding, Modifier, Settings, ThemeMode, VirtualKey};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;

fn temp_settings_path() -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "polterdesk-test-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("settings.json")
}

#[test]
fn serialize_deserialize_roundtrip() {
    let settings = Settings {
        hotkey: Some(HotkeyBinding {
            modifiers: vec![Modifier::Ctrl, Modifier::Shift],
            key: VirtualKey::Char('D'),
        }),
        start_with_windows: true,
        theme_mode: ThemeMode::Light,
        ..Settings::default()
    };

    let json = serde_json::to_string(&settings).unwrap();
    let deserialized: Settings = serde_json::from_str(&json).unwrap();

    let hotkey = deserialized
        .hotkey
        .expect("hotkey should be present after roundtrip");
    assert_eq!(hotkey.modifiers, vec![Modifier::Ctrl, Modifier::Shift]);
    assert_eq!(hotkey.key, VirtualKey::Char('D'));
    assert!(deserialized.start_with_windows);
    assert_eq!(deserialized.theme_mode, ThemeMode::Light);
}

#[test]
fn default_settings_has_ctrl_alt_h() {
    let settings = Settings::default();
    let hotkey = settings
        .hotkey
        .expect("default settings should have a hotkey");
    assert_eq!(hotkey.modifiers, vec![Modifier::Ctrl, Modifier::Alt]);
    assert_eq!(hotkey.key, VirtualKey::Char('H'));
    assert!(!settings.start_with_windows);
    assert_eq!(settings.theme_mode, ThemeMode::Dark);
}

#[test]
fn restore_maximized_windows_defaults_off_for_older_settings_json() {
    let settings: Settings =
        serde_json::from_str(r#"{"hotkey":null,"start_with_windows":false,"theme_mode":"dark"}"#)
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

/// The files next to `path` that are not `path` itself.
fn siblings(path: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|entry| entry != path)
        .collect()
}

#[test]
fn missing_file_is_created_with_defaults() {
    let path = temp_settings_path();

    assert_eq!(Settings::load_from(&path).unwrap(), Settings::default());
    assert_eq!(Settings::load_from(&path).unwrap(), Settings::default());
    assert!(path.exists());
    assert!(siblings(&path).is_empty(), "no temporary file may be left");
}

#[test]
fn malformed_file_is_kept_under_another_name() {
    for contents in [
        &b"not valid json!!!"[..],
        br#"{"hotkey":null,"start_with_windows":true,"theme_mo"#,
        b"{\xff}",
    ] {
        let path = temp_settings_path();
        std::fs::write(&path, contents).unwrap();

        assert_eq!(Settings::load_from(&path).unwrap(), Settings::default());

        let backups = siblings(&path);
        assert_eq!(backups.len(), 1);
        assert!(backups[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("settings.corrupt-"));
        assert_eq!(std::fs::read(&backups[0]).unwrap(), contents);
        assert_eq!(Settings::load_from(&path).unwrap(), Settings::default());
    }
}

#[test]
fn one_invalid_field_does_not_reset_the_others() {
    let path = temp_settings_path();
    std::fs::write(
        &path,
        r#"{"hotkey":null,"start_with_windows":true,"theme_mode":"system","start_minimized":true}"#,
    )
    .unwrap();
    let expected = Settings {
        hotkey: None,
        start_with_windows: true,
        start_minimized: true,
        ..Settings::default()
    };

    assert_eq!(Settings::load_from(&path).unwrap(), expected);
    assert_eq!(siblings(&path).len(), 1, "the original must be kept");
    assert_eq!(Settings::load_from(&path).unwrap(), expected);
    assert_eq!(siblings(&path).len(), 1, "the repaired file must be valid");
}

#[test]
fn missing_field_uses_its_default_without_replacing_the_file() {
    let path = temp_settings_path();
    let contents = r#"{"hotkey":null,"start_with_windows":true}"#;
    std::fs::write(&path, contents).unwrap();

    assert_eq!(
        Settings::load_from(&path).unwrap(),
        Settings {
            hotkey: None,
            start_with_windows: true,
            ..Settings::default()
        }
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
}

#[test]
fn other_read_errors_are_reported_and_change_nothing() {
    // Reading a folder fails with something other than "not found".
    let path = temp_settings_path();
    std::fs::create_dir(&path).unwrap();

    assert!(Settings::load_from(&path).is_err());
    assert!(path.is_dir());
    assert!(siblings(&path).is_empty());
}

#[test]
fn invalid_hotkeys_are_replaced_on_load() {
    let path = temp_settings_path();
    std::fs::write(
        &path,
        r#"{"hotkey":{"modifiers":[],"key":"A"},"taskbar_hotkey":{"modifiers":["ctrl"],"key":12}}"#,
    )
    .unwrap();

    let settings = Settings::load_from(&path).unwrap();

    assert_eq!(settings.hotkey, Some(HotkeyBinding::default()));
    assert_eq!(settings.taskbar_hotkey, None);
}

#[test]
fn a_change_leaves_every_other_setting_as_it_is_now() {
    let path = temp_settings_path();
    let state = AppState::new(Settings::default(), mpsc::channel().0);
    state.lock().unwrap().settings_path = Some(path.clone());

    // The tray, the taskbar and the settings window each change their own field.
    change_settings(&state, |settings| settings.start_with_windows = true);
    state.lock().unwrap().settings.taskbar_original_state = Some(2);
    let shown = change_settings(&state, |settings| settings.start_minimized = true);

    assert_eq!(
        shown,
        Settings {
            start_with_windows: true,
            start_minimized: true,
            taskbar_original_state: Some(2),
            ..Settings::default()
        }
    );
    assert_eq!(Settings::load_from(&path).unwrap(), shown);
}

#[test]
fn f12_key_is_invalid() {
    let binding = HotkeyBinding {
        modifiers: vec![Modifier::Ctrl],
        key: VirtualKey::F(12),
    };
    assert!(!binding.is_valid());
}

#[test]
fn empty_modifiers_is_invalid() {
    let binding = HotkeyBinding {
        modifiers: vec![],
        key: VirtualKey::Char('H'),
    };
    assert!(!binding.is_valid());
}

#[test]
fn valid_binding_passes_validation() {
    let binding = HotkeyBinding::default();
    assert!(binding.is_valid());
}
