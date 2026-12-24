//! What the user typed in each conversation and has not sent. A draft
//! belongs to the place it was written. Each version of it goes to the
//! core once, and the draft leaves only once the core kept that version
//! as a message. The core also keeps each draft for the next start, as
//! `Told` tells it.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use howl_client::{
    ChannelId, Draft as Kept, Invoke, NotSent, Recalled, Sent, Server, ServerKey, chat_text,
    command_char, invoked,
};

use crate::scene::{self, Original, Phase};
use crate::strings;

/// A conversation: a server and a channel there.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    pub server: ServerKey,
    pub channel: ChannelId,
}

impl Place {
    /// The conversation the chat of `server` shows while its room shows
    /// (`scene::viewed`), in voice or out of it. A message goes there as
    /// `scene::can_post` tells.
    pub fn of(server: &Server) -> Option<Place> {
        let room = server.room.as_ref()?;
        if !Phase::of(Some(server)).shows_room() {
            return None;
        }
        let channel = scene::viewed(room)?;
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

/// Where the composer of `at` puts the focus and the caret next: a
/// command of a bot's card went into its draft, or the user picked the
/// message it answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fill {
    pub at: Place,
    /// In UTF-16 units, as the field counts.
    pub caret: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Draft {
    text: String,
    /// The bot command the user picked, kept while the text starts with
    /// its name, as `invoked` reads it.
    command: Option<Invoke>,
    /// As `Drafts::as_typed`.
    as_typed: bool,
    /// The message it answers. A draft of a reply alone, with no text yet,
    /// stays.
    reply: Option<Original>,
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

impl Draft {
    fn kept(&self) -> Kept {
        Kept {
            text: self.text.clone(),
            command: self.command.clone(),
            reply: self.reply.as_ref().map(Original::quote),
        }
    }
}

/// What the core was last told to keep of each draft. `None` for one that
/// went to the core to send: it keeps the draft or drops it with the
/// message, whichever its answer says.
#[derive(Default)]
pub(crate) struct Told(HashMap<Place, Option<Kept>>);

impl Told {
    /// What to tell the core now, so it keeps `drafts` as they are, with
    /// `None` for a draft gone. A version on its way to the core is not
    /// told: after the core took it, that would bring back a text sent.
    pub(crate) fn changes(&mut self, drafts: &Drafts) -> Vec<(Place, Option<Kept>)> {
        let mut changes = Vec::new();
        self.0.retain(|at, _| {
            let there = drafts.all.contains_key(at);
            if !there {
                changes.push((at.clone(), None));
            }
            there
        });
        for (at, draft) in &drafts.all {
            if draft.sending == Some(draft.version) {
                self.0.insert(at.clone(), None);
                continue;
            }
            let now = Some(draft.kept());
            if self.0.get(at) != Some(&now) {
                self.0.insert(at.clone(), now.clone());
                changes.push((at.clone(), now));
            }
        }
        changes
    }
}

/// One version of a draft on its way to the core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sending {
    pub(crate) at: Place,
    pub(crate) text: String,
    pub(crate) command: Option<Invoke>,
    /// The message it answers, which the draft answers no more.
    pub(crate) reply: Option<Original>,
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
pub(crate) fn sendable(text: &str) -> Sent {
    chat_text(text).map(drop)
}

/// What shows under the field while the draft cannot go: nothing while
/// it is empty, which is no fault of the user's.
pub fn draft_line(text: &str) -> Option<String> {
    match sendable(text) {
        Ok(()) | Err(NotSent::Empty) => None,
        Err(why) => Some(unsent_line(why)),
    }
}

/// Why a message the user sent went nowhere, as the core said.
pub fn unsent_line(why: NotSent) -> String {
    let word = match why {
        NotSent::TooLarge { max } => return strings::file_too_large(&strings::file_size(max)),
        NotSent::ImageTooLarge => strings::IMAGE_TOO_LARGE,
        NotSent::NotHere => strings::NOT_HERE,
        NotSent::Empty => strings::MESSAGE_EMPTY,
        NotSent::TooLong => strings::MESSAGE_TOO_LONG,
        NotSent::EmptyFile => strings::FILE_EMPTY,
        NotSent::BadName => strings::FILE_BAD_NAME,
        NotSent::Unreadable => strings::FILE_UNREADABLE,
        NotSent::NotSaved => strings::FILE_NOT_SAVED,
    };
    word.get().to_owned()
}

impl Drafts {
    pub fn get(&self, at: &Place) -> &str {
        self.all.get(at).map_or("", |d| d.text.as_str())
    }

    /// Takes in the drafts the last run kept. Where the user wrote one
    /// since, theirs stays.
    pub(crate) fn load(&mut self, kept: Vec<(ServerKey, ChannelId, Kept)>) {
        for (server, channel, kept) in kept {
            if let Entry::Vacant(free) = self.all.entry(Place { server, channel }) {
                self.edits += 1;
                free.insert(Draft {
                    as_typed: kept.text.starts_with('/'),
                    text: kept.text,
                    command: kept.command,
                    reply: kept.reply.and_then(Original::quoted),
                    version: self.edits,
                    sending: None,
                });
            }
        }
    }

    /// The bot command the user picked for the draft at `at`.
    pub fn picked(&self, at: &Place) -> Option<&Invoke> {
        self.all.get(at)?.command.as_ref()
    }

    /// Whether the system corrects none of the draft at `at`: from a `/`
    /// at its start, where a bot command begins, until it is empty again.
    /// An Android keyboard starts anew as this changes, which would leave
    /// the first letter of the pinyin it composes as a letter. So it
    /// changes with the `/` and the last character gone, and not with the
    /// letters after the `/`, or written before it or in its place.
    pub(crate) fn as_typed(&self, at: &Place) -> bool {
        self.all.get(at).is_some_and(|d| d.as_typed)
    }

    /// The message the draft at `at` answers.
    pub fn reply(&self, at: &Place) -> Option<&Original> {
        self.all.get(at)?.reply.as_ref()
    }

    /// The user picked the message the draft at `at` answers, in place of
    /// any other, or none: a new version of the same text.
    pub fn answers(&mut self, at: Place, original: Option<Original>) {
        if self.reply(&at) == original.as_ref() {
            return;
        }
        self.edits += 1;
        let draft = self.all.entry(at.clone()).or_default();
        draft.reply = original;
        draft.version = self.edits;
        self.tidy(&at);
    }

    /// Takes the message the draft at `at` answers, for what the user sends
    /// there now: nothing sent after it answers that message too. The text
    /// of the draft stays.
    pub(crate) fn take_reply(&mut self, at: &Place) -> Option<Original> {
        let taken = self.all.get_mut(at)?.reply.take();
        self.tidy(at);
        taken
    }

    /// What took `reply` from the draft at `at` went nowhere: the draft
    /// answers it again, unless it answers another by now.
    pub(crate) fn give_back(&mut self, at: &Place, reply: Option<Original>) {
        if let Some(original) = reply {
            let draft = self.all.entry(at.clone()).or_default();
            draft.reply.get_or_insert(original);
        }
    }

    /// Drops what each draft on `server` answers that is one of `which`.
    /// The version stays: a draft on its way still leaves with the core's
    /// answer.
    pub(crate) fn recalled(&mut self, server: ServerKey, which: &Recalled) {
        for at in self.answering(server, which) {
            if let Some(draft) = self.all.get_mut(&at) {
                draft.reply = None;
            }
            self.tidy(&at);
        }
    }

    /// Where on `server` a draft answers one of `which`.
    pub(crate) fn answering(&self, server: ServerKey, which: &Recalled) -> Vec<Place> {
        (self.all.iter())
            .filter(|(at, d)| {
                at.server == server
                    && (d.reply.as_ref()).is_some_and(|o| which.takes(at.channel, o.seq))
            })
            .map(|(at, _)| at.clone())
            .collect()
    }

    /// Forgets the draft at `at` if nothing is left of it.
    fn tidy(&mut self, at: &Place) {
        if (self.all.get(at)).is_some_and(|d| d.text.is_empty() && d.reply.is_none()) {
            self.all.remove(at);
        }
    }

    /// The user's edit: a new version, so a text typed again after it was
    /// sent goes again. Unchanged text keeps the current version so a
    /// redundant change event cannot re-enable a version already in flight.
    /// An edit that takes the picked command's name from the start drops
    /// the pick, for good.
    pub fn write(&mut self, at: Place, text: &str) {
        if self.get(&at) == text {
            return;
        }
        self.edits += 1;
        let draft = self.all.entry(at.clone()).or_default();
        draft.text = text.to_owned();
        draft.as_typed = text.starts_with('/') || draft.as_typed && !text.is_empty();
        draft.version = self.edits;
        let named = |c: &Invoke| invoked(text).is_some_and(|(name, _)| name == c.name);
        draft.command = draft.command.take().filter(named);
        self.tidy(&at);
    }

    /// The user picked bot command `invoke`, from the `/` list or a bot's
    /// card: the draft at `at` starts with `/` and its name and a space, in
    /// place of the command it started with, and the message goes to that
    /// bot. Returns the caret, after the space.
    pub fn command(&mut self, at: Place, invoke: Invoke) -> usize {
        let (text, caret) = with_command(self.get(&at), &invoke.name);
        self.write(at.clone(), &text);
        let draft = self.all.get_mut(&at).expect("the text is not empty");
        if draft.command.as_ref() != Some(&invoke) {
            self.edits += 1;
            draft.version = self.edits;
            draft.command = Some(invoke);
        }
        caret
    }

    /// The draft at `at` to send, unless there is none or this version is
    /// on its way already.
    pub(crate) fn submit(&mut self, at: &Place) -> Option<Sending> {
        let draft = self.all.get_mut(at)?;
        if draft.text.is_empty() || draft.sending == Some(draft.version) {
            return None;
        }
        draft.sending = Some(draft.version);
        Some(Sending {
            at: at.clone(),
            text: draft.text.clone(),
            command: draft.command.clone(),
            reply: draft.reply.take(),
            version: draft.version,
        })
    }

    /// The core answered: a version it kept leaves, unless the user typed
    /// on since; a version it refused stays with its reply, to send again.
    pub fn answer(&mut self, answer: Answer) {
        let Answer { mut sent, kept } = answer;
        if kept.is_err() {
            self.give_back(&sent.at, sent.reply.take());
        }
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

/// `text` with `/` and `name` and a space in place of the command it
/// starts with, or before it, and the caret after the space. A white
/// space already after the command serves.
fn with_command(text: &str, name: &str) -> (String, usize) {
    // Only a command, whole or begun, gives way: a lone `/` typed before
    // the text drops, and a draft that starts with a path such as
    // `/tmp/a.txt` keeps it, after the command.
    let rest = match text.strip_prefix('/') {
        Some(after) => {
            let end = after.find(|c| !command_char(c)).unwrap_or(after.len());
            let (word, rest) = after.split_at(end);
            match rest.is_empty() || rest.starts_with(char::is_whitespace) || word.is_empty() {
                true => rest,
                false => text,
            }
        }
        None => text,
    };
    let head = format!("/{name}");
    let caret = head.encode_utf16().count() + 1;
    match rest.starts_with(char::is_whitespace) {
        true => (head + rest, caret),
        false => (format!("{head} {rest}"), caret),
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
        assert_eq!(
            draft_line(&long).as_deref(),
            Some(strings::MESSAGE_TOO_LONG.get())
        );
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

    fn kept(text: &str) -> Kept {
        Kept {
            text: text.into(),
            command: None,
            reply: None,
        }
    }

    /// The core hears of each change once, and of a draft gone. One on its
    /// way to be a message is the core's: only what the user types on, or
    /// the draft once refused, is told again.
    #[test]
    fn the_core_is_told_each_change_but_never_of_a_text_sent() {
        let (mut drafts, mut told) = (Drafts::default(), Told::default());
        let at = Place::of(&server(&["大厅"], 1)).unwrap();
        let now = |draft: Option<Kept>| vec![(at.clone(), draft)];
        assert_eq!(told.changes(&drafts), []);
        drafts.write(at.clone(), "好的");
        assert_eq!(told.changes(&drafts), now(Some(kept("好的"))));
        assert_eq!(told.changes(&drafts), []);
        drafts.answers(at.clone(), Some(original(4)));
        let reply = Kept {
            reply: Some(original(4).quote()),
            ..kept("好的")
        };
        assert_eq!(told.changes(&drafts), now(Some(reply.clone())));

        let sent = drafts.submit(&at).unwrap();
        assert_eq!(told.changes(&drafts), [], "the core has it");
        drafts.answer(answer(sent, false));
        assert_eq!(told.changes(&drafts), now(Some(reply)));

        let sent = drafts.submit(&at).unwrap();
        assert_eq!(told.changes(&drafts), []);
        drafts.write(at.clone(), "好的，马上");
        assert_eq!(told.changes(&drafts), now(Some(kept("好的，马上"))));
        drafts.answer(answer(sent, true));
        assert_eq!(told.changes(&drafts), []);

        // The user empties the field before the core refuses the text.
        let sent = drafts.submit(&at).unwrap();
        assert_eq!(told.changes(&drafts), []);
        drafts.write(at.clone(), "");
        assert_eq!(told.changes(&drafts), now(None));
        drafts.answer(answer(sent, false));
        assert_eq!(drafts.get(&at), "");
        assert_eq!(told.changes(&drafts), []);
    }

    /// A draft kept comes back whole and goes as one just typed. It never
    /// takes the place of what the user typed since.
    #[test]
    fn a_draft_kept_comes_back_unless_the_user_typed_since() {
        let place = |channel| Place {
            server: ServerKey([1; 32]),
            channel: ChannelId(channel),
        };
        let roll = Invoke {
            bot: howl_client::UserId([9; 32]),
            name: "roll".into(),
        };
        let whole = Kept {
            command: Some(roll.clone()),
            reply: Some(original(4).quote()),
            ..kept("/roll 2d20")
        };
        let mut drafts = Drafts::default();
        drafts.write(place(1), "新的");
        let all = [(place(1), kept("旧的")), (place(2), whole)];
        drafts.load(all.map(|(at, d)| (at.server, at.channel, d)).into());
        assert_eq!(drafts.get(&place(1)), "新的");
        assert_eq!(drafts.get(&place(2)), "/roll 2d20");
        let sent = drafts.submit(&place(2)).unwrap();
        assert_eq!(sent.command, Some(roll));
        assert_eq!(sent.reply, Some(original(4)));
    }

    fn original(seq: i64) -> Original {
        Original::of(&fixture::message(seq, 2)).unwrap()
    }

    /// The message a draft answers goes with it and leaves with it. It
    /// stays without a text, and a text without it; alone it sends nothing.
    #[test]
    fn a_reply_goes_and_leaves_with_its_draft() {
        let mut drafts = Drafts::default();
        let at = Place::of(&server(&["大厅"], 1)).unwrap();
        drafts.answers(at.clone(), Some(original(4)));
        assert_eq!(drafts.submit(&at), None, "nothing written");
        drafts.write(at.clone(), "快了");
        drafts.write(at.clone(), "");
        assert_eq!(drafts.reply(&at), Some(&original(4)), "text cleared");
        drafts.write(at.clone(), "来了");
        let sent = drafts.submit(&at).unwrap();
        assert_eq!(sent.text, "来了");
        assert_eq!(sent.reply, Some(original(4)));
        assert_eq!(drafts.reply(&at), None, "it goes with this text alone");
        drafts.answer(answer(sent, false));
        assert_eq!(drafts.reply(&at), Some(&original(4)), "the core refused it");
        let again = drafts.submit(&at).unwrap();
        drafts.answer(answer(again, true));
        assert_eq!((drafts.get(&at), drafts.reply(&at)), ("", None));

        drafts.write(at.clone(), "好的");
        drafts.answers(at.clone(), Some(original(4)));
        drafts.answers(at.clone(), None);
        assert_eq!(drafts.get(&at), "好的", "only the reply dropped");
        assert_eq!(drafts.submit(&at).unwrap().reply, None);
    }

    /// What has no text of the draft's own takes its reply as it goes and
    /// leaves its text, so a text sent right after answers nothing. One that
    /// goes nowhere gives it back, unless the user picked another meanwhile.
    #[test]
    fn a_reply_goes_with_one_message_and_comes_back_if_that_fails() {
        let mut drafts = Drafts::default();
        let at = Place::of(&server(&["大厅"], 1)).unwrap();
        drafts.write(at.clone(), "好的");
        drafts.answers(at.clone(), Some(original(4)));
        let sticker = drafts.take_reply(&at);
        assert_eq!(sticker, Some(original(4)));
        assert_eq!((drafts.get(&at), drafts.reply(&at)), ("好的", None));
        let text = drafts.submit(&at).unwrap();
        assert_eq!(text.reply, None, "taken once");
        drafts.answer(answer(text, true));
        drafts.give_back(&at, sticker.clone());
        assert_eq!(drafts.reply(&at), Some(&original(4)));
        drafts.answers(at.clone(), Some(original(5)));
        drafts.give_back(&at, sticker);
        assert_eq!(drafts.reply(&at), Some(&original(5)), "another picked");
        assert_eq!(drafts.take_reply(&at), Some(original(5)));
        assert_eq!(
            drafts,
            Drafts {
                edits: drafts.edits,
                ..Drafts::default()
            }
        );
    }

    /// Another message picked while the draft is on its way makes it a new
    /// draft, which the answer leaves.
    #[test]
    fn a_reply_picked_while_the_draft_goes_stays() {
        let mut drafts = Drafts::default();
        let at = Place::of(&server(&["大厅"], 1)).unwrap();
        drafts.write(at.clone(), "好的");
        let sent = drafts.submit(&at).unwrap();
        drafts.answers(at.clone(), Some(original(5)));
        drafts.answer(answer(sent, true));
        assert_eq!(drafts.reply(&at), Some(&original(5)));
    }

    #[test]
    fn a_reply_goes_once_its_original_is_recalled() {
        let mut drafts = Drafts::default();
        let at = Place::of(&server(&["大厅"], 1)).unwrap();
        let these = |channel, seq| Recalled::These(vec![(channel, seq)]);
        drafts.write(at.clone(), "来了");
        drafts.answers(at.clone(), Some(original(4)));
        let elsewhere = ServerKey([2; 32]);
        for (server, which) in [
            (at.server, these(at.channel, 3)),
            (at.server, these(ChannelId(9), 4)),
            (elsewhere, these(at.channel, 4)),
            (elsewhere, Recalled::Any),
        ] {
            drafts.recalled(server, &which);
            assert_eq!(drafts.reply(&at), Some(&original(4)), "{which:?}");
        }
        let sent = drafts.submit(&at).unwrap();
        drafts.recalled(at.server, &these(at.channel, 4));
        assert_eq!((drafts.get(&at), drafts.reply(&at)), ("来了", None));
        drafts.answer(answer(sent, true));
        assert_eq!(drafts.get(&at), "", "what was on its way still leaves");
        // One that may be recalled goes too.
        drafts.answers(at.clone(), Some(original(5)));
        drafts.recalled(at.server, &Recalled::Any);
        assert_eq!(
            drafts,
            Drafts {
                edits: drafts.edits,
                ..Default::default()
            }
        );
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

    /// A command picked goes to its bot while the draft starts with its
    /// name; an edit that takes the name away drops it for good, and the
    /// text then goes as typed.
    #[test]
    fn a_picked_command_goes_while_the_draft_starts_with_it() {
        let mut drafts = Drafts::default();
        let at = Place::of(&server(&["大厅"], 1)).unwrap();
        let invoke = |n: u8, name: &str| Invoke {
            bot: howl_client::UserId([n; 32]),
            name: name.into(),
        };
        drafts.write(at.clone(), "/ro");
        assert_eq!(drafts.command(at.clone(), invoke(5, "roll")), 6);
        assert_eq!(drafts.get(&at), "/roll ");
        drafts.write(at.clone(), "/roll 2d20 @阿青");
        assert_eq!(drafts.picked(&at), Some(&invoke(5, "roll")), "args");
        let sent = drafts.submit(&at).unwrap();
        assert_eq!(sent.command, Some(invoke(5, "roll")));
        drafts.answer(answer(sent, true));
        assert_eq!(drafts.picked(&at), None, "gone with the draft");

        drafts.command(at.clone(), invoke(5, "roll"));
        // The other bot's, over the same text: what goes changed.
        let first = drafts.submit(&at).unwrap();
        drafts.command(at.clone(), invoke(6, "roll"));
        let second = drafts.submit(&at).expect("a new version");
        assert_eq!(
            (first.command, second.command),
            (Some(invoke(5, "roll")), Some(invoke(6, "roll")))
        );
        drafts.write(at.clone(), "/rol 2");
        assert_eq!(drafts.picked(&at), None, "the name edited away");
        drafts.write(at.clone(), "/roll 2");
        assert_eq!(drafts.picked(&at), None, "for good");
        assert_eq!(drafts.submit(&at).unwrap().command, None);
        drafts.command(at.clone(), invoke(5, "roll"));
        drafts.write(at.clone(), "/rolls");
        assert_eq!(drafts.picked(&at), None, "a longer name");
        drafts.command(at.clone(), invoke(5, "roll"));
        drafts.write(at.clone(), " /roll");
        assert_eq!(drafts.picked(&at), None, "not at the start");
        drafts.command(at.clone(), invoke(5, "roll"));
        drafts.write(at.clone(), "");
        drafts.write(at.clone(), "/roll");
        assert_eq!(drafts.picked(&at), None, "cleared");
    }

    #[test]
    fn a_draft_stays_as_typed_from_a_slash_at_its_start_until_it_is_empty() {
        let mut drafts = Drafts::default();
        let at = Place::of(&server(&["大厅"], 1)).unwrap();
        for (text, as_typed) in [
            ("", false),
            ("say /roll", false),
            ("", false),
            // Before a letter follows, which pinyin composes.
            ("/", true),
            ("/roll 2d20 \"hi\"", true),
            // Pinyin in place of it all, or before it.
            ("n", true),
            ("你/roll", true),
            ("", false),
            ("n", false),
        ] {
            drafts.write(at.clone(), text);
            assert_eq!(drafts.as_typed(&at), as_typed, "{text}");
        }
        drafts.write(at.clone(), "/roll");
        let kept = drafts.all[&at].kept();
        let mut next = Drafts::default();
        next.load(vec![(at.server, at.channel, kept)]);
        assert!(next.as_typed(&at), "in the next run");
    }

    /// A pick writes `/`, the name and a space in place of the command the
    /// text starts with, and keeps the rest.
    #[test]
    fn a_pick_writes_the_command_and_a_space() {
        assert_eq!(with_command("/", "roll"), ("/roll ".into(), 6));
        assert_eq!(with_command("/ro", "roll"), ("/roll ".into(), 6));
        assert_eq!(with_command("/ro 2d20", "roll"), ("/roll 2d20".into(), 6));
        assert_eq!(
            with_command("/roll\n2d20", "roll"),
            ("/roll\n2d20".into(), 6)
        );
        assert_eq!(
            with_command("2d20", "roll"),
            ("/roll 2d20".into(), 6),
            "before"
        );
        assert_eq!(with_command("", "roll"), ("/roll ".into(), 6));
        assert_eq!(
            with_command("/tmp/a.txt 请查收", "roll"),
            ("/roll /tmp/a.txt 请查收".into(), 6),
            "a path stays"
        );
        assert_eq!(
            with_command("/今晚八点开会", "remind"),
            ("/remind 今晚八点开会".into(), 8),
            "a / typed before the text"
        );
    }
}
