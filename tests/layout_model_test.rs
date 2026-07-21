use polterdesk::layout::model::{
    validate_extended_layout, DisplayEntry, DisplaySnapshot, LayoutProfile, LayoutValidationError,
    MonitorFingerprint, ProfileScope, Rect,
};
use polterdesk::settings::Settings;

fn monitor(name: &str) -> MonitorFingerprint {
    MonitorFingerprint {
        edid_manufacturer: "ACM".into(),
        edid_product: 1,
        edid_serial_text: name.into(),
        edid_serial_number: 1,
        edid_hash: format!("hash-{name}"),
        friendly_name: name.into(),
    }
}

fn display(
    source_id: &str,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    primary: bool,
) -> DisplayEntry {
    DisplayEntry {
        monitor: monitor(source_id),
        capture_source_key: Some(source_id.into()),
        bounds: Rect {
            x,
            y,
            width,
            height,
        },
        is_primary: primary,
        mode_width: width as u32,
        mode_height: height as u32,
        orientation: 0,
        refresh_rate_millihz: 60_000,
        scaling: 100,
        dpi_relative_step: None,
    }
}

#[test]
fn layout_profile_scope_includes_expected_content() {
    assert!(ProfileScope::DisplaysOnly.includes_displays());
    assert!(!ProfileScope::DisplaysOnly.includes_windows());
    assert!(!ProfileScope::WindowsOnly.includes_displays());
    assert!(ProfileScope::WindowsOnly.includes_windows());
    assert!(ProfileScope::DisplaysAndWindows.includes_displays());
    assert!(ProfileScope::DisplaysAndWindows.includes_windows());
}

#[test]
fn layout_validation_accepts_connected_extended_desktop() {
    let entries = vec![
        display("source-a", 0, 0, 1920, 1080, true),
        display("source-b", 1920, 0, 1920, 1080, false),
    ];

    assert!(validate_extended_layout(&entries).is_ok());
}

#[test]
fn layout_validation_rejects_empty_clone_missing_primary_overlap_and_gap() {
    assert!(validate_extended_layout(&[]).is_err());
    assert!(validate_extended_layout(&[
        display("source-a", 0, 0, 1920, 1080, true),
        display("source-a", 1920, 0, 1920, 1080, false),
    ])
    .is_err());
    assert!(validate_extended_layout(&[display("source-a", 4, 0, 1920, 1080, true)]).is_err());
    assert!(validate_extended_layout(&[
        display("source-a", 0, 0, 1920, 1080, true),
        display("source-b", 1000, 0, 1920, 1080, false),
    ])
    .is_err());
    assert!(validate_extended_layout(&[
        display("source-a", 0, 0, 1920, 1080, true),
        display("source-b", 2000, 0, 1920, 1080, false),
    ])
    .is_err());
}

#[test]
fn layout_validation_rejects_multiple_primary_displays() {
    let entries = vec![
        display("source-a", 0, 0, 1920, 1080, true),
        display("source-b", 1920, 0, 1920, 1080, true),
    ];

    assert!(matches!(
        validate_extended_layout(&entries),
        Err(LayoutValidationError::MultiplePrimaries)
    ));
}

#[test]
fn layout_validation_rejects_horizontal_and_vertical_endpoint_overflow() {
    let horizontal = vec![
        display("source-a", 0, 0, i32::MAX, 10, true),
        display("source-b", i32::MAX, 0, 1, 10, false),
    ];
    let vertical = vec![
        display("source-a", 0, 0, 10, i32::MAX, true),
        display("source-b", 0, i32::MAX, 10, 1, false),
    ];

    assert!(matches!(
        validate_extended_layout(&horizontal),
        Err(LayoutValidationError::InvalidBounds { .. })
    ));
    assert!(matches!(
        validate_extended_layout(&vertical),
        Err(LayoutValidationError::InvalidBounds { .. })
    ));
}

#[test]
fn layout_settings_experimental_dpi_restore_defaults_false() {
    assert!(!Settings::default().experimental_dpi_restore);
    let mut json = serde_json::to_value(Settings::default()).unwrap();
    json.as_object_mut()
        .unwrap()
        .remove("experimental_dpi_restore");
    let settings: Settings = serde_json::from_value(json).unwrap();
    assert!(!settings.experimental_dpi_restore);
}

#[test]
fn layout_profile_uses_port_independent_saved_display_schema() {
    let profile = LayoutProfile {
        id: "home".into(),
        name: "Home desk".into(),
        scope: ProfileScope::DisplaysOnly,
        captured_at: 123,
        display_snapshot: Some(DisplaySnapshot {
            entries: vec![display("transient-source", 0, 0, 1920, 1080, true)],
        }),
        window_snapshots: Vec::new(),
    };

    let json = serde_json::to_string(&profile).unwrap();
    assert!(json.contains("mode_width"));
    assert!(json.contains("orientation"));
    assert!(json.contains("refresh_rate_millihz"));
    assert!(json.contains("scaling"));
    assert!(!json.contains("capture_source_key"));
}
