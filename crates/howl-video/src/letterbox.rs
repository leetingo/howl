//! Where a picture shows in an area of another shape.

/// The rectangle, left, top, right and bottom in the area's pixels, that a
/// `picture` sized picture shows in on an `area` sized screen: as large as
/// fits with its shape kept, in the middle.
pub(crate) fn letterbox(picture: (u32, u32), area: (u32, u32)) -> [i32; 4] {
    let (pw, ph) = (u64::from(picture.0.max(1)), u64::from(picture.1.max(1)));
    let (aw, ah) = (u64::from(area.0), u64::from(area.1));
    let (w, h) = if aw * ph > ah * pw {
        (ah * pw / ph, ah)
    } else {
        (aw, aw * ph / pw)
    };
    let (x, y) = ((aw - w) / 2, (ah - h) / 2);
    [x, y, x + w, y + h].map(|v| i32::try_from(v).unwrap_or(i32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_fills_one_side_of_the_area_and_sits_in_the_middle() {
        assert_eq!(letterbox((1920, 1080), (1920, 1080)), [0, 0, 1920, 1080]);
        assert_eq!(letterbox((1920, 1080), (960, 540)), [0, 0, 960, 540]);
        // Wider area: bars left and right.
        assert_eq!(letterbox((1920, 1080), (1000, 400)), [144, 0, 855, 400]);
        // Taller area: bars above and below.
        assert_eq!(letterbox((1920, 1080), (800, 800)), [0, 175, 800, 625]);
        // A small picture grows to the area.
        assert_eq!(letterbox((160, 90), (1600, 1000)), [0, 50, 1600, 950]);
    }

    #[test]
    fn an_empty_area_shows_nothing() {
        assert_eq!(letterbox((1920, 1080), (0, 0)), [0, 0, 0, 0]);
    }
}
