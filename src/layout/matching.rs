use super::model::MonitorFingerprint;
use std::collections::HashSet;
use std::fmt;

/// One stable saved-to-current monitor assignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorMatch {
    pub saved_index: usize,
    pub current_index: usize,
}

/// A monitor set cannot be restored safely without guessing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorMatchError {
    Missing {
        saved_indices: Vec<usize>,
    },
    Extra {
        current_indices: Vec<usize>,
    },
    Ambiguous {
        saved_indices: Vec<usize>,
        current_indices: Vec<usize>,
    },
}

impl fmt::Display for MonitorMatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { .. } => write!(formatter, "saved monitor is missing"),
            Self::Extra { .. } => {
                write!(formatter, "current monitor set contains an extra monitor")
            }
            Self::Ambiguous { .. } => write!(formatter, "monitor identity is ambiguous"),
        }
    }
}

impl std::error::Error for MonitorMatchError {}

/// Maps saved monitor fingerprints to current monitors using only stable EDID evidence.
pub fn match_monitors(
    saved: &[MonitorFingerprint],
    current: &[MonitorFingerprint],
) -> Result<Vec<MonitorMatch>, MonitorMatchError> {
    let mut matches = Vec::with_capacity(saved.len());
    let mut unmatched_saved: HashSet<usize> = (0..saved.len()).collect();
    let mut unmatched_current: HashSet<usize> = (0..current.len()).collect();

    for tier in [
        MatchTier::SerialText,
        MatchTier::NumericSerial,
        MatchTier::EdidHash,
        MatchTier::DiagnosticName,
    ] {
        apply_tier(
            tier,
            saved,
            current,
            &mut unmatched_saved,
            &mut unmatched_current,
            &mut matches,
        )?;
    }

    if !unmatched_saved.is_empty() {
        return Err(MonitorMatchError::Missing {
            saved_indices: ordered(&unmatched_saved),
        });
    }
    if !unmatched_current.is_empty() {
        return Err(MonitorMatchError::Extra {
            current_indices: ordered(&unmatched_current),
        });
    }

    matches.sort_by_key(|entry| entry.saved_index);
    Ok(matches)
}

#[derive(Clone, Copy)]
enum MatchTier {
    SerialText,
    NumericSerial,
    EdidHash,
    DiagnosticName,
}

fn apply_tier(
    tier: MatchTier,
    saved: &[MonitorFingerprint],
    current: &[MonitorFingerprint],
    unmatched_saved: &mut HashSet<usize>,
    unmatched_current: &mut HashSet<usize>,
    matches: &mut Vec<MonitorMatch>,
) -> Result<(), MonitorMatchError> {
    let saved_indices = ordered(unmatched_saved);
    let current_indices = ordered(unmatched_current);
    let mut candidates = Vec::new();

    for saved_index in saved_indices {
        let matching_current: Vec<_> = current_indices
            .iter()
            .copied()
            .filter(|current_index| {
                fingerprints_match(tier, &saved[saved_index], &current[*current_index])
            })
            .collect();
        if matching_current.len() > 1 {
            return Err(MonitorMatchError::Ambiguous {
                saved_indices: vec![saved_index],
                current_indices: matching_current,
            });
        }
        if let Some(current_index) = matching_current.first() {
            candidates.push((saved_index, *current_index));
        }
    }

    for current_index in &current_indices {
        let matching_saved: Vec<_> = candidates
            .iter()
            .filter_map(|(saved_index, candidate_current)| {
                (*candidate_current == *current_index).then_some(*saved_index)
            })
            .collect();
        if matching_saved.len() > 1 {
            return Err(MonitorMatchError::Ambiguous {
                saved_indices: matching_saved,
                current_indices: vec![*current_index],
            });
        }
    }

    for (saved_index, current_index) in candidates {
        unmatched_saved.remove(&saved_index);
        unmatched_current.remove(&current_index);
        matches.push(MonitorMatch {
            saved_index,
            current_index,
        });
    }
    Ok(())
}

fn fingerprints_match(
    tier: MatchTier,
    saved: &MonitorFingerprint,
    current: &MonitorFingerprint,
) -> bool {
    match tier {
        MatchTier::SerialText => {
            let saved_serial = normalize(&saved.edid_serial_text);
            !saved_serial.is_empty()
                && manufacturer_matches(saved, current)
                && saved_serial == normalize(&current.edid_serial_text)
        }
        MatchTier::NumericSerial => {
            saved.edid_serial_number != 0
                && !serials_conflict(saved, current)
                && manufacturer_matches(saved, current)
                && saved.edid_serial_number == current.edid_serial_number
        }
        MatchTier::EdidHash => {
            !saved.edid_hash.is_empty() && saved.edid_hash.eq_ignore_ascii_case(&current.edid_hash)
        }
        MatchTier::DiagnosticName => {
            !serials_conflict(saved, current)
                && manufacturer_matches(saved, current)
                && saved.edid_product == current.edid_product
                && !normalize(&saved.friendly_name).is_empty()
                && normalize(&saved.friendly_name) == normalize(&current.friendly_name)
        }
    }
}

/// Whether both monitors report a serial number and the numbers differ, which makes them different
/// monitors however alike they are otherwise. The text is the more reliable one: many vendors put
/// the same placeholder in the numeric field of every unit.
pub(super) fn serials_conflict(saved: &MonitorFingerprint, current: &MonitorFingerprint) -> bool {
    let saved_text = normalize(&saved.edid_serial_text);
    let current_text = normalize(&current.edid_serial_text);
    if !saved_text.is_empty() && !current_text.is_empty() {
        return saved_text != current_text;
    }
    saved.edid_serial_number != 0
        && current.edid_serial_number != 0
        && saved.edid_serial_number != current.edid_serial_number
}

fn manufacturer_matches(saved: &MonitorFingerprint, current: &MonitorFingerprint) -> bool {
    !normalize(&saved.edid_manufacturer).is_empty()
        && normalize(&saved.edid_manufacturer) == normalize(&current.edid_manufacturer)
}

fn normalize(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_whitespace())
        .flat_map(char::to_uppercase)
        .collect()
}

fn ordered(indices: &HashSet<usize>) -> Vec<usize> {
    let mut ordered: Vec<_> = indices.iter().copied().collect();
    ordered.sort_unstable();
    ordered
}
