//! What the user typed in each conversation and has not sent. A draft
//! belongs to the place it was written. Each version of it goes to the
//! core once, and the draft leaves only once the core kept that version
//! as a message.

use std::collections::HashMap;

use howl_client::{ChannelId, NotSent, Sent, Server, ServerKey, chat_text};

use crate::language::Word;
use crate::scene::{self, Phase};
use crate::strings;

/// A conversation: a server and this user's channel there.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    pub server: ServerKey,
    pub channel: ChannelId,
}

impl Place {
    /// Where this user is, or goes, on `server` while its room shows:
    /// the conversation its chat shows. The core takes a message there
    /// only once the server holds the user in it.
    pub fn of(server: &Server) -> Option<Place> {
        let room = server.room.as_ref()?;
        if !Phase::of(Some(server)).shows_room() {
            return None;
        }
        let channel = scene::destination(room)?;
        room.channel(channel)?;
        Some(Place {
            server: server.key,
            channel,
        })
    }

    pub(crate) fn saved_in(&self, servers: &[Server]) -> bool {
        servers.iter().any(|s| s.key == self.server)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Draft {
    text: String,
    /// Each edit makes a new version, even of the same text.
    version: u64,
    /// The version on its way to the core, until the core answers.
    sending: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Drafts {
    all: HashMap<Place, Draft>,
    edits: u64,
}

/// One version of a draft on its way to the core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sending {
    pub(crate) at: Place,
    pub(crate) text: String,
    version: u64,
}

/// The core's answer to a draft sent: it kept it as a message, or why
/// not.
#[derive(Debug)]
pub struct Answer {
    pub(crate) sent: Sending,
    pub(crate) kept: Sent,
}

/// Whether the core would take `text` as a message, as the send key
/// shows: the core, not the field, decides what of it goes.
pub fn sendable(text: &str) -> Sent {
    chat_text(text).map(drop)
}

/// What shows under the field while the draft cannot go: nothing while
/// it is empty, which is no fault of the user's.
pub fn draft_line(text: &str) -> Option<Word> {
    match sendable(text) {
        Ok(()) | Err(NotSent::Empty) => None,
        Err(why) => Some(unsent_line(why)),
    }
}

/// Why a message the user sent went nowhere, as the core said.
pub fn unsent_line(why: NotSent) -> Word {
    match why {
        NotSent::NotHere => strings::NOT_HERE,
        NotSent::Empty => strings::MESSAGE_EMPTY,
        NotSent::TooLong => strings::MESSAGE_TOO_LONG,
        NotSent::EmptyFile => strings::FILE_EMPTY,
        NotSent::TooLarge => strings::FILE_TOO_LARGE,
        NotSent::BadName => strings::FILE_BAD_NAME,
        NotSent::Unreadable => strings::FILE_UNREADABLE,
        NotSent::NotSaved => strings::FILE_NOT_SAVED,
    }
}

impl Drafts {
    pub fn get(&self, at: &Place) -> &str {
        self.all.get(at).map_or("", |d| d.text.as_str())
    }

    /// The user's edit: a new version, so a text typed again after it was
    /// sent goes again. Unchanged text keeps the current version so a
    /// redundant change event cannot re-enable a version already in flight.
    pub fn write(&mut self, at: Place, text: &str) {
        if self.get(&at) == text {
            return;
        }
        self.edits += 1;
        if text.is_empty() {
            self.all.remove(&at);
            return;
        }
        let draft = self.all.entry(at).or_insert(Draft {
            text: String::new(),
            version: 0,
            sending: None,
        });
        draft.text = text.to_owned();
        draft.version = self.edits;
    }

    /// The draft at `at` to send, unless there is none or this version is
    /// on its way already.
    pub(crate) fn submit(&mut self, at: &Place) -> Option<Sending> {
        let draft = self.all.get_mut(at)?;
        if draft.sending == Some(draft.version) {
            return None;
        }
        draft.sending = Some(draft.version);
        Some(Sending {
            at: at.clone(),
            text: draft.text.clone(),
            version: draft.version,
        })
    }

    /// The core answered: a version it kept leaves, unless the user typed
    /// on since; a version it refused stays, to send again.
    pub fn answer(&mut self, answer: Answer) {
        let Answer { sent, kept } = answer;
        let Some(draft) = self.all.get_mut(&sent.at) else {
            return;
        };
        if draft.sending == Some(sent.version) {
            draft.sending = None;
        }
        if kept.is_ok() && draft.version == sent.version {
            self.all.remove(&sent.at);
        }
    }

    /// Whether a draft belongs to a server `servers` no longer holds.
    pub fn outlives(&self, servers: &[Server]) -> bool {
        self.all.keys().any(|at| !at.saved_in(servers))
    }

    /// Drops the drafts of servers `servers` no longer holds. Leaving a
    /// server or closing its chat keeps them.
    pub fn retain(&mut self, servers: &[Server]) {
        self.all.retain(|at, _| at.saved_in(servers));
    }
}

#[cfg(test)]
mod tests {
    use howl_client::{Room, Status};

    use super::*;
    use crate::fixture;

    fn server(channels: &[&str], mine: u32) -> Server {
        let room = Room {
            version: howl_client::VERSION,
            channels: fixture::channels(channels),
            ..fixture::room(vec![fixture::member(1, mine)])
        };
        fixture::server(ServerKey([1; 32]), Status::Online, Some(room))
    }

    #[test]
    fn a_draft_stays_with_its_channel_when_the_server_reorders_them() {
        let mut drafts = Drafts::default();
        let lobby = Place::of(&server(&["大厅", "游戏"], 1)).unwrap();
        drafts.write(lobby, "给大厅的话");
        let moved = Place::of(&server(&["游戏", "大厅"], 2)).unwrap();
        assert_eq!(drafts.get(&moved), "", "游戏 now sits where 大厅 was");
        let lobby = Place::of(&server(&["游戏", "大厅"], 1)).unwrap();
        assert_eq!(drafts.get(&lobby), "给大厅的话");
        let mut off = server(&["大厅"], 1);
        off.status = Status::Off;
        assert_eq!(Place::of(&off), None, "no room shows");
    }

    /// A move on its way takes the field to the channel it goes to, whose
    /// chat shows.
    #[test]
    fn the_draft_shown_is_the_one_of_the_channel_a_move_goes_to() {
        let mut going = server(&["大厅", "游戏"], 1);
        going.room.as_mut().unwrap().going = Some(ChannelId(2));
        assert_eq!(Place::of(&going).unwrap().channel, ChannelId(2));
    }

    fn answer(sent: Sending, kept: bool) -> Answer {
        let kept = if kept { Ok(()) } else { Err(NotSent::NotHere) };
        Answer { sent, kept }
    }

    /// The send key follows the core's rule for the text: indented code
    /// goes, white space alone does not, and a draft over the bound says
    /// so while it shows.
    #[test]
    fn the_send_key_and_its_line_follow_the_cores_rule() {
        assert_eq!(sendable("    cargo test"), Ok(()));
        assert_eq!(sendable("a\tb"), Ok(()));
        assert_eq!(sendable(" \n "), Err(NotSent::Empty));
        let long = "a".repeat(howl_client::MAX_CHAT_CHARS + 1);
        assert_eq!(sendable(&long), Err(NotSent::TooLong));
        assert_eq!(draft_line(""), None);
        assert_eq!(draft_line(&long), Some(strings::MESSAGE_TOO_LONG));
    }

    /// The words say the bound the core keeps.
    #[test]
    fn the_line_for_a_long_message_names_max_chat_chars() {
        let max = howl_client::MAX_CHAT_CHARS.to_string();
        assert!(strings::MESSAGE_TOO_LONG.get().contains(&max), "{max}");
    }

    #[test]
    fn a_version_waiting_for_its_answer_never_goes_twice() {
        let mut drafts = Drafts::default();
        let at = Place::of(&server(&["大厅"], 1)).unwrap();
        assert_eq!(drafts.submit(&at), None, "nothing written");
        drafts.write(at.clone(), "好的");
        let first = drafts.submit(&at).unwrap();
        assert_eq!(first.text, "好的");
        // A redundant write of the same text keeps the in-flight version.
        drafts.write(at.clone(), "好的");
        assert_eq!(drafts.submit(&at), None, "the same version waits");
        drafts.answer(answer(first, true));
        assert_eq!(drafts.get(&at), "");
        // The same words typed again are a new message.
        drafts.write(at.clone(), "好的");
        assert!(drafts.submit(&at).is_some());
    }

    #[test]
    fn a_draft_goes_only_when_the_version_kept_is_still_the_draft() {
        let mut drafts = Drafts::default();
        let at = Place::of(&server(&["大厅"], 1)).unwrap();
        drafts.write(at.clone(), "好的");
        let sent = drafts.submit(&at).unwrap();
        drafts.write(at.clone(), "好的，马上");
        drafts.answer(answer(sent, true));
        assert_eq!(drafts.get(&at), "好的，马上", "typed on while sending");
        let refused = drafts.submit(&at).unwrap();
        drafts.answer(answer(refused, false));
        assert_eq!(drafts.get(&at), "好的，马上", "the core refused it");
        let again = drafts.submit(&at).expect("a refused version goes again");
        drafts.answer(answer(again, true));
        assert_eq!(drafts.get(&at), "");
    }

    #[test]
    fn a_removed_server_takes_its_drafts() {
        let mut drafts = Drafts::default();
        let saved = server(&["大厅"], 1);
        drafts.write(Place::of(&saved).unwrap(), "留着");
        assert!(!drafts.outlives(std::slice::from_ref(&saved)));
        drafts.retain(std::slice::from_ref(&saved));
        assert_eq!(drafts.get(&Place::of(&saved).unwrap()), "留着");
        assert!(drafts.outlives(&[]));
        drafts.retain(&[]);
        assert_eq!(drafts.get(&Place::of(&saved).unwrap()), "");
    }

    #[test]
    fn one_of_two_servers_removed_takes_only_its_own_drafts() {
        let mut drafts = Drafts::default();
        let gone = server(&["大厅"], 1);
        let mut kept = server(&["大厅"], 1);
        kept.key = ServerKey([2; 32]);
        let (here, there) = (Place::of(&gone).unwrap(), Place::of(&kept).unwrap());
        drafts.write(here.clone(), "杭州原稿");
        drafts.write(there.clone(), "上海草稿");
        drafts.retain(&[gone, kept.clone()]);
        assert_eq!(
            (drafts.get(&here), drafts.get(&there)),
            ("杭州原稿", "上海草稿")
        );
        assert!(drafts.outlives(std::slice::from_ref(&kept)));
        drafts.retain(std::slice::from_ref(&kept));
        assert_eq!(drafts.get(&here), "", "added again, it starts empty");
        assert_eq!(drafts.get(&there), "上海草稿");
    }
}
