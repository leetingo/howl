//! Which change of the state plays which cue, as Discord marks a call:
//! this user joins or leaves a channel, someone comes into it or leaves
//! it, this user mutes or turns the sound off and back, and the link
//! drops and comes back. Leaving voice is leaving the channel's call, and
//! coming back is joining it, for this user and for others. Push to talk
//! has none, and neither has a bot that comes or goes. A call on any server
//! online counts, as its voice plays. The rule reads the servers as the
//! apps show them, held through a drop included, so a drop the apps
//! never show plays nothing, and one shows as its hold ends.

use std::collections::HashSet;

use howl_client::{ChannelId, Cue, Server, ServerKey, Settings, UserId};

use crate::grace::Held;
use crate::scene::{self, Phase};

/// One server's call, as far as a cue tells it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Call {
    /// Online in the voice of a channel, with the other people in it.
    In {
        channel: ChannelId,
        others: HashSet<UserId>,
    },
    /// The link dropped; the room shows as last seen.
    Down,
}

impl Call {
    fn of(server: &Server) -> Option<Call> {
        match Phase::of(Some(server)) {
            Phase::Online => {
                let room = server.room.as_ref()?;
                let me = scene::me(room).filter(|m| m.in_voice)?;
                let others = (room.members.iter())
                    .filter(|m| m.channel == me.channel && m.id != me.id && m.in_voice && !m.bot)
                    .map(|m| m.id)
                    .collect();
                let channel = me.channel;
                Some(Call::In { channel, others })
            }
            // Only a call this user was in drops: one out of voice was
            // no call, and its return is none either.
            Phase::Retrying { room: true, .. } => {
                let room = server.room.as_ref()?;
                scene::in_voice(room).then_some(Call::Down)
            }
            _ => None,
        }
    }
}

/// The cue for one server's call going from `was` to `now`.
fn step(was: Option<&Call>, now: Option<&Call>) -> Option<Cue> {
    use Call::{Down, In};
    match (was, now) {
        // Joined, or back from a drop.
        (None | Some(Down), Some(In { .. })) => Some(Cue::Join),
        (Some(In { .. }), Some(Down)) => Some(Cue::Drop),
        (Some(_), None) => Some(Cue::Leave),
        (
            Some(In {
                channel: a,
                others: before,
            }),
            Some(In {
                channel: b,
                others: after,
            }),
        ) => {
            if a != b || !after.is_subset(before) {
                Some(Cue::Join)
            } else if !before.is_subset(after) {
                Some(Cue::Leave)
            } else {
                None
            }
        }
        (None | Some(Down), None | Some(Down)) => None,
    }
}

/// The cue for this user's own switches going from `was` to `now`. Sound
/// off also mutes, and sound on unmutes as it was: each plays its own cue
/// only.
fn switched(was: &Settings, now: &Settings) -> Option<Cue> {
    match (was.sound_off, now.sound_off) {
        (false, true) => Some(Cue::Deafen),
        (true, false) => Some(Cue::Undeafen),
        _ => match (was.muted, now.muted) {
            (false, true) => Some(Cue::Mute),
            (true, false) => Some(Cue::Unmute),
            _ => None,
        },
    }
}

/// What a cue compares, as the apps show it: each server's call, in the
/// servers' order, and this user's switches.
pub struct Heard {
    calls: Vec<(ServerKey, Option<Call>)>,
    settings: Option<Settings>,
}

impl Heard {
    pub fn of(servers: &[Server], held: &Held, settings: Option<&Settings>) -> Heard {
        let call = |s: &Server| Call::of(&held.shown(s.clone()));
        Heard {
            calls: servers.iter().map(|s| (s.key, call(s))).collect(),
            settings: settings.cloned(),
        }
    }

    fn call(&self, key: ServerKey) -> Option<&Call> {
        self.calls.iter().find(|(k, _)| *k == key)?.1.as_ref()
    }
}

/// The cue for the change from `was` to `now`, if any: this user's own
/// switch first, else the first call that changed, in the servers' order.
/// With 提示音 off none plays, and with the sound off only the cue that
/// turned it off.
pub fn cue(was: &Heard, now: &Heard) -> Option<Cue> {
    let own = (was.settings.as_ref().zip(now.settings.as_ref())).and_then(|(a, b)| switched(a, b));
    // A server removed while in a call comes last.
    let mut keys = (now.calls.iter().chain(&was.calls)).map(|(k, _)| *k);
    let call = keys.find_map(|k| step(was.call(k), now.call(k)));
    let settings = now.settings.as_ref()?;
    own.or(call)
        .filter(|&cue| settings.cues && (!settings.sound_off || cue == Cue::Deafen))
}

#[cfg(test)]
mod tests {
    use howl_client::{Failure, Status};

    use howl_client::Update;
    use nsh_core::element::Runtime;
    use nsh_core::element::reactive::Entered;

    use super::*;
    use crate::fixture::{self, Bare, member};
    use crate::live::Live;

    /// The core's blocks landing in `Live`, as the app's loop lands them.
    struct Cues {
        live: Live,
        _entered: Entered,
        _runtime: Runtime,
    }

    impl Default for Cues {
        fn default() -> Cues {
            let runtime = Runtime::default();
            Cues {
                _entered: runtime.enter(),
                live: Live::default(),
                _runtime: runtime,
            }
        }
    }

    impl Cues {
        fn hear(&mut self, blocks: &[Update], held: Option<&Held>) -> Option<Cue> {
            let was = self.live.heard();
            for block in blocks {
                self.live.apply(Bare(self.live), block.clone());
            }
            if let Some(held) = held {
                self.live.held.set(held.clone());
            }
            cue(&was, &self.live.heard())
        }
    }

    const A: ServerKey = ServerKey([1; 32]);
    const B: ServerKey = ServerKey([2; 32]);

    /// `key` with this user in `channel` and the others in theirs.
    fn server(key: ServerKey, status: Status, channel: u32, others: &[(u8, u32)]) -> Server {
        let members = std::iter::once(member(1, channel))
            .chain(others.iter().map(|&(id, c)| member(id, c)))
            .collect();
        fixture::server(key, status, Some(fixture::room(members)))
    }

    fn retrying() -> Status {
        Status::Retrying {
            attempt: 1,
            retry_at_ms: 1,
            error: Failure::Dropped,
        }
    }

    fn settings(muted: bool, sound_off: bool, cues: bool) -> Settings {
        Settings {
            muted,
            sound_off,
            cues,
            ..fixture::settings()
        }
    }

    /// What a run of server lists plays, one block each, after the
    /// settings: cues on, the sound on.
    fn heard(lists: Vec<Vec<Server>>) -> Vec<Option<Cue>> {
        let mut cues = Cues::default();
        assert_eq!(
            cues.hear(&[Update::Settings(settings(false, false, true))], None),
            None
        );
        let lists: Vec<_> = lists.into_iter().map(Update::Servers).collect();
        assert!(!lists.is_empty());
        lists
            .iter()
            .map(|l| cues.hear(std::slice::from_ref(l), None))
            .collect()
    }

    #[test]
    fn joining_moving_and_leaving_play_join_and_leave() {
        let off = Server {
            status: Status::Off,
            room: None,
            ..server(A, Status::Off, 1, &[])
        };
        let connecting = Server {
            status: Status::Connecting { attempt: 0 },
            room: None,
            ..off.clone()
        };
        let lobby = server(A, Status::Online, 1, &[(2, 1)]);
        let game = server(A, Status::Online, 2, &[(2, 1)]);
        assert_eq!(
            heard(vec![
                vec![off.clone()],
                vec![connecting],
                vec![lobby.clone()],
                vec![lobby],
                vec![game],
                vec![off],
            ]),
            [
                None,
                None,
                Some(Cue::Join),
                None,
                Some(Cue::Join),
                Some(Cue::Leave)
            ]
        );
    }

    #[test]
    fn someone_coming_or_going_in_this_channel_plays_and_elsewhere_does_not() {
        let here = |others: &[(u8, u32)]| vec![server(A, Status::Online, 1, others)];
        assert_eq!(
            heard(vec![
                here(&[]),
                here(&[(2, 1)]),
                here(&[(2, 1), (3, 2)]),
                here(&[(2, 2), (3, 2)]),
                here(&[(2, 2), (3, 1)]),
                here(&[(2, 2)]),
            ]),
            [
                Some(Cue::Join),
                Some(Cue::Join),
                None,
                Some(Cue::Leave),
                Some(Cue::Join),
                Some(Cue::Leave)
            ]
        );
    }

    /// A bot that comes into this user's channel or leaves it plays
    /// nothing; a person beside it still does.
    #[test]
    fn a_bot_coming_or_going_plays_nothing() {
        let here = |others: &[(u8, u32)], bots: &[u8]| {
            let mut s = server(A, Status::Online, 1, others);
            let room = s.room.as_mut().unwrap();
            room.members
                .extend(bots.iter().map(|&n| fixture::bot(n, 1)));
            vec![s]
        };
        assert_eq!(
            heard(vec![
                here(&[], &[]),
                here(&[], &[5]),
                here(&[(2, 1)], &[5]),
                here(&[(2, 1)], &[]),
                here(&[], &[6]),
            ]),
            [
                Some(Cue::Join),
                None,
                Some(Cue::Join),
                None,
                Some(Cue::Leave)
            ]
        );
    }

    /// Leaving voice is leaving the channel's call, and coming back is
    /// joining it, for this user and for someone else in it. Out of voice,
    /// no one's coming or going plays.
    #[test]
    fn leaving_voice_plays_leave_and_coming_back_plays_join() {
        let with = |me: bool, bob: bool, others: &[(u8, u32)]| {
            let mut s = server(A, Status::Online, 1, others);
            for m in &mut s.room.as_mut().unwrap().members {
                m.in_voice = if m.id == fixture::ME { me } else { bob };
            }
            s.voice = me;
            vec![s]
        };
        assert_eq!(
            heard(vec![
                with(true, true, &[(2, 1)]),
                with(true, false, &[(2, 1)]),
                with(true, true, &[(2, 1)]),
                with(false, true, &[(2, 1)]),
                with(false, true, &[(2, 1), (3, 1)]),
                with(true, true, &[(2, 1), (3, 1)]),
            ]),
            [
                Some(Cue::Join),
                Some(Cue::Leave),
                Some(Cue::Join),
                Some(Cue::Leave),
                None,
                Some(Cue::Join)
            ]
        );
    }

    #[test]
    fn a_drop_the_apps_show_plays_drop_and_its_end_plays_join() {
        let online = server(A, Status::Online, 2, &[(2, 2)]);
        let down = server(A, retrying(), 2, &[(2, 2)]);
        let back_in_lobby = server(A, Status::Online, 1, &[]);
        assert_eq!(
            heard(vec![
                vec![online.clone()],
                vec![down.clone()],
                vec![down.clone()],
                vec![online.clone()],
                vec![down],
                vec![back_in_lobby],
            ]),
            [
                Some(Cue::Join),
                Some(Cue::Drop),
                None,
                Some(Cue::Join),
                Some(Cue::Drop),
                Some(Cue::Join)
            ]
        );
    }

    /// A link out of voice that drops and comes back plays nothing, while
    /// another server's call plays on: it was no call.
    #[test]
    fn a_drop_out_of_voice_plays_nothing() {
        let out = |status| {
            let mut s = server(A, status, 1, &[(2, 1)]);
            fixture::leave_voice(&mut s);
            s
        };
        let call = server(B, Status::Online, 1, &[]);
        assert_eq!(
            heard(vec![
                vec![out(Status::Online), call.clone()],
                vec![out(retrying()), call.clone()],
                vec![out(Status::Online), call],
            ]),
            [Some(Cue::Join), None, None]
        );
    }

    /// A drop held through its grace shows online, so it plays nothing,
    /// nor does a link back within the hold. A hold that ends with the
    /// link down plays Drop, and the link back then plays Join.
    #[test]
    fn a_held_drop_plays_nothing_until_its_hold_ends() {
        let held = Held([A].into());
        let free = Held::default();
        let online = server(A, Status::Online, 2, &[(2, 2)]);
        let down = server(A, retrying(), 2, &[(2, 2)]);
        let mut cues = Cues::default();
        cues.hear(&[Update::Settings(settings(false, false, true))], None);
        let mut hear = |server: Option<&Server>, held: Option<&Held>| {
            let blocks: Vec<_> = (server.into_iter())
                .map(|s| Update::Servers(vec![s.clone()]))
                .collect();
            cues.hear(&blocks, held)
        };
        assert_eq!(hear(Some(&online), None), Some(Cue::Join));
        assert_eq!(hear(Some(&down), Some(&held)), None, "held");
        assert_eq!(hear(Some(&down), None), None, "still held");
        assert_eq!(hear(Some(&online), Some(&free)), None, "back in time");
        assert_eq!(hear(Some(&down), Some(&held)), None, "held again");
        assert_eq!(hear(None, Some(&free)), Some(Cue::Drop), "the hold ends");
        assert_eq!(hear(Some(&online), None), Some(Cue::Join));
    }

    #[test]
    fn leaving_a_call_on_its_way_back_or_removing_its_server_plays_leave() {
        let online = server(A, Status::Online, 1, &[]);
        let down = server(A, retrying(), 1, &[]);
        let refused = Server {
            status: Status::Refused(howl_client::Refusal::Removed),
            room: None,
            ..online.clone()
        };
        assert_eq!(
            heard(vec![vec![online.clone()], vec![down], vec![refused]])[2],
            Some(Cue::Leave)
        );
        let other = server(B, Status::Online, 1, &[]);
        assert_eq!(
            heard(vec![vec![online, other.clone()], vec![other]])[1],
            Some(Cue::Leave)
        );
    }

    #[test]
    fn switches_play_their_own_cue_and_sound_off_hides_the_rest() {
        let mut cues = Cues::default();
        let mut hear = |muted, sound_off, servers: Vec<Server>| {
            cues.hear(
                &[
                    Update::Settings(settings(muted, sound_off, true)),
                    Update::Servers(servers),
                ],
                None,
            )
        };
        let alone = || vec![server(A, Status::Online, 1, &[])];
        let with = |id| vec![server(A, Status::Online, 1, &[(id, 1)])];
        assert_eq!(hear(false, false, vec![]), None, "the first settings");
        assert_eq!(hear(false, false, alone()), Some(Cue::Join));
        assert_eq!(hear(true, false, with(2)), Some(Cue::Mute), "own first");
        assert_eq!(hear(false, false, with(2)), Some(Cue::Unmute));
        assert_eq!(hear(true, true, with(2)), Some(Cue::Deafen), "not Mute");
        assert_eq!(hear(true, true, with(3)), None, "deafened");
        assert_eq!(hear(true, true, alone()), None, "deafened");
        assert_eq!(hear(false, false, alone()), Some(Cue::Undeafen));
    }

    #[test]
    fn with_cues_off_nothing_plays() {
        let mut cues = Cues::default();
        let off = |muted| Update::Settings(settings(muted, false, false));
        let online = Update::Servers(vec![server(A, Status::Online, 1, &[])]);
        assert_eq!(cues.hear(&[off(false)], None), None);
        assert_eq!(cues.hear(&[online], None), None);
        assert_eq!(cues.hear(&[off(true)], None), None);
        // Turned on, the next change plays.
        let on = Update::Settings(settings(false, false, true));
        assert_eq!(cues.hear(&[on], None), Some(Cue::Unmute));
    }
}
