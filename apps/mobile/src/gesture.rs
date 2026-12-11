//! The physics every drag in the app shares. While the finger is down,
//! what it holds moves with it 1:1, natively, and past a limit only a
//! fifth as far. Once the finger lifts, a spring takes over at the speed
//! the finger had, so a grab mid-flight catches the motion it is in. A
//! drag commits on its distance or on a flick.

use howl_ui::theme::PHONE;
use nsh_core::element::AnimationEnd;
use nsh_core::prelude::*;

/// Where a drag to `raw` shows within `min..=max`: 1:1 inside, and past a
/// limit `drag-elastic` of the way. A range with `max` below `min` has its
/// only place at `min`.
pub fn banded(raw: f32, min: f32, max: f32) -> f32 {
    let max = max.max(min);
    if raw < min {
        min - (min - raw) * PHONE.drag_elastic
    } else if raw > max {
        max + (raw - max) * PHONE.drag_elastic
    } else {
        raw
    }
}

/// [`banded`] on the animation graph: what `value` shows as, within
/// `lo..=lo + span`, with no engine work as the finger moves. The limits
/// are values too, so they follow the layout.
pub fn band(value: &AnimatedValue, lo: &AnimatedValue, span: &AnimatedValue) -> AnimatedNode {
    // Over the range from 0 to 1 the slope is 1; past it, PHONE.drag_elastic.
    value
        .sub(lo)
        .div(span)
        .interpolate_with(
            &[-1.0, 0.0, 1.0, 2.0],
            AnimationOutput::Numbers(vec![
                -PHONE.drag_elastic,
                0.0,
                1.0,
                1.0 + PHONE.drag_elastic,
            ]),
            Interpolation::extrapolate(Extrapolate::Extend),
        )
        .mul(span)
        .add(lo)
}

/// The `lo` and `span` that [`band`] takes for `min..=max`: a span of at
/// least a point, so the graph never divides by 0.
pub fn limits(min: f32, max: f32) -> (f32, f32) {
    (min, (max - min).max(1.0))
}

/// Where an element released `at` moving at `velocity` (points per
/// second) would glide to on its own: the place a flick aims at.
pub fn projected(at: f32, velocity: f32) -> f32 {
    at + velocity / 1000.0 * PHONE.fling_deceleration / (1.0 - PHONE.fling_deceleration)
}

/// Whether a drag `distance` along the way it commits, released at
/// `velocity` along that way, commits: a flick either way decides, else
/// the distance against `threshold`.
pub fn commits(distance: f32, velocity: f32, threshold: f32) -> bool {
    if velocity >= PHONE.flick {
        true
    } else if velocity <= -PHONE.flick {
        false
    } else {
        distance >= threshold
    }
}

/// The spring that takes a released element to its place, leaving at
/// `velocity`: a slight bounce, since a drag applied force. With less
/// motion asked for, it settles with no fling and no bounce.
pub fn release_spring(velocity: f32, reduced: bool) -> Spring {
    let mut spring = Spring::new(PHONE.release_response).damping_ratio(if reduced {
        1.0
    } else {
        1.0 - PHONE.release_bounce
    });
    spring.velocity = Some(if reduced { 0.0 } else { velocity });
    spring
}

/// The spring that takes an element away (a dismissal): it leaves at
/// `velocity` and does not bounce where nobody sees it.
pub fn away_spring(velocity: f32, reduced: bool) -> Spring {
    let mut spring = Spring::new(PHONE.release_response).damping_ratio(1.0);
    spring.velocity = Some(if reduced { 0.0 } else { velocity });
    spring
}

/// Springs `value` to `to` after a drag let go at `velocity`.
pub fn release(value: &AnimatedValue, to: f32, velocity: f32) -> AnimationEnd {
    value.spring(to, release_spring(velocity, reduce_motion()))
}

/// Springs `value` away to `to` after a drag let go at `velocity`.
pub fn away(value: &AnimatedValue, to: f32, velocity: f32) -> AnimationEnd {
    value.spring(to, away_spring(velocity, reduce_motion()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::element::sample_spring;

    #[test]
    fn a_drag_follows_the_finger_inside_and_a_fifth_past_a_limit() {
        assert_eq!(banded(30.0, 0.0, 100.0), 30.0);
        assert_eq!(banded(-50.0, 0.0, 100.0), -10.0);
        assert_eq!(banded(150.0, 0.0, 100.0), 110.0);
        // No room: the one place, with resistance both ways.
        assert_eq!(banded(10.0, 5.0, 0.0), 6.0);
    }

    #[test]
    fn the_graphs_band_takes_a_span_it_can_divide_by() {
        assert_eq!(limits(10.0, 110.0), (10.0, 100.0));
        assert_eq!(limits(10.0, 10.0), (10.0, 1.0));
        assert_eq!(limits(10.0, 0.0), (10.0, 1.0));
    }

    #[test]
    fn a_flick_aims_past_where_the_finger_let_go() {
        assert_eq!(projected(100.0, 0.0), 100.0);
        // 1000 points a second glides about 500 points on.
        assert!((projected(0.0, 1000.0) - 499.0).abs() < 1.0);
        assert!((projected(0.0, -1000.0) + 499.0).abs() < 1.0);
    }

    #[test]
    fn a_drag_commits_on_distance_or_a_flick() {
        assert!(commits(50.0, 0.0, 40.0), "far enough");
        assert!(!commits(30.0, 0.0, 40.0), "too short and slow");
        assert!(commits(5.0, PHONE.flick, 40.0), "a short flick");
        assert!(!commits(80.0, -PHONE.flick, 40.0), "flicked back");
    }

    #[test]
    fn a_release_leaves_at_the_fingers_speed_and_bounces_a_little() {
        let spring = release_spring(1200.0, false);
        assert_eq!(spring.velocity, Some(1200.0));
        let frames = sample_spring(0.0, 100.0, spring, 60.0);
        // It moves at once, faster than a spring from rest does.
        let rest = sample_spring(0.0, 100.0, release_spring(0.0, false), 60.0);
        assert!(frames[1] > rest[1] + 10.0, "{} vs {}", frames[1], rest[1]);
        let peak = frames.iter().copied().fold(f32::MIN, f32::max);
        assert!(peak > 100.5 && peak < 130.0, "a slight overshoot: {peak}");
        // And it lands soon: a snap back never drags on.
        assert!(spring.settle_ms() < 700.0, "{}", spring.settle_ms());
    }

    #[test]
    fn with_less_motion_a_release_neither_flings_nor_bounces() {
        let spring = release_spring(1200.0, true);
        assert_eq!(spring.velocity, Some(0.0));
        let frames = sample_spring(0.0, 100.0, spring, 60.0);
        assert!(frames.iter().all(|&v| v <= 100.0 + 1e-3), "{frames:?}");
    }

    #[test]
    fn going_away_keeps_the_speed_and_does_not_bounce() {
        let spring = away_spring(-900.0, false);
        assert_eq!(spring.velocity, Some(-900.0));
        let frames = sample_spring(0.0, -100.0, spring, 60.0);
        assert!(frames.iter().all(|&v| v >= -100.0 - 0.5), "{frames:?}");
    }
}
