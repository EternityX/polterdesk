use polterdesk::layout::dpi::{
    capture_dpi_relative_step, restore_saved_dpi_step, validate_dpi_relative_step, DpiBackend,
    DpiScaleRange, DPI_GET_PACKET_SIZE, DPI_SET_PACKET_SIZE,
};
use polterdesk::layout::{DpiOutcome, MonitorFingerprint};

#[test]
fn dpi_packets_have_expected_windows_abi_sizes() {
    assert_eq!(DPI_GET_PACKET_SIZE, 32);
    assert_eq!(DPI_SET_PACKET_SIZE, 24);
}

#[test]
fn dpi_saved_step_must_be_within_reported_relative_bounds() {
    let range = DpiScaleRange {
        minimum: -2,
        current: 0,
        maximum: 3,
    };

    assert_eq!(validate_dpi_relative_step(range, -2), Ok(()));
    assert_eq!(validate_dpi_relative_step(range, 3), Ok(()));
    assert!(validate_dpi_relative_step(range, -3).is_err());
    assert!(validate_dpi_relative_step(range, 4).is_err());
    assert!(validate_dpi_relative_step(
        DpiScaleRange {
            minimum: 2,
            current: 0,
            maximum: -1,
        },
        0
    )
    .is_err());
}

struct FakeDpi {
    range: Result<DpiScaleRange, String>,
    set_result: Result<(), String>,
    set_steps: Vec<i32>,
}

impl DpiBackend for FakeDpi {
    type DisplayId = u32;

    fn query_range(&mut self, _display: &Self::DisplayId) -> Result<DpiScaleRange, String> {
        self.range.clone()
    }

    fn set_relative_step(&mut self, _display: &Self::DisplayId, step: i32) -> Result<(), String> {
        self.set_steps.push(step);
        self.set_result.clone()
    }
}

#[test]
fn dpi_restore_sets_only_supported_saved_step_and_is_warning_only() {
    let monitor = MonitorFingerprint::default();
    let mut supported = FakeDpi {
        range: Ok(DpiScaleRange {
            minimum: -1,
            current: 0,
            maximum: 2,
        }),
        set_result: Ok(()),
        set_steps: Vec::new(),
    };
    let (outcome, warnings) = restore_saved_dpi_step(&mut supported, &7, &monitor, 2);
    assert_eq!(outcome, DpiOutcome::Applied);
    assert!(warnings.is_empty());
    assert_eq!(supported.set_steps, vec![2]);

    let mut unsupported = FakeDpi {
        range: Ok(DpiScaleRange {
            minimum: -1,
            current: 0,
            maximum: 2,
        }),
        set_result: Ok(()),
        set_steps: Vec::new(),
    };
    let (outcome, warnings) = restore_saved_dpi_step(&mut unsupported, &7, &monitor, 3);
    assert!(matches!(outcome, DpiOutcome::Failed(_)));
    assert_eq!(unsupported.set_steps, Vec::<i32>::new());
    assert_eq!(warnings.len(), 1);
}

#[test]
fn dpi_capture_query_error_or_malformed_range_preserves_topology_with_warning() {
    let monitor = MonitorFingerprint {
        friendly_name: "Panel".into(),
        ..Default::default()
    };
    let mut query_error = FakeDpi {
        range: Err("packet unsupported".into()),
        set_result: Ok(()),
        set_steps: Vec::new(),
    };
    let (step, warning) = capture_dpi_relative_step(&mut query_error, &7, &monitor);
    assert_eq!(step, None);
    assert!(warning.unwrap().contains("packet unsupported"));

    let mut malformed = FakeDpi {
        range: Ok(DpiScaleRange {
            minimum: 2,
            current: 0,
            maximum: -1,
        }),
        set_result: Ok(()),
        set_steps: Vec::new(),
    };
    let (step, warning) = capture_dpi_relative_step(&mut malformed, &7, &monitor);
    assert_eq!(step, None);
    assert!(warning.unwrap().contains("invalid DPI range"));
}

#[test]
fn dpi_restore_covers_query_setter_and_already_current_branches() {
    let monitor = MonitorFingerprint::default();
    let mut query_error = FakeDpi {
        range: Err("query rejected".into()),
        set_result: Ok(()),
        set_steps: Vec::new(),
    };
    let (outcome, warnings) = restore_saved_dpi_step(&mut query_error, &7, &monitor, 1);
    assert!(matches!(outcome, DpiOutcome::Failed(_)));
    assert_eq!(warnings.len(), 1);

    let mut setter_error = FakeDpi {
        range: Ok(DpiScaleRange {
            minimum: -1,
            current: 0,
            maximum: 2,
        }),
        set_result: Err("set rejected".into()),
        set_steps: Vec::new(),
    };
    let (outcome, warnings) = restore_saved_dpi_step(&mut setter_error, &7, &monitor, 1);
    assert!(matches!(outcome, DpiOutcome::Failed(_)));
    assert_eq!(setter_error.set_steps, vec![1]);
    assert_eq!(warnings.len(), 1);

    let mut already_current = FakeDpi {
        range: Ok(DpiScaleRange {
            minimum: -1,
            current: 1,
            maximum: 2,
        }),
        set_result: Ok(()),
        set_steps: Vec::new(),
    };
    let (outcome, warnings) = restore_saved_dpi_step(&mut already_current, &7, &monitor, 1);
    assert_eq!(outcome, DpiOutcome::Applied);
    assert!(warnings.is_empty());
    assert!(already_current.set_steps.is_empty());
}
