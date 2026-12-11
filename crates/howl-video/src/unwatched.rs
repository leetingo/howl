//! Devices with no decoder here yet: they watch nothing, and say so in
//! what they decode.

#[cfg(feature = "measure")]
use crate::Stamp;
use crate::{Codec, Error, Frame, Shows};

pub fn decodes(_: Codec) -> bool {
    false
}

pub struct Decoder(Box<dyn Fn(Result<Picture, Error>) + Send + Sync>);

impl Decoder {
    pub fn new(_: Shows, out: impl Fn(Result<Picture, Error>) + Send + Sync + 'static) -> Self {
        Self(Box::new(out))
    }

    pub fn decode(&mut self, _: &Frame) {
        (self.0)(Err(Error::Unsupported));
    }

    pub fn skim(&mut self, frame: &Frame) -> bool {
        self.decode(frame);
        true
    }
}

/// No picture is ever decoded here.
pub enum Picture {}

impl Picture {
    pub fn width(&self) -> usize {
        match *self {}
    }

    pub fn height(&self) -> usize {
        match *self {}
    }

    pub fn surface(&self) -> Option<u32> {
        match *self {}
    }

    #[cfg(feature = "measure")]
    pub fn stamp(&self) -> Option<Stamp> {
        match *self {}
    }
}
