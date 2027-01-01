use polterdesk::layout::matching::{match_monitors, MonitorMatchError};
use polterdesk::layout::model::MonitorFingerprint;

fn monitor(
    manufacturer: &str,
    product: u16,
    serial_text: &str,
    serial_number: u32,
    hash: &str,
    friendly_name: &str,
) -> MonitorFingerprint {
    MonitorFingerprint {
        edid_manufacturer: manufacturer.into(),
        edid_product: product,
        edid_serial_text: serial_text.into(),
        edid_serial_number: serial_number,
        edid_hash: hash.into(),
        friendly_name: friendly_name.into(),
    }
}

#[test]
fn layout_monitor_matching_uses_stable_tiers_in_order() {
    let saved = vec![
        monitor("ACM", 1, "  serial-a ", 0, "old-hash", "Desk"),
        monitor("ACM", 2, "", 42, "old-hash-2", "Side"),
        monitor("DEL", 3, "", 0, "hash-c", "Portrait"),
        monitor("SAM", 4, "", 0, "", "Unique"),
    ];
    let current = vec![
        monitor("SAM", 4, "", 0, "", "Unique"),
        monitor("DEL", 3, "", 0, "hash-c", "Changed"),
        monitor("ACM", 1, "SERIAL-A", 0, "new-hash", "Different"),
        monitor("ACM", 2, "", 42, "new-hash-2", "Different"),
    ];

    let mapping = match_monitors(&saved, &current).unwrap();
    assert_eq!(
        mapping
            .iter()
            .map(|entry| entry.current_index)
            .collect::<Vec<_>>(),
        vec![2, 3, 1, 0]
    );
}

#[test]
fn layout_monitor_matching_rejects_missing_extra_and_ambiguous_sets() {
    let a = monitor("ACM", 1, "one", 1, "hash-a", "A");
    let b = monitor("ACM", 2, "two", 2, "hash-b", "B");

    assert!(matches!(
        match_monitors(&[a.clone(), b.clone()], std::slice::from_ref(&a)),
        Err(MonitorMatchError::Missing { .. })
    ));
    assert!(matches!(
        match_monitors(std::slice::from_ref(&a), &[a.clone(), b.clone()]),
        Err(MonitorMatchError::Extra { .. })
    ));
    assert!(matches!(
        match_monitors(&[a.clone(), a.clone()], &[a.clone(), a]),
        Err(MonitorMatchError::Ambiguous { .. })
    ));
}

#[test]
fn layout_monitor_matching_never_overrules_conflicting_serial_numbers() {
    let saved_text = monitor("DEL", 1, "AAA", 0, "hash-a", "DELL U2720Q");
    let saved_number = monitor("DEL", 1, "", 7, "hash-a", "DELL U2720Q");
    for (saved, current) in [
        // Another unit of the same model.
        (
            &saved_text,
            monitor("DEL", 1, "BBB", 0, "hash-b", "DELL U2720Q"),
        ),
        (
            &saved_number,
            monitor("DEL", 1, "", 8, "hash-b", "DELL U2720Q"),
        ),
        // Many vendors put the same placeholder in the numeric serial of every unit.
        (
            &monitor("DEL", 1, "AAA", 0x0101_0101, "hash-a", "DELL U2720Q"),
            monitor("DEL", 1, "BBB", 0x0101_0101, "hash-b", "DELL U2720Q"),
        ),
    ] {
        assert!(
            matches!(
                match_monitors(std::slice::from_ref(saved), std::slice::from_ref(&current)),
                Err(MonitorMatchError::Missing { .. })
            ),
            "{saved:?} matched {current:?}"
        );
    }
}

#[test]
fn layout_monitor_matching_still_uses_the_name_when_a_serial_is_not_reported() {
    let saved = monitor("DEL", 1, "AAA", 7, "hash-a", "DELL U2720Q");
    let current = monitor("DEL", 1, "", 0, "hash-b", "DELL U2720Q");
    assert!(match_monitors(&[saved], &[current]).is_ok());
}
