use polterdesk::layout::model::{LayoutProfile, ProfileScope};
use polterdesk::layout::store::LayoutProfileStore;
use std::path::PathBuf;

fn temp_store_path() -> PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "polterdesk-layout-store-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    directory.join("display-layouts.json")
}

#[test]
fn layout_store_replaces_existing_versioned_profile_atomically() {
    let path = temp_store_path();
    let first = LayoutProfileStore {
        schema_version: 1,
        profiles: vec![LayoutProfile {
            id: "home".into(),
            name: "Home desk".into(),
            scope: ProfileScope::DisplaysOnly,
            captured_at: 123,
            display_snapshot: None,
            window_snapshots: Vec::new(),
        }],
        armed_profile_id: Some("home".into()),
    };
    let replacement = LayoutProfileStore {
        schema_version: 1,
        armed_profile_id: None,
        profiles: Vec::new(),
    };

    first.save_to(&path).unwrap();
    replacement.save_to(&path).unwrap();
    let loaded = LayoutProfileStore::load_from(&path).unwrap();

    assert_eq!(loaded, replacement);
    assert_ne!(loaded, first);
    let temporary_count = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(".display-layouts.json.") && name.ends_with(".tmp")
        })
        .count();
    assert_eq!(temporary_count, 0);
}

#[test]
fn layout_store_defaults_missing_arm_for_older_json() {
    let store: LayoutProfileStore =
        serde_json::from_str(r#"{"schema_version":1,"profiles":[]}"#).unwrap();

    assert_eq!(store.armed_profile_id, None);
}

#[test]
fn layout_store_preserves_invalid_json_as_timestamped_corrupt_file() {
    let path = temp_store_path();
    std::fs::write(&path, "{ not valid json").unwrap();

    let loaded = LayoutProfileStore::load_from(&path).unwrap();

    assert_eq!(loaded, LayoutProfileStore::default());
    assert!(!path.exists());
    let corrupt_count = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("display-layouts.corrupt-")
        })
        .count();
    assert_eq!(corrupt_count, 1);
}

#[test]
fn layout_store_preserves_invalid_utf8_as_timestamped_corrupt_file() {
    let path = temp_store_path();
    let invalid_utf8 = b"{\xff}";
    std::fs::write(&path, invalid_utf8).unwrap();

    let loaded = LayoutProfileStore::load_from(&path).unwrap();

    assert_eq!(loaded, LayoutProfileStore::default());
    assert!(!path.exists());
    let corrupt_path = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|entry| {
            entry
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("display-layouts.corrupt-")
        })
        .unwrap();
    assert_eq!(std::fs::read(corrupt_path).unwrap(), invalid_utf8);
}

#[test]
fn layout_store_rejects_unsupported_schema_without_altering_file() {
    let path = temp_store_path();
    let future_store = br#"{"schema_version":2,"future_field":{"must":"survive"},"profiles":[]}"#;
    std::fs::write(&path, future_store).unwrap();

    let error = LayoutProfileStore::load_from(&path).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(std::fs::read(&path).unwrap(), future_store);
}

#[test]
fn layout_store_does_not_save_unsupported_schema() {
    let path = temp_store_path();
    let unsupported = LayoutProfileStore {
        schema_version: 2,
        armed_profile_id: None,
        profiles: Vec::new(),
    };

    let error = unsupported.save_to(&path).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(!path.exists());
}
