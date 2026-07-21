//! Isolated opt-in support for undocumented CCD source-DPI packets.

use super::display::PathIdentity;
use super::{DpiOutcome, MonitorFingerprint};
use std::mem::size_of;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_DEVICE_INFO_TYPE,
};
use windows::Win32::Foundation::LUID;

/// ABI documented by reverse-engineered CCD source-DPI packet examples.
#[repr(C)]
struct DpiGetPacket {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    minimum: i32,
    current: i32,
    maximum: i32,
}

/// ABI documented by reverse-engineered CCD source-DPI packet examples.
#[repr(C)]
struct DpiSetPacket {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    relative_step: i32,
}

pub const DPI_GET_PACKET_SIZE: usize = size_of::<DpiGetPacket>();
pub const DPI_SET_PACKET_SIZE: usize = size_of::<DpiSetPacket>();
const _: [(); 32] = [(); DPI_GET_PACKET_SIZE];
const _: [(); 24] = [(); DPI_SET_PACKET_SIZE];

// These request values are intentionally scoped to this module. They are absent from the
// Windows SDK, but the packet values and layouts are consistently used by public CCD DPI
// experiments. No percentage mapping is assumed; only driver-reported relative steps are used.
const DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE: DISPLAYCONFIG_DEVICE_INFO_TYPE =
    DISPLAYCONFIG_DEVICE_INFO_TYPE(-3);
const DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE: DISPLAYCONFIG_DEVICE_INFO_TYPE =
    DISPLAYCONFIG_DEVICE_INFO_TYPE(-4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DpiScaleRange {
    pub minimum: i32,
    pub current: i32,
    pub maximum: i32,
}

pub fn validate_dpi_relative_step(range: DpiScaleRange, saved: i32) -> Result<(), String> {
    if range.minimum > range.current || range.current > range.maximum {
        return Err(format!(
            "invalid DPI range {}..={}..={}",
            range.minimum, range.current, range.maximum
        ));
    }
    if !(range.minimum..=range.maximum).contains(&saved) {
        return Err(format!(
            "saved DPI relative step {saved} is outside supported range {}..={}",
            range.minimum, range.maximum
        ));
    }
    Ok(())
}

pub trait DpiBackend {
    type DisplayId;

    fn query_range(&mut self, display: &Self::DisplayId) -> Result<DpiScaleRange, String>;
    fn set_relative_step(&mut self, display: &Self::DisplayId, step: i32) -> Result<(), String>;
}

/// Capture a driver-reported relative step without making topology capture fail.
pub fn capture_dpi_relative_step<B: DpiBackend>(
    backend: &mut B,
    display: &B::DisplayId,
    monitor: &MonitorFingerprint,
) -> (Option<i32>, Option<String>) {
    let result = backend.query_range(display).and_then(|range| {
        validate_dpi_relative_step(range, range.current)?;
        Ok(range.current)
    });
    match result {
        Ok(step) => (Some(step), None),
        Err(error) => {
            let name = if monitor.friendly_name.is_empty() {
                "display"
            } else {
                &monitor.friendly_name
            };
            (
                None,
                Some(format!(
                    "experimental DPI capture for {name} failed: {error}"
                )),
            )
        }
    }
}

#[derive(Default)]
pub(crate) struct WindowsDpiBackend;

impl DpiBackend for WindowsDpiBackend {
    type DisplayId = PathIdentity;

    fn query_range(&mut self, display: &Self::DisplayId) -> Result<DpiScaleRange, String> {
        let mut packet = DpiGetPacket {
            header: dpi_header(
                display,
                DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE,
                DPI_GET_PACKET_SIZE,
            )?,
            minimum: 0,
            current: 0,
            maximum: 0,
        };
        // SAFETY: DpiGetPacket is repr(C), begins with the required CCD header, and has its
        // ABI size asserted above. The API writes only the packet size supplied in the header.
        let result = unsafe { DisplayConfigGetDeviceInfo(&mut packet.header) };
        if result != 0 {
            return Err(format!(
                "DisplayConfigGetDeviceInfo(DPI -3) returned {result}"
            ));
        }
        let range = DpiScaleRange {
            minimum: packet.minimum,
            current: packet.current,
            maximum: packet.maximum,
        };
        validate_dpi_relative_step(range, range.current)?;
        Ok(range)
    }

    fn set_relative_step(&mut self, display: &Self::DisplayId, step: i32) -> Result<(), String> {
        let packet = DpiSetPacket {
            header: dpi_header(
                display,
                DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE,
                DPI_SET_PACKET_SIZE,
            )?,
            relative_step: step,
        };
        // SAFETY: DpiSetPacket has the asserted repr(C) ABI and the relative step has already
        // been checked against a range returned by the corresponding -3 request.
        let result = unsafe { DisplayConfigSetDeviceInfo(&packet.header) };
        if result != 0 {
            return Err(format!(
                "DisplayConfigSetDeviceInfo(DPI -4) returned {result}"
            ));
        }
        Ok(())
    }
}

fn dpi_header(
    display: &PathIdentity,
    request_type: DISPLAYCONFIG_DEVICE_INFO_TYPE,
    size: usize,
) -> Result<DISPLAYCONFIG_DEVICE_INFO_HEADER, String> {
    Ok(DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: request_type,
        size: u32::try_from(size).map_err(|_| "DPI packet size does not fit u32")?,
        adapterId: adapter_id_to_luid(display.adapter_id),
        id: display.source_id,
    })
}

fn adapter_id_to_luid(value: i64) -> LUID {
    LUID {
        LowPart: value as u32,
        HighPart: (value >> 32) as i32,
    }
}

/// Restore one saved relative step. Every failure is returned as a warning-only DPI outcome.
pub fn restore_saved_dpi_step<B: DpiBackend>(
    backend: &mut B,
    display: &B::DisplayId,
    monitor: &MonitorFingerprint,
    saved: i32,
) -> (DpiOutcome, Vec<String>) {
    let result = (|| {
        let range = backend.query_range(display)?;
        validate_dpi_relative_step(range, saved)?;
        if range.current != saved {
            backend.set_relative_step(display, saved)?;
        }
        Ok::<_, String>(())
    })();

    match result {
        Ok(()) => (DpiOutcome::Applied, Vec::new()),
        Err(error) => {
            let name = if monitor.friendly_name.is_empty() {
                "display"
            } else {
                &monitor.friendly_name
            };
            let warning = format!("experimental DPI restore for {name} failed: {error}");
            (DpiOutcome::Failed(error), vec![warning])
        }
    }
}
