//! A channel's chat as the rows it shows: its messages and, between them,
//! a gray row for each person who came online, went offline, joined or
//! left voice, or changed channel, and one in place of each message
//! recalled. Presence rows of one run past the newest few fold, so a busy
//! evening never floods the chat.

use std::collections::{BTreeMap, HashSet};

use howl_client::{Channel, ChannelId, Chat, Message, Presence, RecalledBy, Spot};

use super::{GROUP_MS, Head, Scroll, clock, day_in, local_in};
use crate::language::Word;
use crate::strings;

/// A presence event starts a new run when it is further than this from the
/// last event of a run or from its first: a run never spans more.
pub const PRESENCE_GAP_MS: u64 = 10 * 60 * 1000;

/// The most of a row's words that what a person did takes, so that a long
/// channel name never hides who the row is about.
pub const PRESENCE_DID_MOST: f32 = 0.7;

/// The most people a run shows without a fold.
const PEOPLE_SHOWN: usize = 3;

/// How many of a longer run's people, the newest, show under its closed
/// fold: with the fold, a run is never taller than one without.
const PEOPLE_UNDER_FOLD: usize = 2;

/// One row of a channel's chat, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "most rows are messages: a box would add an allocation to each and save nothing"
)]
pub enum ChatRow {
    Message(Head, Message),
    /// What one person did, a message they recalled included.
    Presence(PresenceRow),
    Fold(FoldRow),
}

/// What tells rows apart while a list shows them: a message keeps its id
/// from sending through recall. A presence event keeps its sequence
/// number and a fold keeps its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowKey {
    Message(i64),
    Presence(u64),
    Fold(u64),
}

impl ChatRow {
    pub fn key(&self) -> RowKey {
        match self {
            ChatRow::Message(_, m) => RowKey::Message(m.id),
            ChatRow::Presence(p) => p.key,
            ChatRow::Fold(f) => RowKey::Fold(f.name),
        }
    }

    /// The day over the row, where a new day starts.
    pub fn day(&self) -> Option<&str> {
        match self {
            ChatRow::Message(head, _) => head.day.as_deref(),
            ChatRow::Presence(p) => p.day.as_deref(),
            ChatRow::Fold(f) => f.day.as_deref(),
        }
    }
}

/// A gray row for one person: a message of theirs that was recalled, at
/// the time they sent it, or the last thing they did in this channel over a
/// run of presence events, at its own time. A run is of one channel, on
/// one day, with no message between its events, at most `PRESENCE_GAP_MS`
/// between neighbours and from the first. The row is never unread and never
/// a notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceRow {
    pub(super) key: RowKey,
    /// The day over it, where a new day starts.
    pub day: Option<String>,
    /// The seq of the event it shows, or of the message recalled.
    pub seq: u64,
    pub mark: PresenceMark,
    pub name: String,
    /// What they did, a channel's name a run of its own.
    pub did: Vec<PresenceRun>,
    pub at_ms: u64,
}

impl PresenceRow {
    /// Who did what, then its time, as a screen reader hears it.
    pub fn label(&self) -> String {
        let did: String = self.did.iter().map(|r| r.text.as_str()).collect();
        strings::spoken(&[&strings::did(&self.name, &did), &clock(self.at_ms)])
    }
}

/// The row over the newest people of a run of many: closed, it says how
/// many more there are; open, their rows show under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldRow {
    /// The day over it, where a new day starts.
    pub day: Option<String>,
    /// The seq of an event of its run: what `Folds` knows it by.
    pub name: u64,
    /// How many people it folds.
    pub people: usize,
    pub open: bool,
}

impl FoldRow {
    pub fn words(&self) -> String {
        if self.open {
            strings::SHOW_LESS.get().to_owned()
        } else {
            strings::presence_more(self.people)
        }
    }

    pub fn icon(&self) -> &'static str {
        if self.open {
            "chevron-up"
        } else {
            "chevron-down"
        }
    }
}

/// The folds of the chat in view, by name, and whether each is open.
///
/// A fold new to the chat goes by its run's first event, which a page of
/// older events would change. Once it shows, `keep` has its name for good:
/// whatever run holds that event has the fold, so it keeps its key, and
/// stays open, as the run grows at either end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Folds(BTreeMap<u64, bool>);

impl Folds {
    /// The chat shows `rows`, by `Follow`'s word `go`. Another chat's folds
    /// start closed.
    pub fn keep(&mut self, rows: &[ChatRow], go: Option<Scroll>) {
        if go == Some(Scroll::Open) {
            self.0.clear();
        }
        for row in rows {
            if let ChatRow::Fold(f) = row {
                self.0.entry(f.name).or_default();
            }
        }
    }

    pub fn toggle(&mut self, fold: &FoldRow) {
        self.0.insert(fold.name, !fold.open);
    }

    /// The name of the fold of the run from `first` to `last`, and whether
    /// it is open. Every seq between them that a fold has is of the run.
    fn of(&self, first: u64, last: u64) -> (u64, bool) {
        (self.0.range(first..=last).next()).map_or((first, false), |(&name, &open)| (name, open))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceRun {
    pub text: String,
    pub ink: PresenceInk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenceInk {
    /// What a person did: the faintest ink.
    Word,
    /// A channel's name: the person's ink, regular weight.
    Place,
}

/// The icon of a person's row. Gray, never red: no one is told to act on
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenceMark {
    Came,
    Went,
    /// A message of theirs was recalled.
    Recalled,
}

impl PresenceMark {
    pub fn icon(self) -> &'static str {
        match self {
            PresenceMark::Came => "log-in",
            PresenceMark::Went => "log-out",
            PresenceMark::Recalled => "message-x",
        }
    }
}

/// The chat's rows: `chat`'s messages and, in the server's order among
/// them, a row for each person of each run of events, folded as `folds`
/// say, and over each row the day where it differs from the row above's.
/// `channels` name the channels events name.
pub fn chat_rows(chat: &Chat, channels: &[Channel], folds: &Folds) -> Vec<ChatRow> {
    chat_rows_in(chat, channels, folds, &jiff::tz::TimeZone::system())
}

/// A row of the chat in the order it shows.
#[derive(Clone, Copy)]
enum Item<'a> {
    Said(&'a Message),
    Came(&'a Presence),
}

impl Item<'_> {
    fn at(self) -> u64 {
        match self {
            Item::Said(m) => m.at_ms,
            Item::Came(e) => e.at,
        }
    }
}

/// The rows as they are made, with what the next one reads of the rows
/// shown above it.
struct Rows<'a> {
    zone: &'a jiff::tz::TimeZone,
    rows: Vec<ChatRow>,
    /// The local day of the row right above, for the day line.
    day: Option<Option<jiff::civil::Date>>,
    /// The message right above, for its name line.
    above: Option<&'a Message>,
}

impl<'a> Rows<'a> {
    fn date(&self, at_ms: u64) -> Option<jiff::civil::Date> {
        local_in(at_ms, self.zone.clone()).map(|at| at.date())
    }

    /// The day line over a row at `at_ms`, where its day is not the row
    /// above's.
    fn day_over(&mut self, at_ms: u64) -> Option<String> {
        let d = self.date(at_ms);
        (self.day.replace(d) != Some(d)).then(|| day_in(at_ms, self.zone.clone()))
    }

    /// A message, or the row in place of one recalled, which ends a run of
    /// names.
    fn said(&mut self, m: &'a Message) {
        if let Some((seq, by)) = m.seq.zip(m.recalled) {
            let day = self.day_over(m.at_ms);
            self.above = None;
            let word = match by {
                RecalledBy::Author => strings::RECALLED,
                RecalledBy::Admin => strings::RECALLED_BY_ADMIN,
            };
            self.rows.push(ChatRow::Presence(PresenceRow {
                key: RowKey::Message(m.id),
                day,
                seq,
                mark: PresenceMark::Recalled,
                name: m.name.clone(),
                did: said(word, ""),
                at_ms: m.at_ms,
            }));
            return;
        }
        // A reply shows who it is from over its quote.
        let author = self.above.is_none_or(|p| {
            m.reply.is_some()
                || p.author != m.author
                || self.date(p.at_ms) != self.date(m.at_ms)
                || m.at_ms.saturating_sub(p.at_ms) >= GROUP_MS
        });
        let day = self.day_over(m.at_ms);
        self.above = Some(m);
        (self.rows).push(ChatRow::Message(Head { day, author }, m.clone()));
    }

    /// The rows of `run`, oldest first; they end a run of names.
    fn came(&mut self, here: ChannelId, run: &[&Presence], channels: &[Channel], folds: &Folds) {
        let (Some(first), Some(last)) = (run.first(), run.last()) else {
            return;
        };
        let mut people = people(here, run, channels);
        if people.is_empty() {
            return;
        }
        // One run is of one day.
        let mut day = self.day_over(first.at);
        self.above = None;
        if people.len() > PEOPLE_SHOWN {
            let folded = people.len() - PEOPLE_UNDER_FOLD;
            let (name, open) = folds.of(first.seq, last.seq);
            self.rows.push(ChatRow::Fold(FoldRow {
                day: day.take(),
                name,
                people: folded,
                open,
            }));
            if !open {
                people.drain(..folded);
            }
        }
        people[0].day = day;
        self.rows.extend(people.into_iter().map(ChatRow::Presence));
    }
}

fn chat_rows_in(
    chat: &Chat,
    channels: &[Channel],
    folds: &Folds,
    zone: &jiff::tz::TimeZone,
) -> Vec<ChatRow> {
    let mut out = Rows {
        zone,
        rows: Vec::new(),
        day: None,
        above: None,
    };
    let mut run: Vec<&Presence> = Vec::new();
    for item in in_order(&chat.messages, &chat.events) {
        match item {
            Item::Came(e) => {
                let joins = run.first().zip(run.last()).is_some_and(|(first, last)| {
                    out.date(last.at) == out.date(e.at)
                        && e.at.abs_diff(last.at) <= PRESENCE_GAP_MS
                        && e.at.abs_diff(first.at) <= PRESENCE_GAP_MS
                });
                if !joins {
                    out.came(chat.channel, &run, channels, folds);
                    run.clear();
                }
                run.push(e);
            }
            Item::Said(m) => {
                out.came(chat.channel, &run, channels, folds);
                run.clear();
                out.said(m);
            }
        }
    }
    out.came(chat.channel, &run, channels, folds);
    out.rows
}

/// Messages and events in one order: the server's numbers where they have
/// one, whatever their times say. A message not yet sent has none, so its
/// time places it among them, and the numbered ones keep their order.
fn in_order<'a>(messages: &'a [Message], events: &'a [Presence]) -> Vec<Item<'a>> {
    let mut numbered: Vec<(u64, Item)> = (messages.iter())
        .filter_map(|m| Some((m.seq?, Item::Said(m))))
        .chain(events.iter().map(|e| (e.seq, Item::Came(e))))
        .collect();
    numbered.sort_by_key(|(seq, _)| *seq);
    let mut local = (messages.iter())
        .filter(|m| m.seq.is_none())
        .map(Item::Said)
        .peekable();
    let mut out = Vec::with_capacity(messages.len() + events.len());
    for (_, item) in numbered {
        while let Some(m) = local.next_if(|m| m.at() < item.at()) {
            out.push(m);
        }
        out.push(item);
    }
    out.extend(local);
    out
}

/// Where a person is, as `here`'s chat sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Off,
    Here { voice: bool },
    Away(ChannelId),
}

fn place(spot: Option<Spot>, here: ChannelId) -> Place {
    match spot {
        None => Place::Off,
        Some(s) if s.channel == here => Place::Here { voice: s.voice },
        Some(s) => Place::Away(s.channel),
    }
}

/// One thing a person did, from where they were to where they went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Online,
    JoinedVoice,
    LeftVoice,
    Offline,
    MovedIn(ChannelId),
    MovedOut(ChannelId),
}

/// The step from `from` to `to`, when one touches this channel. Coming
/// online straight into voice reads as joining it.
fn step(from: Place, to: Place) -> Option<Step> {
    Some(match (from, to) {
        (Place::Off, Place::Here { voice: false }) => Step::Online,
        (Place::Off | Place::Here { voice: false }, Place::Here { voice: true }) => {
            Step::JoinedVoice
        }
        (Place::Here { voice: true }, Place::Here { voice: false }) => Step::LeftVoice,
        (Place::Here { .. }, Place::Off) => Step::Offline,
        (Place::Away(c), Place::Here { .. }) => Step::MovedIn(c),
        (Place::Here { .. }, Place::Away(c)) => Step::MovedOut(c),
        _ => return None,
    })
}

impl Step {
    fn mark(self) -> PresenceMark {
        match self {
            Step::Online | Step::JoinedVoice | Step::MovedIn(_) => PresenceMark::Came,
            Step::LeftVoice | Step::Offline | Step::MovedOut(_) => PresenceMark::Went,
        }
    }

    fn did(self, channels: &[Channel]) -> Vec<PresenceRun> {
        let name = |c: ChannelId| {
            (channels.iter().find(|ch| ch.id == c))
                .map_or(strings::OTHER_CHANNEL.get(), |ch| ch.name.as_str())
        };
        match self {
            Step::Online => said(strings::WENT_ONLINE, ""),
            Step::JoinedVoice => said(strings::JOINED_VOICE, ""),
            Step::LeftVoice => said(strings::LEFT_VOICE, ""),
            Step::Offline => said(strings::WENT_OFFLINE, ""),
            Step::MovedIn(c) => said(strings::MOVED_IN_FROM, name(c)),
            Step::MovedOut(c) => said(strings::MOVED_OUT_TO, name(c)),
        }
    }
}

/// `word` with its `{}`, if it has one, filled by the channel `place`.
fn said(word: Word, place: &str) -> Vec<PresenceRun> {
    let piece = |text: &str, ink| PresenceRun {
        text: text.to_owned(),
        ink,
    };
    let Some((before, after)) = word.get().split_once("{}") else {
        return vec![piece(word.get(), PresenceInk::Word)];
    };
    [
        piece(before, PresenceInk::Word),
        piece(place, PresenceInk::Place),
        piece(after, PresenceInk::Word),
    ]
    .into_iter()
    .filter(|r| !r.text.is_empty())
    .collect()
}

/// A row for each person of `run`, itself oldest first, in the order of the
/// events they show, with no day over them.
fn people(here: ChannelId, run: &[&Presence], channels: &[Channel]) -> Vec<PresenceRow> {
    let mut seen = HashSet::new();
    let mut rows: Vec<PresenceRow> = (run.iter().rev())
        .filter_map(|e| {
            let step = step(place(e.from, here), place(e.to, here))?;
            seen.insert(e.user).then(|| PresenceRow {
                key: RowKey::Presence(e.seq),
                day: None,
                seq: e.seq,
                mark: step.mark(),
                name: e.name.clone(),
                did: step.did(channels),
                at_ms: e.at,
            })
        })
        .collect();
    rows.reverse();
    rows
}

#[cfg(test)]
mod tests {
    use howl_client::{Older, UserId, VoiceQuality};

    use super::*;
    use crate::fixture;

    const LOBBY: ChannelId = ChannelId(1);
    const GAME: ChannelId = ChannelId(2);
    const MIN: u64 = 60_000;
    /// 2025-12-21 20:00 UTC.
    const EVENING: u64 = 1_766_347_200_000;

    fn zone() -> jiff::tz::TimeZone {
        jiff::tz::TimeZone::UTC
    }

    fn channels() -> Vec<Channel> {
        [(LOBBY, "大厅"), (GAME, "游戏")]
            .map(|(id, name)| Channel {
                id,
                name: name.into(),
                icon: None,
                quality: VoiceQuality::default(),
                unread: false,
            })
            .into()
    }

    const NAMES: [&str; 6] = ["", "阿青", "老陈", "小林", "阿岚", "阿木"];

    fn spot(channel: ChannelId, voice: bool) -> Option<Spot> {
        Some(Spot { channel, voice })
    }

    fn went(seq: u64, who: u8, at: u64, from: Option<Spot>, to: Option<Spot>) -> Presence {
        Presence {
            seq,
            user: UserId([who; 32]),
            name: NAMES[usize::from(who)].into(),
            color: fixture::color(who),
            at,
            from,
            to,
        }
    }

    fn said(seq: u64, at: u64) -> Message {
        Message {
            at_ms: at,
            ..fixture::message(seq as i64, 9)
        }
    }

    fn rows(messages: Vec<Message>, events: Vec<Presence>) -> Vec<ChatRow> {
        folded(messages, events, &Folds::default())
    }

    fn folded(messages: Vec<Message>, events: Vec<Presence>, folds: &Folds) -> Vec<ChatRow> {
        let chat = Chat {
            channel: LOBBY,
            messages,
            events,
            older: Older::Start,
        };
        chat_rows_in(&chat, &channels(), folds, &zone())
    }

    /// Each row as text: who did what, a fold's words, `said` for a
    /// message.
    fn texts(rows: &[ChatRow]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                ChatRow::Message(..) => "said".into(),
                ChatRow::Presence(p) => {
                    let did: String = p.did.iter().map(|r| r.text.as_str()).collect();
                    strings::did(&p.name, &did)
                }
                ChatRow::Fold(f) => f.words(),
            })
            .collect()
    }

    fn lines(events: Vec<Presence>) -> Vec<String> {
        texts(&rows(Vec::new(), events))
    }

    fn days(rows: &[ChatRow]) -> Vec<Option<String>> {
        rows.iter().map(|r| r.day().map(str::to_owned)).collect()
    }

    fn keys(rows: &[ChatRow]) -> Vec<RowKey> {
        rows.iter().map(ChatRow::key).collect()
    }

    fn fold(rows: &[ChatRow]) -> FoldRow {
        let folds: Vec<_> = (rows.iter())
            .filter_map(|r| match r {
                ChatRow::Fold(f) => Some(f.clone()),
                _ => None,
            })
            .collect();
        match folds.as_slice() {
            [one] => one.clone(),
            other => panic!("{other:?}"),
        }
    }

    /// `who` came online `minute` minutes into the evening.
    fn came(seq: u64, who: u8, minute: u64) -> Presence {
        went(seq, who, EVENING + minute * MIN, None, spot(LOBBY, false))
    }

    /// Whatever a person did over a run, they have one row: the last of
    /// it, at its own time and place among the others.
    #[test]
    fn a_person_has_one_row_of_the_last_thing_they_did() {
        let (off, idle, voice) = (None, spot(LOBBY, false), spot(LOBBY, true));
        let rows = rows(
            Vec::new(),
            vec![
                went(1, 1, EVENING, off, idle),
                went(2, 4, EVENING + MIN, off, voice),
                went(3, 1, EVENING + 2 * MIN, idle, voice),
                went(4, 2, EVENING + 3 * MIN, voice, off),
                went(5, 4, EVENING + 4 * MIN, voice, off),
                went(6, 4, EVENING + 5 * MIN, off, idle),
            ],
        );
        assert_eq!(texts(&rows), ["阿青 加入语音", "老陈 下线", "阿岚 上线"]);
        assert_eq!(keys(&rows), [3, 4, 6].map(RowKey::Presence));
        let told: Vec<_> = (rows.iter())
            .map(|r| match r {
                ChatRow::Presence(p) => (p.mark, p.at_ms),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            told,
            [
                (PresenceMark::Came, EVENING + 2 * MIN),
                (PresenceMark::Went, EVENING + 3 * MIN),
                (PresenceMark::Came, EVENING + 5 * MIN),
            ]
        );
    }

    #[test]
    fn coming_online_straight_into_voice_reads_as_joining_it() {
        let straight = went(1, 1, EVENING, None, spot(LOBBY, true));
        assert_eq!(lines(vec![straight]), ["阿青 加入语音"]);
    }

    /// A change of channel is a row in each channel's chat, each from its
    /// own side.
    #[test]
    fn a_change_of_channel_reads_from_each_side() {
        let moved = went(1, 2, EVENING, spot(LOBBY, true), spot(GAME, true));
        let out = rows(Vec::new(), vec![moved.clone()]);
        assert_eq!(texts(&out), ["老陈 移至 游戏"]);
        let ChatRow::Presence(p) = &out[0] else {
            panic!("{out:?}");
        };
        assert_eq!(p.mark, PresenceMark::Went);
        assert_eq!(
            p.did.last(),
            Some(&PresenceRun {
                text: "游戏".into(),
                ink: PresenceInk::Place
            })
        );
        let chat = Chat {
            channel: GAME,
            messages: Vec::new(),
            events: vec![moved],
            older: Older::Start,
        };
        let came = chat_rows_in(&chat, &channels(), &Folds::default(), &zone());
        assert_eq!(texts(&came), ["老陈 从 大厅 移入"]);
        let gone = went(1, 4, EVENING, spot(LOBBY, true), spot(ChannelId(9), true));
        assert_eq!(lines(vec![gone]), ["阿岚 移至 其他频道"]);
    }

    /// Three people show; of four, the newest two show under a fold that
    /// counts the others. Pressed, it shows them all, and pressed again
    /// it folds them.
    #[test]
    fn past_three_people_all_but_the_newest_two_fold() {
        let four: Vec<_> = (1..=4).map(|n| came(n, n as u8, n)).collect();
        assert_eq!(
            lines(four[..3].to_vec()),
            ["阿青 上线", "老陈 上线", "小林 上线"]
        );
        let mut folds = Folds::default();
        let closed = folded(Vec::new(), four.clone(), &folds);
        assert_eq!(texts(&closed), ["另有 2 人", "小林 上线", "阿岚 上线"]);
        assert!(!fold(&closed).open);
        folds.toggle(&fold(&closed));
        let open = folded(Vec::new(), four.clone(), &folds);
        assert_eq!(
            texts(&open),
            ["收起", "阿青 上线", "老陈 上线", "小林 上线", "阿岚 上线"]
        );
        assert!(fold(&open).open);
        assert_eq!(open[0].key(), closed[0].key(), "one row, pressed");
        assert_eq!(keys(&open)[3..], keys(&closed)[1..]);
        folds.toggle(&fold(&open));
        assert_eq!(folded(Vec::new(), four, &folds), closed);
    }

    /// Only the pressed run opens.
    #[test]
    fn each_run_folds_on_its_own() {
        let evening =
            |first: u64, minute| (0..4).map(move |n| came(first + n, n as u8 + 1, minute));
        let events: Vec<_> = evening(1, 0).chain(evening(5, 30)).collect();
        let mut folds = Folds::default();
        let ChatRow::Fold(second) = &rows(Vec::new(), events.clone())[3] else {
            panic!("the second run's fold");
        };
        folds.toggle(second);
        let texts = texts(&folded(Vec::new(), events, &folds));
        assert_eq!(
            (texts[0].as_str(), texts[3].as_str()),
            ("另有 2 人", "收起")
        );
        assert_eq!(texts.len(), 3 + 5);
    }

    /// A fold that has shown keeps its key, and stays open, as its run
    /// takes a new event at its end, then a page of older ones at its
    /// front; the rows under it keep theirs.
    #[test]
    fn a_fold_stays_the_same_row_as_its_run_grows_at_either_end() {
        let mut events: Vec<_> = (1..=4).map(|n| came(10 + n, n as u8, n)).collect();
        let mut folds = Folds::default();
        let shown = folded(Vec::new(), events.clone(), &folds);
        let before = fold(&shown);
        folds.keep(&shown, None);
        let mut older = events.clone();
        older.insert(0, came(3, 5, 0));
        let closed = fold(&folded(Vec::new(), older, &folds));
        assert_eq!((closed.name, closed.people), (before.name, 3));
        folds.toggle(&closed);

        // 阿青, folded so far, does something new: her row moves to the end.
        let voice = spot(LOBBY, true);
        events.push(went(15, 1, EVENING + 5 * MIN, spot(LOBBY, false), voice));
        let grown = folded(Vec::new(), events.clone(), &folds);
        assert_eq!(
            texts(&grown),
            [
                "收起",
                "老陈 上线",
                "小林 上线",
                "阿岚 上线",
                "阿青 加入语音"
            ]
        );

        events.insert(0, came(3, 5, 0));
        let paged = folded(Vec::new(), events.clone(), &folds);
        assert_eq!(texts(&paged)[..3], ["收起", "阿木 上线", "老陈 上线"]);
        assert_eq!(keys(&paged)[2..], keys(&grown)[1..]);
        for rows in [&grown, &paged] {
            assert_eq!(rows[0].key(), RowKey::Fold(before.name));
        }

        folds.keep(&paged, None);
        assert_eq!(folded(Vec::new(), events.clone(), &folds), paged);
        folds.keep(&paged, Some(Scroll::Open));
        assert!(
            !fold(&folded(Vec::new(), events, &folds)).open,
            "another chat"
        );
    }

    #[test]
    fn a_new_day_a_message_or_a_long_gap_starts_a_new_run() {
        let midnight = EVENING + 4 * 60 * MIN;
        let rows = rows(
            vec![said(5, midnight + 30 * MIN)],
            vec![
                went(1, 1, midnight - 2 * MIN, spot(LOBBY, false), None),
                went(2, 4, midnight - MIN, spot(LOBBY, false), None),
                went(3, 1, midnight + 3 * MIN, None, spot(LOBBY, false)),
                // 11 minutes on.
                went(4, 1, midnight + 14 * MIN, spot(LOBBY, false), None),
                // After the message.
                went(6, 1, midnight + 31 * MIN, None, spot(LOBBY, true)),
            ],
        );
        assert_eq!(
            texts(&rows),
            [
                "阿青 下线",
                "阿岚 下线",
                "阿青 上线",
                "阿青 下线",
                "said",
                "阿青 加入语音",
            ]
        );
        let (eve, day) = (
            day_in(midnight - MIN, zone()),
            day_in(midnight + MIN, zone()),
        );
        assert_eq!(days(&rows), [Some(eve), None, Some(day), None, None, None]);
    }

    /// A run ends ten minutes after its first event, though each event is
    /// close to the one before.
    #[test]
    fn a_run_spans_at_most_the_gap_from_its_first_event() {
        let voice = |seq, at, on: bool| {
            went(
                seq,
                1,
                EVENING + at * MIN,
                spot(LOBBY, !on),
                spot(LOBBY, on),
            )
        };
        assert_eq!(
            lines(vec![
                voice(1, 0, true),
                voice(2, 6, false),
                voice(3, 11, true),
                voice(4, 16, false),
            ]),
            ["阿青 离开语音", "阿青 离开语音"]
        );
    }

    /// The day goes over the first row of its run, which is the fold when
    /// there is one, closed or open.
    #[test]
    fn the_first_row_of_a_day_carries_it() {
        let today = EVENING + 6 * 60 * MIN;
        let (eve, day) = (day_in(EVENING, zone()), day_in(today, zone()));
        let messages = vec![said(1, EVENING), said(9, today + 9 * MIN)];
        let one = rows(messages.clone(), vec![came(2, 1, 6 * 60)]);
        assert_eq!(days(&one), [Some(eve.clone()), Some(day.clone()), None]);

        let four: Vec<_> = (1..=4).map(|n| came(1 + n, n as u8, 6 * 60)).collect();
        let mut folds = Folds::default();
        let closed = folded(messages.clone(), four.clone(), &folds);
        folds.toggle(&fold(&closed));
        let open = folded(messages, four, &folds);
        for rows in [&closed, &open] {
            assert!(matches!(rows[1], ChatRow::Fold(_)), "{rows:?}");
            let mut want = vec![None; rows.len()];
            (want[0], want[1]) = (Some(eve.clone()), Some(day.clone()));
            assert_eq!(days(rows), want);
        }
    }

    /// An event of the day before, written after one of the new day, takes
    /// its own day again: each row's day is the row above's or a new day
    /// line.
    #[test]
    fn a_row_of_an_earlier_day_names_its_day_again() {
        let midnight = EVENING + 4 * 60 * MIN;
        let rows = rows(
            vec![said(1, midnight - 10 * MIN)],
            vec![
                went(2, 2, midnight + MIN, None, spot(LOBBY, false)),
                // Its grace passed after the row above was written.
                went(3, 1, midnight - MIN, spot(LOBBY, false), None),
            ],
        );
        assert_eq!(texts(&rows), ["said", "老陈 上线", "阿青 下线"]);
        let (eve, day) = (
            day_in(midnight - MIN, zone()),
            day_in(midnight + MIN, zone()),
        );
        assert_eq!(days(&rows), [Some(eve.clone()), Some(day), Some(eve)]);
    }

    /// The server's numbers order every row, whatever the times say: a
    /// clock set back puts a later message at an earlier time.
    #[test]
    fn numbered_rows_go_by_seq_whatever_their_times() {
        let s = 1000;
        let rows = rows(
            // As the client holds them: by time.
            vec![said(4, EVENING), said(2, EVENING + MIN)],
            vec![
                went(1, 1, EVENING + MIN, None, spot(LOBBY, false)),
                went(3, 2, EVENING + MIN + s, None, spot(LOBBY, false)),
            ],
        );
        assert_eq!(
            keys(&rows),
            [
                RowKey::Presence(1),
                RowKey::Message(2),
                RowKey::Presence(3),
                RowKey::Message(4),
            ]
        );
    }

    #[test]
    fn a_message_not_yet_sent_goes_by_its_time() {
        let sending = Message {
            seq: None,
            ..said(9, EVENING + 2 * MIN)
        };
        let rows = rows(
            vec![said(1, EVENING), sending],
            vec![
                went(2, 1, EVENING + MIN, None, spot(LOBBY, false)),
                went(3, 2, EVENING + 3 * MIN, None, spot(LOBBY, false)),
            ],
        );
        assert_eq!(texts(&rows), ["said", "阿青 上线", "said", "老陈 上线"]);
    }

    /// A person's row between two messages of one author puts their name
    /// over the second again.
    #[test]
    fn a_presence_row_ends_a_name_run() {
        let rows = rows(
            vec![said(1, EVENING), said(3, EVENING + MIN)],
            vec![went(2, 1, EVENING, None, spot(LOBBY, false))],
        );
        let authors: Vec<_> = (rows.iter())
            .filter_map(|r| match r {
                ChatRow::Message(h, _) => Some(h.author),
                _ => None,
            })
            .collect();
        assert_eq!(authors, [true, true]);
    }

    #[test]
    fn the_rows_read_in_english_too() {
        use crate::language::{Lang, speak_alone};
        let events = vec![
            came(1, 1, 0),
            came(2, 2, 0),
            went(3, 3, EVENING, spot(GAME, true), spot(LOBBY, true)),
            went(4, 4, EVENING, spot(LOBBY, true), None),
        ];
        let mut folds = Folds::default();
        folds.toggle(&fold(&rows(Vec::new(), events.clone())));
        speak_alone(Lang::En);
        let closed = lines(events.clone());
        let open = texts(&folded(Vec::new(), events, &folds));
        speak_alone(Lang::Zh);
        assert_eq!(
            closed,
            ["2 more", "小林 moved in from 游戏", "阿岚 went offline"]
        );
        assert_eq!(open[..2], ["Show less", "阿青 came online"]);
    }

    fn recalled(seq: u64, by: RecalledBy, at: u64) -> Message {
        Message {
            name: "阿岚".into(),
            recalled: Some(by),
            ..said(seq, at)
        }
    }

    /// A recalled message's row says whose it was and who took it, at the
    /// time it was sent, and is no part of the runs around it.
    #[test]
    fn a_recalled_message_has_one_gray_row_in_its_place() {
        let rows = rows(
            vec![
                recalled(3, RecalledBy::Author, EVENING + MIN),
                recalled(4, RecalledBy::Admin, EVENING + MIN),
            ],
            vec![came(1, 1, 0), came(2, 2, 0), came(5, 3, 2), came(6, 4, 2)],
        );
        assert_eq!(
            texts(&rows),
            [
                "阿青 上线",
                "老陈 上线",
                "阿岚 撤回了一条消息",
                "阿岚 的消息已被管理员删除",
                "小林 上线",
                "阿岚 上线",
            ],
            "two runs, none folded"
        );
        let ChatRow::Presence(gone) = &rows[2] else {
            panic!("{rows:?}");
        };
        assert_eq!(
            (gone.mark, gone.at_ms, rows[2].key()),
            (PresenceMark::Recalled, EVENING + MIN, RowKey::Message(3))
        );
        let label = gone.label();
        assert!(label.starts_with("阿岚 撤回了一条消息，"), "{label}");
    }

    /// The name line shows again under a recalled message, whose row is of
    /// another shape, and over a reply, whose quote follows it.
    #[test]
    fn a_recalled_message_and_a_reply_end_a_name_run() {
        let reply = Message {
            reply: Some(howl_client::Quote { seq: 1, said: None }),
            ..said(3, EVENING)
        };
        let named = |messages| -> Vec<bool> {
            (rows(messages, Vec::new()).iter())
                .filter_map(|r| match r {
                    ChatRow::Message(head, _) => Some(head.author),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(
            named(vec![
                said(1, EVENING),
                said(2, EVENING),
                reply,
                said(4, EVENING)
            ]),
            [true, false, true, false]
        );
        assert_eq!(
            named(vec![
                said(1, EVENING),
                recalled(2, RecalledBy::Author, EVENING),
                said(3, EVENING)
            ]),
            [true, true]
        );
    }

    /// A chat of presence rows alone still asks for older messages.
    #[test]
    fn presence_rows_alone_have_older_messages_above() {
        let chat = Chat {
            channel: LOBBY,
            messages: Vec::new(),
            events: vec![went(1, 1, EVENING, None, spot(LOBBY, false))],
            older: Older::More,
        };
        assert_eq!(crate::scene::older(&chat), Some(Older::More));
    }
}
