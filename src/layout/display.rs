//! Safe display-topology planning and a thin Windows CCD backend.

use super::dpi::{capture_dpi_relative_step, restore_saved_dpi_step, WindowsDpiBackend};
use super::{
    match_monitors, validate_extended_layout, DisplayEntry, DisplaySnapshot, LayoutValidationError,
    MonitorFingerprint, MonitorMatchError, RestoreReport, TopologyMutationProvenance,
    TopologyOutcome,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::mem::size_of;
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_Interface_PropertyW, CM_Locate_DevNodeW, CM_Open_DevNode_Key,
    CM_LOCATE_DEVNODE_NORMAL, CM_REGISTRY_HARDWARE, CR_BUFFER_SMALL, CR_SUCCESS,
};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_0, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
    DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_PIXELFORMAT_32BPP, DISPLAYCONFIG_RATIONAL,
    DISPLAYCONFIG_ROTATION, DISPLAYCONFIG_SCALING, DISPLAYCONFIG_SOURCE_MODE,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS, QDC_VIRTUAL_MODE_AWARE,
    QDC_VIRTUAL_REFRESH_RATE_AWARE, QUERY_DISPLAY_CONFIG_FLAGS, SDC_ALLOW_CHANGES, SDC_APPLY,
    SDC_SAVE_TO_DATABASE, SDC_USE_SUPPLIED_DISPLAY_CONFIG, SDC_VALIDATE, SDC_VIRTUAL_MODE_AWARE,
    SDC_VIRTUAL_REFRESH_RATE_AWARE, SET_DISPLAY_CONFIG_FLAGS,
};
use windows::Win32::Devices::Properties::{DEVPKEY_Device_InstanceId, DEVPROP_TYPE_STRING};
use windows::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, ERROR_SUCCESS, LUID, POINTL,
};
use windows::Win32::Graphics::Gdi::{
    DISPLAYCONFIG_PATH_ACTIVE, DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, KEY_READ, REG_BINARY, REG_VALUE_TYPE,
};

/// Transient CCD path identity. These values are intentionally never serialized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PathIdentity {
    pub adapter_id: i64,
    pub source_id: u32,
    pub target_id: u32,
}

/// One currently possible source-to-target path for a physical monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentPath {
    pub identity: PathIdentity,
    pub available: bool,
    pub active: bool,
}

/// A physical monitor and the viable current CCD paths that could drive it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentMonitor {
    pub fingerprint: MonitorFingerprint,
    pub paths: Vec<CurrentPath>,
}

/// A saved display entry assigned to a current transient CCD path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SynthesizedPath {
    pub identity: PathIdentity,
    pub entry: DisplayEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshRational {
    pub numerator: u32,
    pub denominator: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayModePlan {
    pub source_width: u32,
    pub source_height: u32,
    pub rotation: u32,
    pub scaling: Option<i32>,
    pub path_refresh: Option<RefreshRational>,
    pub supplies_target_mode: bool,
}

pub fn plan_display_mode(entry: &DisplayEntry) -> Result<DisplayModePlan, DisplayError> {
    let source_width = positive_dimension(entry.mode_width, entry.bounds.width, "width")?;
    let source_height = positive_dimension(entry.mode_height, entry.bounds.height, "height")?;
    let rotation = if entry.orientation == 0 {
        1
    } else {
        entry.orientation
    };
    saved_rotation(rotation)?;
    let scaling = if entry.scaling == 0 {
        None
    } else {
        saved_scaling(entry.scaling)?;
        Some(entry.scaling)
    };
    let path_refresh = (entry.refresh_rate_millihz != 0).then(|| {
        let divisor = greatest_common_divisor(entry.refresh_rate_millihz, 1000);
        RefreshRational {
            numerator: entry.refresh_rate_millihz / divisor,
            denominator: 1000 / divisor,
        }
    });
    Ok(DisplayModePlan {
        source_width,
        source_height,
        rotation,
        scaling,
        path_refresh,
        supplies_target_mode: false,
    })
}

fn greatest_common_divisor(mut first: u32, mut second: u32) -> u32 {
    while second != 0 {
        (first, second) = (second, first % second);
    }
    first.max(1)
}

pub fn source_mode_index_from_raw(path_flags: u32, raw: u32) -> u32 {
    if path_flags & DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE != 0 {
        raw >> 16
    } else {
        raw
    }
}

pub fn source_mode_index_candidates(
    virtual_mode_aware: bool,
    path_flags: u32,
    raw: u32,
) -> [Option<u32>; 2] {
    let primary = source_mode_index_from_raw(path_flags, raw);
    if virtual_mode_aware
        && path_flags & DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE == 0
        && raw & 0xffff == u32::from(u16::MAX)
        && raw >> 16 != u32::from(u16::MAX)
    {
        // Some Windows 11 QDC_VIRTUAL_MODE_AWARE implementations have been observed returning
        // the packed form without setting the per-path support flag. Try the documented full-width
        // interpretation first, then only this unambiguous packed sentinel form.
        [Some(primary), Some(raw >> 16)]
    } else {
        [Some(primary), None]
    }
}

pub fn source_mode_index_raw(path_flags: u32, index: u32) -> Result<u32, DisplayError> {
    if path_flags & DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE != 0 {
        let index = u16::try_from(index)
            .map_err(|_| DisplayError::Platform("source mode index exceeds u16".into()))?;
        Ok(u32::from(u16::MAX) | (u32::from(index) << 16))
    } else {
        Ok(index)
    }
}

pub fn target_mode_index_raw(path_flags: u32, index: Option<u32>) -> Result<u32, DisplayError> {
    match (
        path_flags & DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE != 0,
        index,
    ) {
        (true, Some(index)) => {
            let index = u16::try_from(index)
                .map_err(|_| DisplayError::Platform("target mode index exceeds u16".into()))?;
            Ok(u32::from(u16::MAX) | (u32::from(index) << 16))
        }
        (false, Some(index)) => Ok(index),
        (_, None) => Ok(u32::MAX),
    }
}

pub fn read_path_source_mode_indices(
    virtual_mode_aware: bool,
    path: &DISPLAYCONFIG_PATH_INFO,
) -> [Option<u32>; 2] {
    // SAFETY: Reading either union view as the common u32 storage is valid.
    let raw = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
    source_mode_index_candidates(virtual_mode_aware, path.flags, raw)
}

pub fn set_path_mode_indices(
    path: &mut DISPLAYCONFIG_PATH_INFO,
    source_index: u32,
    target_index: Option<u32>,
) -> Result<(), DisplayError> {
    path.sourceInfo.Anonymous.modeInfoIdx = source_mode_index_raw(path.flags, source_index)?;
    path.targetInfo.Anonymous.modeInfoIdx = target_mode_index_raw(path.flags, target_index)?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayError {
    MonitorSet(MonitorMatchError),
    InvalidSavedLayout(LayoutValidationError),
    NoViablePath { saved_index: usize },
    NoUniqueSourceAssignment,
    AssignmentLimitExceeded { limit: usize },
    CloneTopology,
    MissingSourceMode { source_id: u32 },
    MissingEdid { monitor_device_path: String },
    Platform(String),
}

impl fmt::Display for DisplayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MonitorSet(error) => write!(formatter, "monitor set mismatch: {error}"),
            Self::InvalidSavedLayout(error) => write!(formatter, "invalid saved layout: {error}"),
            Self::NoViablePath { saved_index } => {
                write!(
                    formatter,
                    "saved monitor {saved_index} has no viable current path"
                )
            }
            Self::NoUniqueSourceAssignment => {
                write!(
                    formatter,
                    "current paths cannot provide one unique source per monitor"
                )
            }
            Self::AssignmentLimitExceeded { limit } => {
                write!(formatter, "display path assignment exceeded limit {limit}")
            }
            Self::CloneTopology => write!(formatter, "cloned display topology is unsupported"),
            Self::MissingSourceMode { source_id } => {
                write!(formatter, "active source {source_id} has no source mode")
            }
            Self::MissingEdid {
                monitor_device_path,
            } => write!(
                formatter,
                "monitor {monitor_device_path} has no readable EDID identity"
            ),
            Self::Platform(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for DisplayError {}

impl From<MonitorMatchError> for DisplayError {
    fn from(error: MonitorMatchError) -> Self {
        Self::MonitorSet(error)
    }
}

impl From<LayoutValidationError> for DisplayError {
    fn from(error: LayoutValidationError) -> Self {
        Self::InvalidSavedLayout(error)
    }
}

/// Assign each saved physical monitor to a currently viable path, without using saved port IDs.
pub fn synthesize_display_paths(
    saved: &DisplaySnapshot,
    current: &[CurrentMonitor],
) -> Result<Vec<SynthesizedPath>, DisplayError> {
    synthesize_display_path_candidates(saved, current)?
        .into_iter()
        .next()
        .ok_or(DisplayError::NoUniqueSourceAssignment)
}

const MAX_PATH_ASSIGNMENTS: usize = 256;

pub fn synthesize_display_path_candidates(
    saved: &DisplaySnapshot,
    current: &[CurrentMonitor],
) -> Result<Vec<Vec<SynthesizedPath>>, DisplayError> {
    validate_extended_layout(&saved.entries)?;
    let saved_fingerprints: Vec<_> = saved
        .entries
        .iter()
        .map(|entry| entry.monitor.clone())
        .collect();
    let current_fingerprints: Vec<_> = current
        .iter()
        .map(|monitor| monitor.fingerprint.clone())
        .collect();
    let matches = match_monitors(&saved_fingerprints, &current_fingerprints)?;

    let mut candidates = Vec::with_capacity(matches.len());
    for assignment in matches {
        let mut paths: Vec<_> = current[assignment.current_index]
            .paths
            .iter()
            .filter(|path| path.available)
            .cloned()
            .collect();
        paths.sort_by_key(|path| (!path.active, path.identity));
        if paths.is_empty() {
            return Err(DisplayError::NoViablePath {
                saved_index: assignment.saved_index,
            });
        }
        candidates.push((assignment.saved_index, paths));
    }
    candidates.sort_by_key(|(saved_index, _)| *saved_index);

    let mut selected = vec![None; saved.entries.len()];
    let mut used_sources = HashSet::new();
    let mut assignments = Vec::new();
    enumerate_unique_paths(
        0,
        &candidates,
        &mut used_sources,
        &mut selected,
        &mut assignments,
    )?;
    if assignments.is_empty() {
        return Err(DisplayError::NoUniqueSourceAssignment);
    }
    Ok(assignments
        .into_iter()
        .map(|selected| {
            selected
                .into_iter()
                .enumerate()
                .map(|(saved_index, identity)| SynthesizedPath {
                    identity: identity.expect("enumerated assignment is complete"),
                    entry: saved.entries[saved_index].clone(),
                })
                .collect()
        })
        .collect())
}

fn enumerate_unique_paths(
    candidate_index: usize,
    candidates: &[(usize, Vec<CurrentPath>)],
    used_sources: &mut HashSet<(i64, u32)>,
    selected: &mut [Option<PathIdentity>],
    assignments: &mut Vec<Vec<Option<PathIdentity>>>,
) -> Result<(), DisplayError> {
    let Some((saved_index, paths)) = candidates.get(candidate_index) else {
        if assignments.len() == MAX_PATH_ASSIGNMENTS {
            return Err(DisplayError::AssignmentLimitExceeded {
                limit: MAX_PATH_ASSIGNMENTS,
            });
        }
        assignments.push(selected.to_vec());
        return Ok(());
    };

    for path in paths {
        let source = (path.identity.adapter_id, path.identity.source_id);
        if !used_sources.insert(source) {
            continue;
        }
        selected[*saved_index] = Some(path.identity);
        enumerate_unique_paths(
            candidate_index + 1,
            candidates,
            used_sources,
            selected,
            assignments,
        )?;
        selected[*saved_index] = None;
        used_sources.remove(&source);
    }
    Ok(())
}

/// Compare port-independent canonical topology, tolerating current path order and IDs.
pub fn canonical_layout_matches(saved: &DisplaySnapshot, current: &DisplaySnapshot) -> bool {
    if validate_extended_layout(&saved.entries).is_err()
        || validate_extended_layout(&current.entries).is_err()
    {
        return false;
    }
    let saved_fingerprints: Vec<_> = saved
        .entries
        .iter()
        .map(|entry| entry.monitor.clone())
        .collect();
    let current_fingerprints: Vec<_> = current
        .entries
        .iter()
        .map(|entry| entry.monitor.clone())
        .collect();
    let Ok(matches) = match_monitors(&saved_fingerprints, &current_fingerprints) else {
        return false;
    };

    matches.into_iter().all(|assignment| {
        topology_fields_match(
            &saved.entries[assignment.saved_index],
            &current.entries[assignment.current_index],
        )
    })
}

fn topology_fields_match(saved: &DisplayEntry, current: &DisplayEntry) -> bool {
    let saved_width = if saved.mode_width == 0 {
        u32::try_from(saved.bounds.width).ok()
    } else {
        Some(saved.mode_width)
    };
    let saved_height = if saved.mode_height == 0 {
        u32::try_from(saved.bounds.height).ok()
    } else {
        Some(saved.mode_height)
    };
    let saved_rotation = if saved.orientation == 0 {
        1
    } else {
        saved.orientation
    };
    let current_rotation = if current.orientation == 0 {
        1
    } else {
        current.orientation
    };
    saved.bounds == current.bounds
        && saved.is_primary == current.is_primary
        && saved_width == Some(current.mode_width)
        && saved_height == Some(current.mode_height)
        && saved_rotation == current_rotation
        && (saved.refresh_rate_millihz == 0
            || saved.refresh_rate_millihz == current.refresh_rate_millihz)
        && (saved.scaling == 0 || saved.scaling == current.scaling)
}

/// Raw rollback data plus its port-independent canonical representation.
#[derive(Debug, Clone)]
pub struct RollbackTopology<T> {
    pub raw: T,
    pub canonical: DisplaySnapshot,
}

/// Injectable low-level operations used by the safe restore orchestrator.
pub trait DisplayConfigIo {
    type RawTopology;

    fn capture_rollback_topology(
        &mut self,
    ) -> Result<RollbackTopology<Self::RawTopology>, DisplayError>;
    fn query_all_current_monitors(&mut self) -> Result<Vec<CurrentMonitor>, DisplayError>;
    fn validate(&mut self, paths: &[SynthesizedPath]) -> Result<(), DisplayError>;
    fn apply_and_save(&mut self, paths: &[SynthesizedPath]) -> Result<(), DisplayError>;
    fn capture_canonical_active(&mut self) -> Result<DisplaySnapshot, DisplayError>;
    fn rollback(&mut self, topology: &Self::RawTopology) -> Result<(), DisplayError>;
}

/// Validate, apply, verify, and roll back a saved topology through an injectable backend.
pub fn restore_display_topology<B: DisplayConfigIo>(
    backend: &mut B,
    saved: &DisplaySnapshot,
) -> RestoreReport {
    let mut report = RestoreReport::default();
    let rollback = match backend.capture_rollback_topology() {
        Ok(topology) => topology,
        Err(error) => {
            report.topology =
                TopologyOutcome::Failed(format!("could not capture rollback topology: {error}"));
            return report;
        }
    };

    if canonical_layout_matches(saved, &rollback.canonical) {
        report.topology = TopologyOutcome::AlreadyMatching;
        return report;
    }

    let current = match backend.query_all_current_monitors() {
        Ok(monitors) => monitors,
        Err(error) => {
            report.topology = TopologyOutcome::Skipped(error.to_string());
            return report;
        }
    };
    let candidates = match synthesize_display_path_candidates(saved, &current) {
        Ok(candidates) => candidates,
        Err(error) => {
            report.topology = TopologyOutcome::Skipped(error.to_string());
            return report;
        }
    };
    let mut validation_errors = Vec::new();
    let mut validated = None;
    for candidate in candidates {
        match backend.validate(&candidate) {
            Ok(()) => {
                validated = Some(candidate);
                break;
            }
            Err(error) => validation_errors.push(error.to_string()),
        }
    }
    let Some(paths) = validated else {
        report.topology = TopologyOutcome::Failed(format!(
            "all {} display path candidates failed validation: {}",
            validation_errors.len(),
            validation_errors.join("; ")
        ));
        return report;
    };
    report.topology_mutation = TopologyMutationProvenance::AttemptedOrUnknown;
    if let Err(error) = backend.apply_and_save(&paths) {
        report.topology = TopologyOutcome::Failed(format!("display apply failed: {error}"));
        return report;
    }

    let mismatch = match backend.capture_canonical_active() {
        Ok(actual) if canonical_layout_matches(saved, &actual) => {
            report.topology = TopologyOutcome::Applied;
            return report;
        }
        Ok(_) => "verification mismatch after display apply".to_string(),
        Err(error) => format!("display verification failed after apply: {error}"),
    };
    report.warnings.push(mismatch.clone());
    match backend.rollback(&rollback.raw) {
        Ok(()) => match backend.capture_canonical_active() {
            Ok(actual) if canonical_layout_matches(&rollback.canonical, &actual) => {
                report.topology = TopologyOutcome::RolledBack
            }
            Ok(_) => {
                report.topology =
                    TopologyOutcome::Failed(format!("{mismatch}; rollback verification mismatch"))
            }
            Err(error) => {
                report.topology = TopologyOutcome::Failed(format!(
                    "{mismatch}; rollback verification query failed: {error}"
                ))
            }
        },
        Err(error) => {
            report.topology =
                TopologyOutcome::Failed(format!("{mismatch}; rollback failed: {error}"))
        }
    }
    report
}

/// Public backend used by the layout service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayCapture {
    pub snapshot: DisplaySnapshot,
    pub warnings: Vec<String>,
}

pub trait DisplayBackend {
    fn capture(&mut self, experimental_dpi: bool) -> Result<DisplayCapture, DisplayError>;
    fn current_monitors(&mut self) -> Result<Vec<MonitorFingerprint>, DisplayError>;
    fn restore(&mut self, saved: &DisplaySnapshot, experimental_dpi: bool) -> RestoreReport;
}

/// Windows CCD implementation.
#[derive(Default)]
pub struct WindowsDisplayBackend {
    ccd: WindowsCcd,
}

impl WindowsDisplayBackend {
    pub fn new() -> Self {
        Self::default()
    }
}

impl DisplayBackend for WindowsDisplayBackend {
    fn capture(&mut self, experimental_dpi: bool) -> Result<DisplayCapture, DisplayError> {
        self.ccd.capture_active_snapshot(experimental_dpi)
    }

    fn current_monitors(&mut self) -> Result<Vec<MonitorFingerprint>, DisplayError> {
        Ok(self
            .ccd
            .query_all_current_monitors()?
            .into_iter()
            .map(|monitor| monitor.fingerprint)
            .collect())
    }

    fn restore(&mut self, saved: &DisplaySnapshot, experimental_dpi: bool) -> RestoreReport {
        let mut report = restore_display_topology(&mut self.ccd, saved);
        if experimental_dpi
            && matches!(
                report.topology,
                TopologyOutcome::Applied | TopologyOutcome::AlreadyMatching
            )
        {
            self.ccd.restore_dpi(saved, &mut report);
        }
        report
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct CcdAwareness {
    virtual_mode: bool,
    virtual_refresh: bool,
}

#[derive(Clone)]
struct CcdTopology {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
    awareness: CcdAwareness,
}

struct SuppliedConfig {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
    awareness: CcdAwareness,
    allow_changes: bool,
}

#[derive(Default)]
struct WindowsCcd {
    last_all: Option<CcdTopology>,
    supplied: Option<SuppliedConfig>,
}

impl WindowsCcd {
    fn capture_active_snapshot(
        &mut self,
        experimental_dpi: bool,
    ) -> Result<DisplayCapture, DisplayError> {
        let topology = query_ccd_topology(QDC_ONLY_ACTIVE_PATHS)?;
        topology_to_capture(&topology, experimental_dpi)
    }

    fn build_supplied_config(
        &self,
        assignments: &[SynthesizedPath],
    ) -> Result<SuppliedConfig, DisplayError> {
        let topology = self
            .last_all
            .as_ref()
            .ok_or_else(|| DisplayError::Platform("all-path query was not retained".into()))?;
        let mut paths = Vec::with_capacity(assignments.len());
        let mut modes = Vec::with_capacity(assignments.len());

        for assignment in assignments {
            let mut path = topology
                .paths
                .iter()
                .find(|path| path_identity(path) == assignment.identity)
                .copied()
                .ok_or_else(|| {
                    DisplayError::Platform(format!(
                        "current CCD path {:?} disappeared before validation",
                        assignment.identity
                    ))
                })?;

            let plan = plan_display_mode(&assignment.entry)?;
            let source_index = u32::try_from(modes.len())
                .map_err(|_| DisplayError::Platform("too many CCD modes".into()))?;
            modes.push(DISPLAYCONFIG_MODE_INFO {
                infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
                id: path.sourceInfo.id,
                adapterId: path.sourceInfo.adapterId,
                Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
                    sourceMode: DISPLAYCONFIG_SOURCE_MODE {
                        width: plan.source_width,
                        height: plan.source_height,
                        pixelFormat: source_pixel_format(topology, &path),
                        position: POINTL {
                            x: assignment.entry.bounds.x,
                            y: assignment.entry.bounds.y,
                        },
                    },
                },
            });

            set_path_mode_indices(&mut path, source_index, None)?;
            path.flags |= DISPLAYCONFIG_PATH_ACTIVE;
            path.targetInfo.targetAvailable = true.into();
            path.targetInfo.rotation = DISPLAYCONFIG_ROTATION(plan.rotation as i32);
            if let Some(scaling) = plan.scaling {
                path.targetInfo.scaling = DISPLAYCONFIG_SCALING(scaling);
            }
            if let Some(refresh) = plan.path_refresh {
                path.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
                    Numerator: refresh.numerator,
                    Denominator: refresh.denominator,
                };
            }
            paths.push(path);
        }

        Ok(SuppliedConfig {
            paths,
            modes,
            awareness: topology.awareness,
            allow_changes: true,
        })
    }

    fn restore_dpi(&mut self, saved: &DisplaySnapshot, report: &mut RestoreReport) {
        let current = match self.query_all_current_monitors() {
            Ok(monitors) => monitors,
            Err(error) => {
                let warning = format!("experimental DPI restore was skipped: {error}");
                report.dpi = super::DpiOutcome::Failed(error.to_string());
                report.warnings.push(warning);
                return;
            }
        };
        let assignments = match synthesize_display_paths(saved, &current) {
            Ok(assignments) => assignments,
            Err(error) => {
                let warning = format!("experimental DPI restore was skipped: {error}");
                report.dpi = super::DpiOutcome::Failed(error.to_string());
                report.warnings.push(warning);
                return;
            }
        };

        let mut dpi = WindowsDpiBackend;
        let mut failures = Vec::new();
        let mut attempted = 0usize;
        for assignment in assignments {
            let Some(saved_step) = assignment.entry.dpi_relative_step else {
                continue;
            };
            attempted += 1;
            let (outcome, warnings) = restore_saved_dpi_step(
                &mut dpi,
                &assignment.identity,
                &assignment.entry.monitor,
                saved_step,
            );
            report.warnings.extend(warnings);
            if let super::DpiOutcome::Failed(error) = outcome {
                failures.push(error);
            }
        }
        report.dpi = if attempted == 0 {
            super::DpiOutcome::Skipped("profile has no saved experimental DPI steps".into())
        } else if failures.is_empty() {
            super::DpiOutcome::Applied
        } else {
            super::DpiOutcome::Failed(failures.join("; "))
        };
    }
}

impl DisplayConfigIo for WindowsCcd {
    type RawTopology = CcdTopology;

    fn capture_rollback_topology(
        &mut self,
    ) -> Result<RollbackTopology<Self::RawTopology>, DisplayError> {
        let raw = query_ccd_topology(QDC_ONLY_ACTIVE_PATHS)?;
        let canonical = topology_to_capture(&raw, false)?.snapshot;
        Ok(RollbackTopology { raw, canonical })
    }

    fn query_all_current_monitors(&mut self) -> Result<Vec<CurrentMonitor>, DisplayError> {
        let topology = query_ccd_topology(QDC_ALL_PATHS)?;
        let mut monitors = BTreeMap::<String, CurrentMonitor>::new();
        for path in &topology.paths {
            if !path.targetInfo.targetAvailable.as_bool() {
                continue;
            }
            let target = target_device_name(path)?;
            let device_path = utf16_string(&target.monitorDevicePath);
            if device_path.is_empty() {
                continue;
            }
            let fingerprint = fingerprint_from_target(&target)?;
            let monitor = monitors
                .entry(device_path)
                .or_insert_with(|| CurrentMonitor {
                    fingerprint,
                    paths: Vec::new(),
                });
            let current_path = CurrentPath {
                identity: path_identity(path),
                available: true,
                active: path.flags & DISPLAYCONFIG_PATH_ACTIVE != 0,
            };
            if !monitor
                .paths
                .iter()
                .any(|candidate| candidate.identity == current_path.identity)
            {
                monitor.paths.push(current_path);
            }
        }
        let current = monitors.into_values().collect();
        self.last_all = Some(topology);
        Ok(current)
    }

    fn validate(&mut self, paths: &[SynthesizedPath]) -> Result<(), DisplayError> {
        let supplied = self.build_supplied_config(paths)?;
        set_ccd_config(&supplied, false)?;
        self.supplied = Some(supplied);
        Ok(())
    }

    fn apply_and_save(&mut self, _paths: &[SynthesizedPath]) -> Result<(), DisplayError> {
        let supplied = self
            .supplied
            .as_ref()
            .ok_or_else(|| DisplayError::Platform("display config was not validated".into()))?;
        set_ccd_config(supplied, true)
    }

    fn capture_canonical_active(&mut self) -> Result<DisplaySnapshot, DisplayError> {
        Ok(self.capture_active_snapshot(false)?.snapshot)
    }

    fn rollback(&mut self, topology: &Self::RawTopology) -> Result<(), DisplayError> {
        set_raw_ccd_topology(topology)
    }
}

fn query_ccd_topology(base: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<CcdTopology, DisplayError> {
    let candidates = [
        CcdAwareness {
            virtual_mode: true,
            virtual_refresh: true,
        },
        CcdAwareness {
            virtual_mode: true,
            virtual_refresh: false,
        },
        CcdAwareness::default(),
    ];
    let mut unsupported = Vec::new();
    for awareness in candidates {
        let flags = query_flags(base, awareness);
        match query_ccd_with_flags(flags, awareness) {
            Err(DisplayError::Platform(message))
                if message.ends_with(&format!("code {}", ERROR_INVALID_PARAMETER.0)) =>
            {
                unsupported.push(message);
            }
            result => return result,
        }
    }
    Err(DisplayError::Platform(format!(
        "QueryDisplayConfig rejected all awareness flag combinations: {}",
        unsupported.join("; ")
    )))
}

fn query_ccd_with_flags(
    flags: QUERY_DISPLAY_CONFIG_FLAGS,
    awareness: CcdAwareness,
) -> Result<CcdTopology, DisplayError> {
    for _ in 0..8 {
        let mut path_count = 0;
        let mut mode_count = 0;
        // SAFETY: Both output counts point to initialized u32 values.
        let result =
            unsafe { GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count) };
        if result != ERROR_SUCCESS {
            return Err(DisplayError::Platform(format!(
                "GetDisplayConfigBufferSizes failed with code {}",
                result.0
            )));
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        // SAFETY: Buffers have exactly the capacities advertised by the first CCD call. CCD
        // updates the element counts, which are used to truncate the initialized vectors.
        let result = unsafe {
            QueryDisplayConfig(
                flags,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };
        if result == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if result != ERROR_SUCCESS {
            return Err(DisplayError::Platform(format!(
                "QueryDisplayConfig failed with code {}",
                result.0
            )));
        }
        paths.truncate(path_count as usize);
        modes.truncate(mode_count as usize);
        return Ok(CcdTopology {
            paths,
            modes,
            awareness,
        });
    }
    Err(DisplayError::Platform(
        "QueryDisplayConfig buffer changed too many times".into(),
    ))
}

fn topology_to_capture(
    topology: &CcdTopology,
    experimental_dpi: bool,
) -> Result<DisplayCapture, DisplayError> {
    let mut entries = Vec::with_capacity(topology.paths.len());
    let mut warnings = Vec::new();
    let mut sources = HashSet::new();
    let mut dpi = WindowsDpiBackend;
    for path in &topology.paths {
        if path.flags & DISPLAYCONFIG_PATH_ACTIVE == 0 {
            continue;
        }
        let identity = path_identity(path);
        if !sources.insert((identity.adapter_id, identity.source_id)) {
            return Err(DisplayError::CloneTopology);
        }
        let source = source_mode(topology, path)?;
        let target = target_device_name(path)?;
        let monitor = fingerprint_from_target(&target)?;
        let dpi_relative_step = if experimental_dpi {
            let (step, warning) = capture_dpi_relative_step(&mut dpi, &identity, &monitor);
            if let Some(warning) = warning {
                warnings.push(warning);
            }
            step
        } else {
            None
        };
        entries.push(DisplayEntry {
            monitor,
            capture_source_key: Some(format!("{}:{}", identity.adapter_id, identity.source_id)),
            bounds: super::Rect {
                x: source.position.x,
                y: source.position.y,
                width: i32::try_from(source.width)
                    .map_err(|_| DisplayError::Platform("source width does not fit i32".into()))?,
                height: i32::try_from(source.height)
                    .map_err(|_| DisplayError::Platform("source height does not fit i32".into()))?,
            },
            is_primary: source.position.x == 0 && source.position.y == 0,
            mode_width: source.width,
            mode_height: source.height,
            orientation: path.targetInfo.rotation.0 as u32,
            refresh_rate_millihz: refresh_millihz(path.targetInfo.refreshRate),
            scaling: path.targetInfo.scaling.0,
            dpi_relative_step,
        });
    }
    validate_extended_layout(&entries).map_err(|error| match error {
        LayoutValidationError::DuplicateSource { .. } => DisplayError::CloneTopology,
        other => DisplayError::InvalidSavedLayout(other),
    })?;
    Ok(DisplayCapture {
        snapshot: DisplaySnapshot { entries },
        warnings,
    })
}

fn query_flags(
    base: QUERY_DISPLAY_CONFIG_FLAGS,
    awareness: CcdAwareness,
) -> QUERY_DISPLAY_CONFIG_FLAGS {
    let mut flags = base.0;
    if awareness.virtual_mode {
        flags |= QDC_VIRTUAL_MODE_AWARE.0;
    }
    if awareness.virtual_refresh {
        flags |= QDC_VIRTUAL_REFRESH_RATE_AWARE.0;
    }
    QUERY_DISPLAY_CONFIG_FLAGS(flags)
}

pub fn display_config_flags(
    virtual_mode_aware: bool,
    virtual_refresh_aware: bool,
    apply: bool,
    allow_changes: bool,
) -> u32 {
    let mut flags = SDC_USE_SUPPLIED_DISPLAY_CONFIG.0;
    if allow_changes {
        // Synthesized configs omit physical target timing. ALLOW_CHANGES lets CCD select a
        // cofunctional target timing; canonical verification enforces all persisted fields.
        flags |= SDC_ALLOW_CHANGES.0;
    }
    flags |= if apply { SDC_APPLY.0 } else { SDC_VALIDATE.0 };
    if apply {
        flags |= SDC_SAVE_TO_DATABASE.0;
    }
    if virtual_mode_aware {
        flags |= SDC_VIRTUAL_MODE_AWARE.0;
    }
    if virtual_refresh_aware {
        flags |= SDC_VIRTUAL_REFRESH_RATE_AWARE.0;
    }
    flags
}

fn set_flags(
    awareness: CcdAwareness,
    apply: bool,
    allow_changes: bool,
) -> SET_DISPLAY_CONFIG_FLAGS {
    SET_DISPLAY_CONFIG_FLAGS(display_config_flags(
        awareness.virtual_mode,
        awareness.virtual_refresh,
        apply,
        allow_changes,
    ))
}

fn set_ccd_config(config: &SuppliedConfig, apply: bool) -> Result<(), DisplayError> {
    // SAFETY: The safe planner constructed internally consistent path/mode arrays and validation
    // always precedes apply. SetDisplayConfig reads the slices only for the duration of the call.
    let result = unsafe {
        SetDisplayConfig(
            Some(&config.paths),
            Some(&config.modes),
            set_flags(config.awareness, apply, config.allow_changes),
        )
    };
    if result != 0 {
        return Err(DisplayError::Platform(format!(
            "SetDisplayConfig({}) returned {result}",
            if apply { "apply" } else { "validate" }
        )));
    }
    Ok(())
}

fn set_raw_ccd_topology(topology: &CcdTopology) -> Result<(), DisplayError> {
    let config = SuppliedConfig {
        paths: topology.paths.clone(),
        modes: topology.modes.clone(),
        awareness: topology.awareness,
        allow_changes: false,
    };
    set_ccd_config(&config, true)
}

fn path_identity(path: &DISPLAYCONFIG_PATH_INFO) -> PathIdentity {
    PathIdentity {
        adapter_id: luid_to_adapter_id(path.sourceInfo.adapterId),
        source_id: path.sourceInfo.id,
        target_id: path.targetInfo.id,
    }
}

fn luid_to_adapter_id(luid: LUID) -> i64 {
    ((luid.HighPart as i64) << 32) | luid.LowPart as i64
}

fn same_luid(first: LUID, second: LUID) -> bool {
    first.LowPart == second.LowPart && first.HighPart == second.HighPart
}

fn source_mode(
    topology: &CcdTopology,
    path: &DISPLAYCONFIG_PATH_INFO,
) -> Result<DISPLAYCONFIG_SOURCE_MODE, DisplayError> {
    for index in read_path_source_mode_indices(topology.awareness.virtual_mode, path)
        .into_iter()
        .flatten()
    {
        let Some(mode) = topology.modes.get(index as usize) else {
            continue;
        };
        if mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
            && mode.id == path.sourceInfo.id
            && same_luid(mode.adapterId, path.sourceInfo.adapterId)
        {
            // SAFETY: infoType was checked to be SOURCE immediately above.
            return Ok(unsafe { mode.Anonymous.sourceMode });
        }
    }
    Err(DisplayError::MissingSourceMode {
        source_id: path.sourceInfo.id,
    })
}

fn source_pixel_format(
    topology: &CcdTopology,
    path: &DISPLAYCONFIG_PATH_INFO,
) -> windows::Win32::Devices::Display::DISPLAYCONFIG_PIXELFORMAT {
    source_mode(topology, path)
        .map(|mode| mode.pixelFormat)
        .unwrap_or(DISPLAYCONFIG_PIXELFORMAT_32BPP)
}

fn positive_dimension(saved: u32, bounds: i32, label: &str) -> Result<u32, DisplayError> {
    let value = if saved == 0 {
        u32::try_from(bounds)
            .map_err(|_| DisplayError::Platform(format!("display {label} must be positive")))?
    } else {
        saved
    };
    if value == 0 {
        return Err(DisplayError::Platform(format!(
            "display {label} must be positive"
        )));
    }
    Ok(value)
}

fn saved_rotation(value: u32) -> Result<DISPLAYCONFIG_ROTATION, DisplayError> {
    let value = if value == 0 { 1 } else { value };
    if !(1..=4).contains(&value) {
        return Err(DisplayError::Platform(format!(
            "unsupported CCD rotation value {value}"
        )));
    }
    Ok(DISPLAYCONFIG_ROTATION(value as i32))
}

fn saved_scaling(value: i32) -> Result<DISPLAYCONFIG_SCALING, DisplayError> {
    if !matches!(value, 1 | 2 | 3 | 4 | 5 | 128) {
        return Err(DisplayError::Platform(format!(
            "unsupported CCD scaling value {value}"
        )));
    }
    Ok(DISPLAYCONFIG_SCALING(value))
}

fn refresh_millihz(refresh: DISPLAYCONFIG_RATIONAL) -> u32 {
    if refresh.Denominator == 0 {
        return 0;
    }
    ((u64::from(refresh.Numerator) * 1000 + u64::from(refresh.Denominator) / 2)
        / u64::from(refresh.Denominator)) as u32
}

fn target_device_name(
    path: &DISPLAYCONFIG_PATH_INFO,
) -> Result<DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayError> {
    let mut packet = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: u32::try_from(size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>())
                .map_err(|_| DisplayError::Platform("target packet size overflow".into()))?,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    // SAFETY: The repr(C) SDK packet has a valid header and exact size.
    let result = unsafe { DisplayConfigGetDeviceInfo(&mut packet.header) };
    if result != 0 {
        return Err(DisplayError::Platform(format!(
            "DisplayConfigGetDeviceInfo(target name) returned {result}"
        )));
    }
    Ok(packet)
}

fn fingerprint_from_target(
    target: &DISPLAYCONFIG_TARGET_DEVICE_NAME,
) -> Result<MonitorFingerprint, DisplayError> {
    let device_path = utf16_string(&target.monitorDevicePath);
    let edid = read_edid_from_monitor_interface(&target.monitorDevicePath).map_err(|error| {
        DisplayError::MissingEdid {
            monitor_device_path: format!("{device_path}: {error}"),
        }
    })?;
    monitor_fingerprint_from_edid(&edid, &utf16_string(&target.monitorFriendlyDeviceName)).ok_or(
        DisplayError::MissingEdid {
            monitor_device_path: device_path,
        },
    )
}

fn read_edid_from_monitor_interface(interface: &[u16]) -> Result<Vec<u8>, String> {
    if interface.first().copied().unwrap_or(0) == 0 {
        return Err("CCD monitor device-interface path is empty".into());
    }
    let interface_path = PCWSTR(interface.as_ptr());
    let mut property_type = Default::default();
    let mut bytes = 0;
    // SAFETY: The CCD path is a NUL-terminated fixed array. This first call requests size only.
    let result = unsafe {
        CM_Get_Device_Interface_PropertyW(
            interface_path,
            &DEVPKEY_Device_InstanceId,
            &mut property_type,
            None,
            &mut bytes,
            0,
        )
    };
    if result != CR_BUFFER_SMALL || bytes < 2 {
        return Err(format!(
            "CM_Get_Device_Interface_PropertyW(size) returned {}",
            result.0
        ));
    }
    let mut buffer = vec![0u8; bytes as usize];
    // SAFETY: The buffer is the exact byte size returned by Configuration Manager.
    let result = unsafe {
        CM_Get_Device_Interface_PropertyW(
            interface_path,
            &DEVPKEY_Device_InstanceId,
            &mut property_type,
            Some(buffer.as_mut_ptr()),
            &mut bytes,
            0,
        )
    };
    if result != CR_SUCCESS || property_type != DEVPROP_TYPE_STRING {
        return Err(format!(
            "CM_Get_Device_Interface_PropertyW(instance id) returned {} type {}",
            result.0, property_type.0
        ));
    }
    buffer.truncate(bytes as usize);
    if !buffer.len().is_multiple_of(2) {
        return Err("device instance ID has an odd UTF-16 byte count".into());
    }
    let mut instance_id: Vec<u16> = buffer
        .as_chunks::<2>()
        .0
        .iter()
        .map(|bytes| u16::from_le_bytes(*bytes))
        .collect();
    if instance_id.last().copied() != Some(0) {
        instance_id.push(0);
    }

    let mut device_node = 0;
    // SAFETY: instance_id is explicitly NUL-terminated and device_node is a valid output.
    let result = unsafe {
        CM_Locate_DevNodeW(
            &mut device_node,
            PCWSTR(instance_id.as_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    };
    if result != CR_SUCCESS {
        return Err(format!("CM_Locate_DevNodeW returned {}", result.0));
    }

    // RegDisposition_OpenExisting is documented for CM_Open_DevNode_Key but is not exposed by
    // the windows 0.61 metadata as a named constant.
    const REG_DISPOSITION_OPEN_EXISTING: u32 = 1;
    let mut key = HKEY::default();
    // SAFETY: device_node was returned by Configuration Manager and key is a valid output.
    let result = unsafe {
        CM_Open_DevNode_Key(
            device_node,
            KEY_READ.0,
            0,
            REG_DISPOSITION_OPEN_EXISTING,
            &mut key,
            CM_REGISTRY_HARDWARE,
        )
    };
    if result != CR_SUCCESS {
        return Err(format!("CM_Open_DevNode_Key returned {}", result.0));
    }
    // Depending on the Configuration Manager provider, CM_Open_DevNode_Key can yield either the
    // device hardware key itself or its Device Parameters hardware subkey. Try the returned key
    // first, then the explicit subkey; both remain anchored to the CM-resolved instance ID.
    let direct = read_edid_registry_value(key);
    let result = direct.or_else(|direct_error| {
        let mut parameters_key = HKEY::default();
        // SAFETY: key is an open device-instance key and the subkey is opened read-only.
        let open_result = unsafe {
            RegOpenKeyExW(
                key,
                windows::core::w!("Device Parameters"),
                Some(0),
                KEY_READ,
                &mut parameters_key,
            )
        };
        if open_result != ERROR_SUCCESS {
            return Err(format!(
                "{direct_error}; RegOpenKeyExW(Device Parameters) returned {}",
                open_result.0
            ));
        }
        let result = read_edid_registry_value(parameters_key);
        // SAFETY: parameters_key was opened successfully immediately above.
        let _ = unsafe { RegCloseKey(parameters_key) };
        result
    });
    // SAFETY: key was opened successfully above and is closed exactly once here.
    let _ = unsafe { RegCloseKey(key) };
    result
}

fn read_edid_registry_value(key: HKEY) -> Result<Vec<u8>, String> {
    let mut value_type = REG_VALUE_TYPE::default();
    let mut bytes = 0;
    // SAFETY: This is a size-only query against an open monitor hardware key.
    let result = unsafe {
        RegQueryValueExW(
            key,
            windows::core::w!("EDID"),
            None,
            Some(&mut value_type),
            None,
            Some(&mut bytes),
        )
    };
    if result != ERROR_SUCCESS || value_type != REG_BINARY || bytes < 128 {
        return Err(format!(
            "RegQueryValueExW(EDID size) returned {} type {} size {bytes}",
            result.0, value_type.0
        ));
    }
    let mut edid = vec![0u8; bytes as usize];
    // SAFETY: edid has the exact size reported by the registry query above.
    let result = unsafe {
        RegQueryValueExW(
            key,
            windows::core::w!("EDID"),
            None,
            Some(&mut value_type),
            Some(edid.as_mut_ptr()),
            Some(&mut bytes),
        )
    };
    if result != ERROR_SUCCESS || value_type != REG_BINARY {
        return Err(format!(
            "RegQueryValueExW(EDID data) returned {} type {}",
            result.0, value_type.0
        ));
    }
    edid.truncate(bytes as usize);
    Ok(edid)
}

/// Parse stable identity fields from a registry EDID blob.
pub fn monitor_fingerprint_from_edid(
    edid: &[u8],
    ccd_friendly_name: &str,
) -> Option<MonitorFingerprint> {
    const EDID_HEADER: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];
    if edid.len() < 128 || edid[..8] != EDID_HEADER {
        return None;
    }
    let manufacturer_bits = u16::from_be_bytes([edid[8], edid[9]]);
    let manufacturer: String = [10, 5, 0]
        .into_iter()
        .map(|shift| (((manufacturer_bits >> shift) & 0x1f) as u8 + b'A' - 1) as char)
        .collect();
    if manufacturer.contains('@') {
        return None;
    }
    let mut serial_text = String::new();
    let mut descriptor_name = String::new();
    for descriptor in edid[54..126].as_chunks::<18>().0 {
        if descriptor[..3] != [0, 0, 0] {
            continue;
        }
        match descriptor[3] {
            0xff => serial_text = descriptor_text(&descriptor[5..18]),
            0xfc => descriptor_name = descriptor_text(&descriptor[5..18]),
            _ => {}
        }
    }
    let digest = Sha256::digest(edid);
    let edid_hash = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Some(MonitorFingerprint {
        edid_manufacturer: manufacturer,
        edid_product: u16::from_le_bytes([edid[10], edid[11]]),
        edid_serial_text: serial_text,
        edid_serial_number: u32::from_le_bytes([edid[12], edid[13], edid[14], edid[15]]),
        edid_hash,
        friendly_name: if ccd_friendly_name.trim().is_empty() {
            descriptor_name
        } else {
            ccd_friendly_name.trim().to_string()
        },
    })
}

fn descriptor_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_matches(|character: char| character == '\0' || character == '\n' || character == ' ')
        .to_string()
}

fn utf16_string(value: &[u16]) -> String {
    let end = value
        .iter()
        .position(|character| *character == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(&value[..end])
}
