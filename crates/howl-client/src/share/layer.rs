//! Which layer of a share each watcher gets: the one it chose, or the
//! largest its path carries, through the relay only one whose picture
//! fits; and the frame numbers its lane carries them under.

use std::time::Duration;

use howl_proto::Want;
use tokio::time::Instant;

use crate::view::fits;

/// Under 自动 a lane moves at most once in this long, unless its layer
/// goes: each move costs a keyframe, and an estimate swings for a while
/// after a change.
const HOLD: Duration = Duration::from_secs(2);

/// What a lane's choice weighs of one layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Weighed {
    pub size: (u32, u32),
    /// What its encoder is given at most.
    pub ceiling: u32,
}

/// The estimate a lane under 自动 needs to move up to layer `i`: a third
/// of its ceiling, so its encoder runs at no less. An estimate rises only
/// to about twice what the lane carries, so the need is at most 1.5 times
/// the ceiling of the layer below, or a lane could never reach it.
fn need(layers: &[Option<Weighed>], i: usize) -> u32 {
    let own = layers[i].map_or(u32::MAX, |l| l.ceiling / 3);
    let below = (layers.get(i + 1).copied().flatten()).map_or(u32::MAX, |l| l.ceiling / 2 * 3);
    own.min(below)
}

/// The largest layer that may go to a lane, by its place: the one it
/// chose, `want`, or the next below that is offered; under 自动, the
/// largest whose need its `estimate` reaches, or three quarters of it for
/// the layer it gets, `on`, and those below, so a small fall does not
/// move it back and forth. Through the relay only a layer that fits
/// `relay`, a box in pixels, may go. `None` while none fits.
pub fn pick(
    layers: &[Option<Weighed>],
    want: Option<u8>,
    estimate: u32,
    relay: Option<(u32, u32)>,
    on: Option<u8>,
) -> Option<u8> {
    let allowed = |i: usize| allowed(layers, i, relay);
    let lowest = (0..layers.len()).rev().find(|&i| allowed(i));
    let chosen = match want {
        Some(w) => (usize::from(w)..layers.len()).find(|&i| allowed(i)),
        None => (0..layers.len()).find(|&i| {
            let need = match on {
                Some(on) if i >= usize::from(on) => need(layers, i) / 4 * 3,
                _ => need(layers, i),
            };
            allowed(i) && estimate >= need
        }),
    };
    chosen.or(lowest).map(|i| i as u8)
}

/// Whether layer `i` is known and, through the relay, fits its box.
fn allowed(layers: &[Option<Weighed>], i: usize, relay: Option<(u32, u32)>) -> bool {
    let layer = layers.get(i).copied().flatten();
    layer.is_some_and(|l| relay.is_none_or(|most| fits(l.size, most)))
}

/// The layers of one lane: which it gets, which it moves to, and the
/// frame numbers it carries them under.
pub struct Choice {
    /// What the watcher wants, 自动 until it says.
    pub want: Want,
    /// The layer whose frames the lane carries now.
    pub on: Option<u8>,
    /// The layer it moves to at that layer's next keyframe.
    pub next: Option<u8>,
    /// The lane's number for its next frame.
    number: u32,
    /// The number of the first frame of `on` it carried, and the lane's
    /// number for it.
    base: Option<(u32, u32)>,
    /// When it last moved under 自动.
    moved: Option<Instant>,
}

impl Choice {
    pub fn new() -> Self {
        Self {
            want: Want::Auto,
            on: None,
            next: None,
            number: 0,
            base: None,
            moved: None,
        }
    }

    /// The layer it gets, or moves to.
    pub fn target(&self) -> Option<u8> {
        self.next.or(self.on)
    }

    /// Weighs again which layer the lane gets; the new one it moves to,
    /// if any. While no layer it may have is known yet, it keeps its own.
    /// A lane that wants no picture gets no layer, and waits for a
    /// keyframe once it wants one again.
    pub fn weigh(
        &mut self,
        layers: &[Option<Weighed>],
        estimate: u32,
        relay: Option<(u32, u32)>,
        now: Instant,
    ) -> Option<u8> {
        let want = match self.want {
            Want::Auto => None,
            Want::Layer(layer) => Some(layer),
            Want::Nothing => {
                (self.on, self.next) = (None, None);
                return None;
            }
        };
        let current = self.target();
        let best = pick(layers, want, estimate, relay, current)?;
        let held = want.is_none()
            && current.is_some_and(|c| allowed(layers, usize::from(c), relay))
            && self.moved.is_some_and(|at| now < at + HOLD);
        if current == Some(best) || held {
            return None;
        }
        if want.is_none() {
            self.moved = Some(now);
        }
        self.next = Some(best).filter(|b| Some(*b) != self.on);
        Some(best)
    }

    /// The lane's number for frame `number` of `layer`, if the lane
    /// carries it. It moves to its next layer at a keyframe of that one.
    pub fn carry(&mut self, layer: u8, number: u32, keyframe: bool) -> Option<u32> {
        if self.next == Some(layer) && keyframe {
            self.on = self.next.take();
            self.base = Some((number, self.number));
        }
        if self.on != Some(layer) {
            return None;
        }
        let (first, lane) = *self.base.get_or_insert((number, self.number));
        let n = lane.wrapping_add(number.wrapping_sub(first));
        self.number = n.wrapping_add(1);
        Some(n)
    }

    /// The lane has a new path, and what the old one lost never goes
    /// again. No later frame of a still picture shows the watcher the gap:
    /// the lane goes on, and waits for a keyframe of the layer it gets.
    pub fn renew(&mut self) {
        self.next = self.target();
    }

    /// The encoder of its layers started again: the lane takes the first
    /// keyframe of the layer it gets, as it would another's.
    pub fn restart(&mut self) {
        self.next = self.target();
        self.on = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L1080: Weighed = Weighed {
        size: (1920, 1080),
        ceiling: 8_000_000,
    };
    const L720: Weighed = Weighed {
        size: (1280, 720),
        ceiling: 3_555_555,
    };
    const L360: Weighed = Weighed {
        size: (640, 360),
        ceiling: 888_888,
    };
    const ALL: [Option<Weighed>; 3] = [Some(L1080), Some(L720), Some(L360)];

    #[test]
    fn auto_takes_the_largest_layer_the_estimate_carries_and_stays_on_a_small_fall() {
        let auto = |estimate, on| pick(&ALL, None, estimate, None, on);
        assert_eq!(auto(8_000_000, None), Some(0));
        assert_eq!(auto(2_666_666, None), Some(0), "a third of 8 Mbit/s");
        assert_eq!(auto(2_600_000, None), Some(1));
        assert_eq!(auto(2_100_000, Some(0)), Some(0), "three quarters keep it");
        assert_eq!(auto(1_900_000, Some(0)), Some(1));
        assert_eq!(auto(1_000_000, Some(1)), Some(1));
        assert_eq!(auto(800_000, Some(1)), Some(2));
        assert_eq!(auto(1_000_000, Some(2)), Some(2), "not up before its need");
        assert_eq!(auto(1_185_185, Some(2)), Some(1));
        assert_eq!(auto(100_000, Some(2)), Some(2), "the lowest, whatever");
    }

    /// A 4K top layer needs no more than its lower layer can show the
    /// path carries.
    #[test]
    fn a_layer_far_above_the_one_below_needs_at_most_one_and_a_half_times_its_ceiling() {
        let top = Weighed {
            size: (3840, 2160),
            ceiling: 32_000_000,
        };
        let layers = [Some(top), Some(L720)];
        assert_eq!(pick(&layers, None, 5_400_000, None, Some(1)), Some(0));
        assert_eq!(pick(&layers, None, 5_200_000, None, Some(1)), Some(1));
    }

    #[test]
    fn a_choice_holds_whatever_the_estimate_and_falls_to_a_layer_offered() {
        assert_eq!(pick(&ALL, Some(0), 100_000, None, None), Some(0));
        assert_eq!(pick(&ALL, Some(2), 50_000_000, None, None), Some(2));
        let two = [Some(L1080), Some(L360)];
        assert_eq!(pick(&two, Some(2), 0, None, None), Some(1));
        let unknown = [Some(L1080), None, Some(L360)];
        assert_eq!(pick(&unknown, Some(1), 0, None, None), Some(2));
    }

    #[test]
    fn through_the_relay_only_a_layer_that_fits_goes() {
        let relay = Some((1280, 720));
        assert_eq!(pick(&ALL, None, 8_000_000, relay, None), Some(1));
        assert_eq!(pick(&ALL, Some(0), 8_000_000, relay, None), Some(1));
        let upright = [Some(Weighed {
            size: (720, 1280),
            ceiling: 1,
        })];
        assert_eq!(
            pick(&upright, None, 9, relay, None),
            Some(0),
            "either way up"
        );
        assert_eq!(pick(&[Some(L1080)], None, 9, relay, None), None);
    }

    #[test]
    fn a_lane_moves_at_its_new_layers_keyframe_and_numbers_on() {
        let t = Instant::now();
        let mut c = Choice::new();
        assert_eq!(c.weigh(&ALL, 8_000_000, None, t), Some(0));
        assert_eq!(c.carry(0, 50, false), None, "not before its keyframe");
        assert_eq!(c.carry(0, 51, true), Some(0));
        assert_eq!(c.carry(0, 52, false), Some(1));
        assert_eq!(c.carry(0, 54, false), Some(3), "a gap stays a gap");
        assert_eq!(c.weigh(&ALL, 1_000_000, None, t), None, "held a while");
        assert_eq!(c.weigh(&ALL, 1_000_000, None, t + HOLD), Some(1));
        assert_eq!(c.carry(1, 900, false), None);
        assert_eq!(c.carry(0, 55, false), Some(4), "the old one until then");
        assert_eq!(c.carry(1, 901, true), Some(5));
        assert_eq!(c.carry(0, 56, false), None);
        assert_eq!(c.carry(1, 902, false), Some(6));
        assert_eq!(c.weigh(&ALL, 1_000_000, None, t + HOLD), None, "no change");
        c.want = Want::Layer(0);
        assert_eq!(
            c.weigh(&ALL, 1_000_000, None, t + HOLD),
            Some(0),
            "a choice at once"
        );
        c.want = Want::Auto;
        let gone = [None, Some(L720), Some(L360)];
        assert_eq!(
            c.weigh(&gone, 8_000_000, None, t + HOLD),
            Some(1),
            "a layer gone"
        );
        assert_eq!(
            c.weigh(&[None; 3], 8_000_000, None, t + HOLD),
            None,
            "none known"
        );
        c.restart();
        assert_eq!(c.carry(1, 3, false), None, "a new encoder's keyframe first");
        assert_eq!(c.carry(1, 4, true), Some(7));
        c.want = Want::Nothing;
        assert_eq!(c.weigh(&ALL, 8_000_000, None, t + HOLD), None);
        assert_eq!(c.carry(1, 5, true), None, "no picture");
        c.want = Want::Auto;
        assert_eq!(
            c.weigh(&ALL, 8_000_000, None, t + HOLD),
            Some(0),
            "again at once"
        );
        assert_eq!(c.carry(0, 6, false), None);
        assert_eq!(c.carry(0, 7, true), Some(8), "from a keyframe, numbered on");
    }
}
