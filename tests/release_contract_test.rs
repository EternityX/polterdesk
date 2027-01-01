use std::path::Path;

fn ignored_test_bodies(source: &str) -> Vec<(&str, &str)> {
    let mut bodies = Vec::new();
    let mut remaining = source;

    while let Some(ignore_offset) = remaining.find("\n#[ignore") {
        let ignored = &remaining[ignore_offset..];
        let function_offset = ignored
            .find("\nfn ")
            .expect("an ignored test must be followed by a function");
        let function = &ignored[function_offset + 4..];
        let name_end = function
            .find('(')
            .expect("an ignored test function must have parameters");
        let body_start = function
            .find('{')
            .expect("an ignored test function must have a body");
        let mut depth = 0usize;
        let mut body_end = None;
        for (offset, character) in function[body_start..].char_indices() {
            match character {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        body_end = Some(body_start + offset + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let body_end = body_end.expect("an ignored test function body must be balanced");
        bodies.push((&function[..name_end], &function[body_start..body_end]));
        remaining = &function[body_end..];
    }

    bodies
}

#[test]
fn build_resources_are_generated_outside_tracked_assets() {
    let build_script = include_str!("../build.rs");

    assert!(
        build_script.contains("var_os(\"OUT_DIR\")"),
        "build.rs must generate transient Windows resources under Cargo's OUT_DIR"
    );
    assert!(
        !build_script.contains("\"assets/app.rc\""),
        "build.rs must not rewrite a tracked app.rc with a worktree-specific path"
    );
    assert!(
        !Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/app.rc")
            .exists(),
        "assets/app.rc must not be tracked because its icon path is build-directory-specific"
    );
}

#[test]
fn ci_runs_the_pure_unit_test_aggregator_and_the_library_tests() {
    let workflow = include_str!("../.github/workflows/ci.yml");

    assert!(
        workflow.contains("run: cargo test --test unit"),
        "CI must run the integration-test target that aggregates the pure unit suite"
    );
    assert!(
        workflow.contains("run: cargo test --lib"),
        "tests/unit.rs does not include the tests inside the library, such as the mouse hook's"
    );
}

#[test]
fn documented_msrv_is_declared_and_enforced_by_ci() {
    let manifest = include_str!("../Cargo.toml");
    let readme = include_str!("../README.md");
    let workflow = include_str!("../.github/workflows/ci.yml");

    assert!(
        manifest.contains("rust-version = \"1.88\""),
        "Cargo.toml must declare the supported Rust 1.88 floor"
    );
    assert!(
        readme.contains("Rust stable (>= 1.88)"),
        "README must state the same Rust floor as Cargo.toml"
    );
    assert!(
        workflow.contains("dtolnay/rust-toolchain@1.88.0")
            && workflow.contains("cargo check --locked"),
        "CI must compile the locked graph with the documented minimum toolchain"
    );
}

#[test]
fn ignored_tests_cannot_reach_live_restore_entry_points() {
    const FORBIDDEN: &[&str] = &[
        ".restore(",
        "DisplayBackend::restore",
        "WindowBackend::restore",
        "WindowsDisplayBackend::restore",
        "WindowsWindowBackend::restore",
        "restore_display_topology(",
        "restore_window_snapshots(",
        "apply_and_save(",
        "SetDisplayConfig",
        "SetWindowPlacement",
    ];
    let test_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut ignored_count = 0;

    for entry in std::fs::read_dir(test_dir).expect("tests directory must be readable") {
        let path = entry.expect("test entry must be readable").path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("rs")
            || path.file_name().and_then(|name| name.to_str()) == Some("release_contract_test.rs")
        {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("Rust test source must be readable");
        for (name, body) in ignored_test_bodies(&source) {
            ignored_count += 1;
            for forbidden in FORBIDDEN {
                assert!(
                    !body.contains(forbidden),
                    "ignored test {}::{name} reaches forbidden live mutation entry point {forbidden}",
                    path.display()
                );
            }
        }
    }

    assert_eq!(
        ignored_count, 12,
        "the complete ignored-test set was audited"
    );
}

#[test]
fn layouts_status_precedes_controls_and_only_profile_rows_scroll() {
    let layouts = include_str!("../src/ui/layouts_tab.rs");
    let settings = include_str!("../src/ui/settings_window.rs");
    let status = layouts.find("layout-operation-status").unwrap();
    let heading = layouts.find("new-layout-profile").unwrap();
    let list = layouts.find("saved-layouts-list").unwrap();

    assert!(status < heading && heading < list);
    let list_region = &layouts[list..];
    assert!(
        list_region.contains("overflow_y_scroll()") && list_region.contains("Scrollbar::vertical")
    );
    assert!(settings.contains("SettingsTab::Layouts"));
    assert!(settings.contains("overflow_hidden"));
}
