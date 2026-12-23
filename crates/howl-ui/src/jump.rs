//! A press on a quote: the chat's list goes to the message it quotes, and
//! that message flashes. For one older than the messages held, page after
//! page comes until it is there, unless the user scrolls, another chat
//! shows or a page brings nothing older first.

use std::time::Duration;

use nsh_core::prelude::*;

use crate::core::{ChannelId, Chat, Older, ServerKey};
use crate::live::Live;
use crate::scene::{self, Phase};
use crate::task::owned;
use crate::theme;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum At {
    #[default]
    Idle,
    /// On the way to the message `seq` of `chat`.
    Seeking {
        chat: (ServerKey, ChannelId),
        seq: u64,
        /// The chat held it at the press: it is near enough to scroll to in
        /// view of the user.
        near: bool,
        /// The oldest line held while a page was on its way.
        before: Option<u64>,
    },
    /// The list goes to the message `seq`, which flashes.
    Found { seq: u64, near: bool },
}

/// What brings the list nearer to a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The chat holds it.
    Here,
    /// Ask for the page before the oldest message.
    Page,
    /// A page is on its way.
    Wait,
    /// It cannot come: recalled, forgotten by the server, or the link is
    /// down.
    Never,
}

impl Step {
    fn to(seq: u64, chat: &Chat, online: bool) -> Step {
        if let Some(m) = chat.messages.iter().find(|m| m.seq == Some(seq)) {
            return match m.recalled {
                None => Step::Here,
                Some(_) => Step::Never,
            };
        }
        if !online || scene::oldest(chat).is_none_or(|oldest| oldest <= seq) {
            return Step::Never;
        }
        match chat.older {
            Older::More => Step::Page,
            Older::Loading => Step::Wait,
            Older::Start => Step::Never,
        }
    }
}

/// Where the list of the chat in view goes for a press on a quote. The
/// list follows `landing`, and each message `flashes`.
#[derive(Clone, Copy)]
pub struct Jump {
    live: Live,
    at: Signal<At>,
}

impl Jump {
    /// The one of a list that shows the chat of `server`. It goes with the
    /// view that makes it.
    pub fn new(live: Live, server: impl Fn() -> Option<ServerKey> + 'static) -> Jump {
        let at = signal(At::Idle);
        effect(move || {
            let At::Seeking {
                chat,
                seq,
                near,
                before,
            } = at.get()
            else {
                return;
            };
            let key = server().filter(|k| *k == chat.0);
            let online = (live.servers).with(|all| {
                let server = all.iter().find(|s| Some(s.key) == key);
                Phase::of(server) == Phase::Online
            });
            let step = key.and_then(|key| {
                live.chats.with(|all| {
                    let held = all.get(&key).filter(|c| c.channel == chat.1)?;
                    Some((Step::to(seq, held, online), scene::oldest(held)))
                })
            });
            match step {
                Some((Step::Here, _)) => at.set(At::Found { seq, near }),
                // The page that came brought no older message, or none came:
                // the same one would do no more.
                Some((Step::Page, oldest)) if oldest == before => at.set(At::Idle),
                Some((Step::Page, _)) => live.ask_older(key),
                Some((Step::Wait, oldest)) if oldest != before => at.set(At::Seeking {
                    chat,
                    seq,
                    near,
                    before: oldest,
                }),
                Some((Step::Wait, _)) => {}
                Some((Step::Never, _)) | None => at.set(At::Idle),
            }
        });
        effect(move || {
            if matches!(at.get(), At::Found { .. }) {
                owned(async move {
                    timer(Duration::from_millis(theme::DURATION_FLASH as u64)).await;
                    at.set(At::Idle);
                });
            }
        });
        Jump { live, at }
    }

    /// The user pressed a quote of the message `seq` in the chat of
    /// `server`.
    pub fn to(self, server: ServerKey, seq: u64) {
        let seeking = self.live.chats.with_untracked(|all| {
            let chat = all.get(&server)?;
            Some(At::Seeking {
                chat: (server, chat.channel),
                seq,
                near: chat.messages.iter().any(|m| m.seq == Some(seq)),
                before: None,
            })
        });
        self.at.set(seeking.unwrap_or_default());
    }

    /// The user scrolls: pages asked for take them nowhere.
    pub fn stop(self) {
        if matches!(self.at.get_untracked(), At::Seeking { .. }) {
            self.at.set(At::Idle);
        }
    }

    /// The message the list goes to now, and whether by a scroll in view
    /// of the user rather than at once.
    pub fn landing(self) -> Option<(u64, bool)> {
        match self.at.get() {
            At::Found { seq, near } => Some((seq, near)),
            At::Idle | At::Seeking { .. } => None,
        }
    }

    /// Whether the message `seq` shows that the list came to it.
    pub fn flashes(self, seq: Option<u64>) -> bool {
        seq.is_some() && self.landing().map(|(at, _)| at) == seq
    }
}

#[cfg(test)]
mod tests {
    use howl_client::{Message, RecalledBy, Status, Update};
    use nsh_core::element::Runtime;

    use super::*;
    use crate::fixture::{self, Bare};

    const KEY: ServerKey = ServerKey([7; 32]);

    /// A chat of messages 4 and 5 with more before them, on a server that
    /// is online, and a jump over it.
    fn with_jump(f: impl FnOnce(Live, Jump)) {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let live = Live::default();
        let room = fixture::room(vec![fixture::member(1, 1)]);
        let server = fixture::server(KEY, Status::Online, Some(room));
        live.apply(Bare(live), Update::Servers(vec![server]));
        shows(live, chat(&[4, 5], Older::More));
        f(live, Jump::new(live, || Some(KEY)));
    }

    fn shows(live: Live, chat: Chat) {
        let chat = Some(chat);
        live.apply(Bare(live), Update::Chat { server: KEY, chat });
    }

    fn landing(jump: Jump) -> Option<(u64, bool)> {
        untracked(|| jump.landing())
    }

    #[test]
    fn a_jump_lands_once_its_page_is_there() {
        with_jump(|live, jump| {
            jump.to(KEY, 5);
            assert_eq!(landing(jump), Some((5, true)), "in view of the user");
            jump.to(KEY, 2);
            assert_eq!(landing(jump), None, "not held yet");
            shows(live, chat(&[4, 5], Older::Loading));
            assert_eq!(landing(jump), None, "on its way");
            shows(live, chat(&[3, 4, 5], Older::More));
            assert_eq!(landing(jump), None, "one page is not enough");
            shows(live, chat(&[1, 2, 3, 4, 5], Older::Start));
            assert_eq!(landing(jump), Some((2, false)), "from far away");
            assert!(untracked(|| jump.flashes(Some(2)) && !jump.flashes(Some(4))));
        });
    }

    /// A user who scrolls on their own is not pulled away once the page
    /// lands, nor is one who went to another channel and back.
    #[test]
    fn a_jump_ends_as_the_user_scrolls_or_another_chat_shows() {
        let page = || chat(&[1, 2, 3, 4, 5], Older::Start);
        with_jump(|live, jump| {
            jump.to(KEY, 2);
            jump.stop();
            shows(live, page());
            assert_eq!(landing(jump), None, "scrolled");
        });
        with_jump(|live, jump| {
            jump.to(KEY, 2);
            let channel = ChannelId(2);
            shows(live, Chat { channel, ..page() });
            shows(live, page());
            assert_eq!(landing(jump), None, "another channel showed");
        });
        with_jump(|_, jump| {
            jump.to(KEY, 5);
            jump.stop();
            assert_eq!(landing(jump), Some((5, true)), "it is there already");
        });
    }

    /// A page that fails, or brings none, ends the jump: the same page
    /// would come to nothing again. The next press asks anew.
    #[test]
    fn a_jump_ends_once_a_page_brings_no_older_message() {
        with_jump(|live, jump| {
            jump.to(KEY, 2);
            shows(live, chat(&[4, 5], Older::Loading));
            shows(live, chat(&[3, 4, 5], Older::More));
            shows(live, chat(&[3, 4, 5], Older::Loading));
            // A message that comes meanwhile is no page.
            shows(live, chat(&[3, 4, 5, 6], Older::Loading));
            shows(live, chat(&[3, 4, 5, 6], Older::More));
            shows(live, chat(&[1, 2, 3, 4, 5, 6], Older::Start));
            assert_eq!(landing(jump), None, "it failed, so the user stays");
            jump.to(KEY, 2);
            assert_eq!(landing(jump), Some((2, true)));
        });
    }

    fn chat(seqs: &[i64], older: Older) -> Chat {
        Chat {
            channel: ChannelId(1),
            messages: seqs.iter().map(|&s| fixture::message(s, 2)).collect(),
            older,
            events: Vec::new(),
        }
    }

    #[test]
    fn a_message_held_is_there_also_offline() {
        let held = chat(&[4, 5], Older::More);
        assert_eq!(Step::to(4, &held, true), Step::Here);
        assert_eq!(Step::to(4, &held, false), Step::Here);
    }

    /// One before the oldest held comes with its page, asked for once.
    #[test]
    fn an_older_message_is_paged_for() {
        assert_eq!(Step::to(2, &chat(&[4, 5], Older::More), true), Step::Page);
        assert_eq!(
            Step::to(2, &chat(&[4, 5], Older::Loading), true),
            Step::Wait
        );
    }

    #[test]
    fn a_message_that_cannot_come_is_not_waited_for() {
        let never = |seq, chat: &Chat, online| {
            assert_eq!(Step::to(seq, chat, online), Step::Never);
        };
        never(2, &chat(&[4, 5], Older::Start), true);
        never(2, &chat(&[4, 5], Older::More), false);
        never(4, &chat(&[3, 5], Older::More), true);
        let mut recalled = chat(&[4, 5], Older::More);
        recalled.messages[0] = Message {
            recalled: Some(RecalledBy::Author),
            ..recalled.messages[0].clone()
        };
        never(4, &recalled, true);
    }
}
