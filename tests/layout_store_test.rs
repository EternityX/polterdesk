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
fn layout_store_round_trips_versioned_profiles_atomically() {
    let path = temp_store_path();
    let store = LayoutProfileStore {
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

    store.save_to(&path).unwrap();
    let loaded = LayoutProfileStore::load_from(&path).unwrap();

    assert_eq!(loaded, store);
    assert!(!path.with_extension("tmp").exists());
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
