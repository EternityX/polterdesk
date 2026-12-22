use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::fmt;

/// Which parts of a profile should be captured and restored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileScope {
    #[default]
    DisplaysOnly,
    WindowsOnly,
    DisplaysAndWindows,
}

impl ProfileScope {
    pub fn includes_displays(self) -> bool {
        !matches!(self, Self::WindowsOnly)
    }

    pub fn includes_windows(self) -> bool {
        !matches!(self, Self::DisplaysOnly)
    }
}

/// Stable, EDID-backed monitor identity plus user-readable diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MonitorFingerprint {
    #[serde(default)]
    pub edid_manufacturer: String,
    #[serde(default)]
    pub edid_product: u16,
    #[serde(default)]
    pub edid_serial_text: String,
    #[serde(default)]
    pub edid_serial_number: u32,
    #[serde(default)]
    pub edid_hash: String,
    #[serde(default)]
    pub friendly_name: String,
}

/// A rectangle in physical desktop pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// One monitor's saved extended-desktop placement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayEntry {
    pub monitor: MonitorFingerprint,
    /// Capture-only source identity used to reject cloned source paths. It is deliberately
    /// omitted from profile JSON because CCD source identifiers are port-dependent.
    #[serde(default, skip_serializing, skip_deserializing)]
    pub capture_source_key: Option<String>,
    pub bounds: Rect,
    #[serde(default)]
    pub is_primary: bool,
    #[serde(default)]
    pub mode_width: u32,
    #[serde(default)]
    pub mode_height: u32,
    #[serde(default)]
    pub orientation: u32,
    #[serde(default)]
    pub refresh_rate_millihz: u32,
    #[serde(default)]
    pub scaling: i32,
    /// Undocumented CCD source-DPI relative step, captured only when explicitly enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi_relative_step: Option<i32>,
}

/// The captured display portion of a profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplaySnapshot {
    #[serde(default)]
    pub entries: Vec<DisplayEntry>,
}

/// Identity used to find an already-open window during restoration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowIdentity {
    /// Capture-time HWND. It is only a hint and is accepted during restore when the process
    /// identifier and process creation time still identify the same live process instance.
    #[serde(default)]
    pub hwnd_hint: u64,
    #[serde(default)]
    pub executable_path: String,
    #[serde(default)]
    pub class_name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub ordinal: u32,
    #[serde(default)]
    pub process_id: u32,
    #[serde(default)]
    pub process_creation_hint: u64,
}

/// The unrounded form of a window rectangle, valid only on a monitor with the same resolution and
/// scale. Converting through 96-DPI units can shift an edge by a pixel, which leaves a visible gap
/// between windows that were snapped side by side.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactPlacement {
    /// Physical pixels relative to the monitor's top-left corner.
    pub rect: Rect,
    pub monitor_width: i32,
    pub monitor_height: i32,
    pub monitor_dpi: u32,
}

/// A window rectangle relative to its target monitor, in 96-DPI units.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    #[serde(default)]
    pub show_state: u32,
    #[serde(default)]
    pub dpi: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact: Option<ExactPlacement>,
}

/// A captured eligible desktop window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSnapshot {
    pub identity: WindowIdentity,
    pub geometry: WindowGeometry,
    pub monitor: MonitorFingerprint,
}

/// A named display/window configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutProfile {
    pub id: String,
    pub name: String,
    pub scope: ProfileScope,
    #[serde(default)]
    pub captured_at: u64,
    #[serde(default)]
    pub display_snapshot: Option<DisplaySnapshot>,
    #[serde(default)]
    pub window_snapshots: Vec<WindowSnapshot>,
}

/// Compact data used for profile listings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSummary {
    pub id: String,
    pub name: String,
    pub scope: ProfileScope,
    pub display_count: usize,
    pub window_count: usize,
}

impl From<&LayoutProfile> for ProfileSummary {
    fn from(profile: &LayoutProfile) -> Self {
        Self {
            id: profile.id.clone(),
            name: profile.name.clone(),
            scope: profile.scope,
            display_count: profile
                .display_snapshot
                .as_ref()
                .map_or(0, |snapshot| snapshot.entries.len()),
            window_count: profile.window_snapshots.len(),
        }
    }
}

/// Result of attempting to restore display topology.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopologyOutcome {
    NotRequested,
    AlreadyMatching,
    Applied,
    RolledBack,
    Skipped(String),
    Failed(String),
}

/// Result of an optional experimental DPI restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DpiOutcome {
    NotRequested,
    Applied,
    Skipped(String),
    Failed(String),
}

/// Whether a display-topology apply may have reached the operating system.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopologyMutationProvenance {
    /// No apply call was made, so the previously observed topology remains trustworthy.
    #[default]
    ProvenUnchanged,
    /// An apply call was made; failure or rollback may have left the topology changed or unknown.
    AttemptedOrUnknown,
}

/// Explanation for a window that was deliberately not restored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedWindow {
    pub identity: WindowIdentity,
    pub reason: String,
}

/// Structured result returned by a layout restoration attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    pub topology: TopologyOutcome,
    #[serde(default)]
    pub topology_mutation: TopologyMutationProvenance,
    pub dpi: DpiOutcome,
    #[serde(default)]
    pub restored_windows: usize,
    #[serde(default)]
    pub skipped_windows: Vec<SkippedWindow>,
    /// Placements that may have been posted/applied but could not be verified safely.
    #[serde(default)]
    pub indeterminate_windows: Vec<SkippedWindow>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl Default for RestoreReport {
    fn default() -> Self {
        Self {
            topology: TopologyOutcome::NotRequested,
            topology_mutation: TopologyMutationProvenance::ProvenUnchanged,
            dpi: DpiOutcome::NotRequested,
            restored_windows: 0,
            skipped_windows: Vec::new(),
            indeterminate_windows: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

/// The reason an extended desktop cannot safely be restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutValidationError {
    Empty,
    InvalidBounds {
        source_id: String,
    },
    DuplicateSource {
        source_id: String,
    },
    MultiplePrimaries,
    MissingPrimaryAtOrigin,
    Overlap {
        first_source_id: String,
        second_source_id: String,
    },
    Disconnected {
        source_id: String,
    },
}

impl fmt::Display for LayoutValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(formatter, "display layout has no entries"),
            Self::InvalidBounds { source_id } => {
                write!(formatter, "display source {source_id} has invalid bounds")
            }
            Self::DuplicateSource { source_id } => {
                write!(formatter, "display source {source_id} is duplicated")
            }
            Self::MultiplePrimaries => {
                write!(formatter, "display layout has multiple primary displays")
            }
            Self::MissingPrimaryAtOrigin => {
                write!(formatter, "display layout has no primary display at (0, 0)")
            }
            Self::Overlap {
                first_source_id,
                second_source_id,
            } => write!(
                formatter,
                "display sources {first_source_id} and {second_source_id} overlap"
            ),
            Self::Disconnected { source_id } => {
                write!(formatter, "display source {source_id} is disconnected")
            }
        }
    }
}

impl std::error::Error for LayoutValidationError {}

/// Verifies that entries form a non-cloned, connected extended desktop.
pub fn validate_extended_layout(entries: &[DisplayEntry]) -> Result<(), LayoutValidationError> {
    if entries.is_empty() {
        return Err(LayoutValidationError::Empty);
    }

    let mut sources = HashSet::with_capacity(entries.len());
    for entry in entries {
        if entry.bounds.width <= 0
            || entry.bounds.height <= 0
            || entry.bounds.x.checked_add(entry.bounds.width).is_none()
            || entry.bounds.y.checked_add(entry.bounds.height).is_none()
        {
            return Err(LayoutValidationError::InvalidBounds {
                source_id: display_label(entry),
            });
        }
        if let Some(source_key) = &entry.capture_source_key {
            if !sources.insert(source_key.as_str()) {
                return Err(LayoutValidationError::DuplicateSource {
                    source_id: source_key.clone(),
                });
            }
        }
    }

    let mut primary_entries = entries.iter().filter(|entry| entry.is_primary);
    let Some(primary) = primary_entries.next() else {
        return Err(LayoutValidationError::MissingPrimaryAtOrigin);
    };
    if primary_entries.next().is_some() {
        return Err(LayoutValidationError::MultiplePrimaries);
    }
    if primary.bounds.x != 0 || primary.bounds.y != 0 {
        return Err(LayoutValidationError::MissingPrimaryAtOrigin);
    }

    for (index, entry) in entries.iter().enumerate() {
        for other in &entries[index + 1..] {
            if rectangles_overlap(entry.bounds, other.bounds) {
                return Err(LayoutValidationError::Overlap {
                    first_source_id: display_label(entry),
                    second_source_id: display_label(other),
                });
            }
        }
    }

    let mut visited = vec![false; entries.len()];
    let mut pending = VecDeque::from([0]);
    visited[0] = true;
    while let Some(index) = pending.pop_front() {
        for other_index in 0..entries.len() {
            if !visited[other_index]
                && rectangles_share_edge(entries[index].bounds, entries[other_index].bounds)
            {
                visited[other_index] = true;
                pending.push_back(other_index);
            }
        }
    }

    if let Some((index, _)) = visited.iter().enumerate().find(|(_, visited)| !**visited) {
        return Err(LayoutValidationError::Disconnected {
            source_id: display_label(&entries[index]),
        });
    }

    Ok(())
}

fn rectangles_overlap(first: Rect, second: Rect) -> bool {
    first.x < right(second)
        && second.x < right(first)
        && first.y < bottom(second)
        && second.y < bottom(first)
}

fn rectangles_share_edge(first: Rect, second: Rect) -> bool {
    let vertical_contact = (right(first) == second.x || right(second) == first.x)
        && first.y.max(second.y) < bottom(first).min(bottom(second));
    let horizontal_contact = (bottom(first) == second.y || bottom(second) == first.y)
        && first.x.max(second.x) < right(first).min(right(second));
    vertical_contact || horizontal_contact
}

fn right(rect: Rect) -> i32 {
    rect.x + rect.width
}

fn bottom(rect: Rect) -> i32 {
    rect.y + rect.height
}

fn display_label(entry: &DisplayEntry) -> String {
    entry
        .capture_source_key
        .clone()
        .filter(|key| !key.is_empty())
        .unwrap_or_else(|| entry.monitor.friendly_name.clone())
}
