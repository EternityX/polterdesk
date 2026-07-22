use std::path::Path;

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
fn ci_runs_the_pure_unit_test_aggregator() {
    let workflow = include_str!("../.github/workflows/ci.yml");

    assert!(
        workflow.contains("run: cargo test --test unit"),
        "CI must run the integration-test target that aggregates the pure unit suite"
    );
    assert!(
        !workflow.contains("run: cargo test --lib"),
        "cargo test --lib does not execute the project's tests/unit.rs aggregator"
    );
}
