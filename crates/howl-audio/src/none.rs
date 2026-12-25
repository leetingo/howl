//! No device, on hosts Howl has no app for, as a Linux build machine. All
//! above it, from the Duplex up, is what the other platforms run.

use std::sync::Arc;

use crate::callback::Shared;
use crate::control::{Backend, Control, Emit, Wait};
use crate::{Choice, Device, DeviceError, Direction};

pub const OUTPUT_CARRIES_MIC: bool = false;
pub const OUTPUTS_WITHOUT_INPUT: &[&str] = &[];

pub fn devices(_: Direction) -> Result<Vec<Device>, DeviceError> {
    Ok(Vec::new())
}

pub(crate) fn start(
    _: &Arc<Control>,
    _: &Arc<Shared>,
    _: Emit,
) -> Result<impl Backend + use<>, DeviceError> {
    Err::<Never, _>(DeviceError::NoDevice(Direction::Output))
}

enum Never {}

impl Backend for Never {
    fn follow(&mut self, _: Choice, _: bool) -> Wait {
        match *self {}
    }
}
