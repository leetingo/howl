//! The size a phone camera's share is made at: the size of the pictures
//! the camera gives, which only the pictures tell. The angle the pictures
//! turn by does not tell it, as some cameras stand upright in portrait
//! and others on their side (AVCaptureDevice.h). The encoder scales each
//! picture to its own size, so a picture of another shape shows
//! stretched.

/// Where a camera share stands, with `L` the encoder's layers.
pub(crate) enum Shape<L> {
    /// No picture yet: the first one's size is the encoder's.
    Waiting,
    /// The first picture's size went to be made into an encoder.
    Making,
    Made {
        size: (u32, u32),
        layers: L,
    },
    /// A picture of another size came, as the phone turned: the encoder
    /// ended, and its share starts again at the new size.
    Ended,
}

/// What a camera does with one picture.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step<L> {
    /// Make the encoder at this size; the picture goes nowhere.
    Make((u32, u32)),
    Encode(L),
    /// End the encoder with `Error::Turned`; the picture goes nowhere.
    End(L),
    Drop,
}

impl<L: Clone> Shape<L> {
    /// The step for a picture of `size`.
    pub(crate) fn picture(&mut self, size: (u32, u32)) -> Step<L> {
        match self {
            Self::Waiting => {
                *self = Self::Making;
                Step::Make(size)
            }
            Self::Making | Self::Ended => Step::Drop,
            Self::Made { size: made, layers } if *made == size => Step::Encode(layers.clone()),
            Self::Made { layers, .. } => {
                let layers = layers.clone();
                *self = Self::Ended;
                Step::End(layers)
            }
        }
    }

    /// The encoder is made at `size`, the first picture's.
    pub(crate) fn made(&mut self, size: (u32, u32), layers: L) {
        *self = Self::Made { size, layers };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UPRIGHT: (u32, u32) = (720, 1280);
    const ON_ITS_SIDE: (u32, u32) = (1280, 720);

    #[test]
    fn the_encoder_takes_the_first_pictures_size_whichever_way_it_stands() {
        for first in [UPRIGHT, ON_ITS_SIDE] {
            let mut shape = Shape::<u8>::Waiting;
            assert_eq!(shape.picture(first), Step::Make(first));
            assert_eq!(shape.picture(first), Step::Drop, "no encoder yet");
            shape.made(first, 1);
            assert_eq!(shape.picture(first), Step::Encode(1));
        }
    }

    #[test]
    fn a_picture_of_another_shape_ends_the_encoder_and_is_never_encoded() {
        let mut shape = Shape::Waiting;
        shape.picture(ON_ITS_SIDE);
        shape.made(ON_ITS_SIDE, 1);
        assert_eq!(shape.picture(UPRIGHT), Step::End(1));
        assert_eq!(shape.picture(UPRIGHT), Step::Drop, "it ends once");
        assert_eq!(shape.picture(ON_ITS_SIDE), Step::Drop);
    }

    #[test]
    fn a_picture_that_turns_while_the_encoder_is_made_ends_it_at_once() {
        let mut shape = Shape::Waiting;
        shape.picture(ON_ITS_SIDE);
        assert_eq!(shape.picture(UPRIGHT), Step::Drop);
        shape.made(ON_ITS_SIDE, 1);
        assert_eq!(shape.picture(UPRIGHT), Step::End(1));
    }
}
