//! The device on targets without device code: chat and presence run, and
//! no sound plays or records.

use crate::{Boundary, Choice, Device, DeviceError, DeviceEvent, Direction};

/// Whether this target has device code.
pub const HAS_DEVICES: bool = false;

/// Opens at once and never reports, records or plays.
pub struct Duplex;

impl Duplex {
    pub fn open(
        _: Choice,
        _: Boundary,
        _: impl FnMut(DeviceEvent) + Send + 'static,
        _: impl FnMut(&[f32], &mut [f32]) + Send + 'static,
    ) -> Result<Self, DeviceError> {
        Ok(Self)
    }

    pub fn choose(&self, _: Choice) {}
}

/// The microphone is chosen apart from the output.
pub const OUTPUT_CARRIES_MIC: bool = false;
pub const OUTPUTS_WITHOUT_INPUT: &[&str] = &[];

pub fn devices(_: Direction) -> Result<Vec<Device>, DeviceError> {
    Ok(Vec::new())
}
