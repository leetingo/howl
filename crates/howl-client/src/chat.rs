//! A server's chat as this client holds it, by channel: each channel's last
//! `RETAIN` lines the server numbered, messages and presence lines, which
//! the store keeps too, and every message of this user's that it has not.
//! The channel open also holds, in memory alone, the older pages the user
//! asked for.

use std::collections::HashMap;

use howl_proto::{
    ChannelId, ChatFile, Excerpt, ExtensionInfo, Hash, Invoke, MAX_MENTIONS, Mention, Picture,
    Presence, Quote, RecalledBy, SayId, Scopes, Sticker, invoked,
};

use crate::view::{Color, Delivery, Names, UserId, id_suffix};

/// The numbered lines kept for each channel of each server; older ones go.
/// As many as the Chat block carries in about a millisecond.
const RETAIN: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// Given by the client, never used twice.
    pub id: i64,
    /// The server's name for the message, once it has it.
    pub seq: Option<u64>,
    /// The author's name for the message, which each try to send it
    /// carries.
    pub say_id: SayId,
    pub author: UserId,
    /// The author's name and color when they sent it.
    pub name: String,
    pub color: Color,
    /// The server's stamp once sent; before, this device's clock as it was
    /// written or sent again, but no less than `Chats::latest`.
    pub at: u64,
    pub text: String,
    pub mentions: Vec<Mention>,
    pub image: Option<Picture>,
    pub file: Option<ChatFile>,
    pub sticker: Option<Sticker>,
    pub delivery: Delivery,
    /// An extension's program said it, as `Chat::bot`.
    pub bot: bool,
    /// The bot command it invokes, as `Chat::command`.
    pub command: Option<Invoke>,
    /// The message it replies to: as this device held that until the server
    /// numbered the line, then as the server built it.
    pub reply: Option<Quote>,
    /// Who recalled it. Such a line holds nothing it said.
    pub recalled: Option<RecalledBy>,
    /// As `Message::live`.
    pub live: bool,
}

impl Line {
    /// Takes away all it says, as `Chat::recall`. It is no news then.
    pub fn recall(&mut self, by: RecalledBy) {
        // It names every field, so none is added without a choice here.
        let Self {
            id: _,
            seq: _,
            say_id: _,
            author: _,
            name: _,
            color: _,
            at: _,
            delivery: _,
            bot: _,
            text,
            mentions,
            image,
            file,
            sticker,
            command,
            reply,
            recalled,
            live,
        } = self;
        text.clear();
        mentions.clear();
        (*image, *file, *sticker) = (None, None, None);
        (*command, *reply) = (None, None);
        (*recalled, *live) = (Some(by), false);
    }

    /// What a reply to it shows; `None` once recalled.
    pub fn excerpt(&self) -> Option<Excerpt> {
        let file = self.file.as_ref().map(|f| f.name.as_str());
        let author = (self.author, self.name.clone(), self.color);
        let (picture, sticker) = (self.image.is_some(), self.sticker.is_some());
        let excerpt = || Excerpt::new(author, &self.text, picture, file, sticker);
        self.recalled.is_none().then(excerpt)
    }

    /// Whether it is someone else's that calls on `user`, as `Chat::names`.
    pub fn names(&self, user: UserId) -> bool {
        let quotes = self.reply.as_ref().is_some_and(|q| q.names(user));
        self.author != user && (quotes || self.mentions.iter().any(|m| m.user == user))
    }

    /// The blobs it names, which the server must have to take it.
    pub fn blobs(&self) -> Vec<Hash> {
        let picture = self.image.iter().flat_map(|p| [p.full, p.thumb]);
        let file = self.file.as_ref().map(|f| f.hash);
        (picture.chain(file).chain(self.sticker.map(|s| s.hash))).collect()
    }

    /// The blobs to upload before it first goes. A sticker goes without:
    /// the server mostly has it, from its set or from a message, and answers
    /// `NotSaid` for one it lacks, which is then uploaded.
    pub fn uploads(&self) -> Vec<Hash> {
        match self.sticker {
            Some(_) => Vec::new(),
            None => self.blobs(),
        }
    }
}

/// Someone this user may mention: a person, or a bot.
#[derive(Clone, Copy, Debug)]
pub struct Person<'a> {
    pub id: UserId,
    pub name: &'a str,
    pub bot: bool,
}

/// The mentions of `people` in `text`, as the sender's client sends them.
/// At each `@`, a name and its suffix, such as "Ann#3f2a", name the one
/// person whose id it is, before any longer name that starts so. Else the
/// longest name that follows names everyone who has it, but a bot only
/// when no person has it: a bot never gets a mention meant for a person.
/// An `@` before no name names no one. At most `MAX_MENTIONS`, the first
/// ones.
pub fn mentions(text: &str, people: &[Person]) -> Vec<Mention> {
    let mut names: Vec<&str> = people.iter().map(|p| p.name).collect();
    names.retain(|n| !n.is_empty());
    names.sort_unstable();
    names.dedup();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(i) = text[at..].find('@') {
        let start = at + i;
        let after = &text[start + 1..];
        at = start + 1;
        let suffixed = |p: &&Person| {
            !p.name.is_empty()
                && after.starts_with(p.name)
                && after[p.name.len()..].starts_with(&id_suffix(p.id))
        };
        let picked = (people.iter().filter(suffixed)).max_by_key(|p| (!p.bot, p.name.len()));
        let (ids, len): (Vec<_>, _) = match picked {
            Some(p) => (vec![p.id], p.name.len() + id_suffix(p.id).len()),
            None => {
                let Some(name) = names.iter().find(|n| after.starts_with(**n)) else {
                    continue;
                };
                let holders: Vec<_> = people.iter().filter(|p| p.name == *name).collect();
                let person = holders.iter().any(|p| !p.bot);
                let named = holders.iter().filter(|p| !(person && p.bot));
                (named.map(|p| p.id).collect(), name.len())
            }
        };
        let end = start + 1 + len;
        let (Ok(start16), Ok(end16)) = (u16::try_from(start), u16::try_from(end)) else {
            break;
        };
        for user in ids {
            found.push(Mention {
                user,
                start: start16,
                end: end16,
            });
        }
        at = end;
    }
    found.truncate(MAX_MENTIONS);
    found
}

/// The mention of `id` that `mentions` resolves to `id` alone among
/// `people`: "@" and their name, with their suffix when someone else has
/// the same name, as `Names` compares names, when a longer name starts
/// with theirs and a space, or when the name alone names someone else
/// too. `None` when `id` is not in `people`, or when no text
/// names it alone: a bot whose name spells a person's name and suffix.
pub fn mention_text(id: UserId, people: &[Person]) -> Option<String> {
    let person = people.iter().find(|p| p.id == id)?;
    let alone = |text: &String| {
        // A space ends the name, as the field holds it once picked.
        let found = mentions(&format!("{text} "), people);
        found.len() == 1 && found[0].user == id
    };
    let names = Names::of(people.iter().map(|p| (p.id, p.name)));
    let plain = format!("@{}", person.name);
    let suffixed = plain.clone() + &id_suffix(id);
    // A longer name that starts with this one and a space, as "Ann Lee"
    // after "Ann", would take the plain mention once the user writes on.
    let longer = format!("{} ", person.name);
    let shared = names.suffix(id, person.name).is_some()
        || people
            .iter()
            .any(|p| p.id != id && p.name.starts_with(&longer));
    let plain = (!shared).then_some(plain);
    plain.into_iter().chain([suffixed]).find(alone)
}

/// Whether bot `b` hears its commands now: it is online, and its grant
/// within what it wants holds `CHAT_COMMANDS`.
pub fn hears_commands(b: &ExtensionInfo) -> bool {
    b.online && (b.grant & b.wants).contains(Scopes::CHAT_COMMANDS)
}

/// The command of a bot's that `text` invokes, by the name `invoked`
/// gives: `picked`, the one the user picked, while it has that name; else
/// the one bot that `hears_commands` and declares the name. `None` when no
/// bot or several do, so the user picks one.
pub fn command(text: &str, picked: Option<Invoke>, bots: &[ExtensionInfo]) -> Option<Invoke> {
    let (name, _) = invoked(text)?;
    if let Some(picked) = picked.filter(|p| p.name == name) {
        return Some(picked);
    }
    let hears = |b: &&ExtensionInfo| hears_commands(b) && b.commands.iter().any(|c| c.name == name);
    let mut owners = bots.iter().filter(hears);
    match (owners.next(), owners.next()) {
        (Some(bot), None) => Some(Invoke {
            bot: bot.id,
            name: name.into(),
        }),
        _ => None,
    }
}

/// The window of a channel the store keeps, and the older pages, hold
/// every numbered line of both kinds between their oldest and newest seq:
/// a line leaves the window oldest first, whatever its kind.
#[derive(Default)]
struct Channel {
    /// The window's messages. In time order.
    lines: Vec<Line>,
    /// The window's presence lines. In seq order.
    events: Vec<Presence>,
    /// Numbered messages older than every numbered line in the window, in
    /// memory alone; only the open channel has any. In time order.
    older: Vec<Line>,
    /// As `older`, the presence lines. In seq order.
    older_events: Vec<Presence>,
    /// The lines held reach the channel's first line.
    start: bool,
}

impl Channel {
    fn all(&self) -> impl Iterator<Item = &Line> {
        self.older.iter().chain(&self.lines)
    }

    fn all_events(&self) -> impl Iterator<Item = &Presence> {
        self.older_events.iter().chain(&self.events)
    }

    fn has_older(&self) -> bool {
        !self.older.is_empty() || !self.older_events.is_empty()
    }

    /// Takes the window's oldest numbered line of either kind out while
    /// it holds more than `RETAIN`. One goes to the older pages when the
    /// channel is open and it is `added`, or older pages exist that it
    /// adjoins; else the lines held no longer reach the start.
    fn trim(&mut self, open: bool, added: Kept, gone: &mut Vec<Gone>) -> bool {
        let mut kept = true;
        while self.lines.iter().filter(|l| l.seq.is_some()).count() + self.events.len() > RETAIN {
            let line = (self.lines.iter().enumerate())
                .filter_map(|(i, l)| Some((l.seq?, i)))
                .min();
            let event = self.events.first().map(|e| e.seq);
            let older = |c: &Self, this| open && (this || c.has_older());
            match (line, event) {
                (Some((seq, i)), e) if e.is_none_or(|e| seq < e) => {
                    let out = self.lines.remove(i);
                    let this = added == Kept::Line(out.id);
                    gone.push(Gone::Line(out.id));
                    kept &= !this;
                    match older(self, this) {
                        true => insert(&mut self.older, out),
                        false => self.start = false,
                    }
                }
                _ => {
                    let out = self.events.remove(0);
                    let this = added == Kept::Event(out.seq);
                    gone.push(Gone::Event(out.seq));
                    kept &= !this;
                    match older(self, this) {
                        true => insert_event(&mut self.older_events, out),
                        false => self.start = false,
                    }
                }
            }
        }
        kept
    }
}

/// The line `Channel::trim` follows, by its kind's own key.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kept {
    Line(i64),
    Event(u64),
}

/// A line the store must not keep: a message by its id, a presence line
/// by its seq.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gone {
    Line(i64),
    Event(u64),
}

/// What `Chats::add` or `Chats::add_event` did with a line.
pub struct Added {
    /// The line is in the window the store keeps.
    pub kept: bool,
    /// The lines not in that window now, which the store must not keep:
    /// those that left it, and the line itself when it did not stay, as a
    /// failed line of the store's that a page confirms.
    pub gone: Vec<Gone>,
}

#[derive(Default)]
pub struct Chats {
    channels: HashMap<ChannelId, Channel>,
    /// The channel whose chat the user sees, which alone keeps older pages.
    open: Option<ChannelId>,
}

/// Puts the line in time order. Lines of one millisecond go in the
/// server's order, as a page comes after the newer lines it precedes.
fn insert(lines: &mut Vec<Line>, line: Line) {
    let order = |l: &Line| (l.at, l.seq.unwrap_or(u64::MAX), l.id);
    let at = lines.partition_point(|l| order(l) <= order(&line));
    lines.insert(at, line);
}

/// Puts the presence line in seq order.
fn insert_event(events: &mut Vec<Presence>, event: Presence) {
    let at = events.partition_point(|e| e.seq < event.seq);
    events.insert(at, event);
}

impl Chats {
    /// Oldest first.
    pub fn lines(&self, channel: ChannelId) -> impl Iterator<Item = &Line> {
        self.channels
            .get(&channel)
            .into_iter()
            .flat_map(Channel::all)
    }

    /// The channel's presence lines, oldest first.
    pub fn events(&self, channel: ChannelId) -> impl Iterator<Item = &Presence> {
        (self.channels.get(&channel).into_iter()).flat_map(Channel::all_events)
    }

    /// Opens `channel`, and drops the older pages of every other one.
    pub fn open(&mut self, channel: Option<ChannelId>) {
        self.open = channel;
        for (id, c) in &mut self.channels {
            if Some(*id) != channel && c.has_older() {
                c.older.clear();
                c.older_events.clear();
                c.start = false;
            }
        }
    }

    pub fn is_open(&self, channel: ChannelId) -> bool {
        self.open == Some(channel)
    }

    /// Puts the line in time order. Only the newest `RETAIN` numbered lines
    /// of both kinds stay in the window, by seq, as the server's clock may
    /// step back; a line not numbered yet stays there too: one sending
    /// until its echo finds it, one failed until the user resends or
    /// discards it. A line that leaves the window goes to the older pages
    /// of the open channel when it is one, or would leave a gap between
    /// them and the window.
    pub fn add(&mut self, channel: ChannelId, line: Line) -> Added {
        let open = self.open == Some(channel);
        let c = self.channels.entry(channel).or_default();
        let id = line.id;
        insert(&mut c.lines, line);
        let mut gone = Vec::new();
        let kept = c.trim(open, Kept::Line(id), &mut gone);
        Added { kept, gone }
    }

    /// Puts the presence line in seq order, as `add` does a message; one
    /// held already changes nothing and is not kept again.
    pub fn add_event(&mut self, channel: ChannelId, event: Presence) -> Added {
        let open = self.open == Some(channel);
        let c = self.channels.entry(channel).or_default();
        let seq = event.seq;
        if c.all_events().any(|e| e.seq == seq) {
            return Added {
                kept: false,
                gone: Vec::new(),
            };
        }
        insert_event(&mut c.events, event);
        let mut gone = Vec::new();
        let kept = c.trim(open, Kept::Event(seq), &mut gone);
        Added { kept, gone }
    }

    /// The oldest seq of either kind the channel holds: a page goes back
    /// from it.
    pub fn oldest(&self, channel: ChannelId) -> Option<u64> {
        let lines = self.lines(channel).filter_map(|l| l.seq);
        lines.chain(self.events(channel).map(|e| e.seq)).min()
    }

    /// The seq of the newest message the channel holds: presence lines
    /// are never unread.
    pub fn newest(&self, channel: ChannelId) -> Option<u64> {
        self.lines(channel).filter_map(|l| l.seq).max()
    }

    /// The seq of the newest message the channel holds that is not recalled.
    pub fn newest_left(&self, channel: ChannelId) -> Option<u64> {
        let left = self.lines(channel).filter(|l| l.recalled.is_none());
        left.filter_map(|l| l.seq).max()
    }

    /// The newest seq of either kind the channel holds: one past it that
    /// the server has is a gap.
    pub fn tail(&self, channel: ChannelId) -> Option<u64> {
        let lines = self.lines(channel).filter_map(|l| l.seq);
        lines.chain(self.events(channel).map(|e| e.seq)).max()
    }

    /// The latest server's stamp on a line of either kind the channel holds,
    /// 0 with none. The chat places a message not numbered yet by its time:
    /// it takes this one as it goes when the device's clock is slow.
    pub fn latest(&self, channel: ChannelId) -> u64 {
        let lines = self.lines(channel).filter(|l| l.seq.is_some());
        let events = self.events(channel).map(|e| e.at);
        lines.map(|l| l.at).chain(events).max().unwrap_or(0)
    }

    /// The channel holds the line `seq`, of either kind.
    pub fn holds(&self, channel: ChannelId, seq: u64) -> bool {
        self.lines(channel).any(|l| l.seq == Some(seq))
            || self.events(channel).any(|e| e.seq == seq)
    }

    pub fn start(&self, channel: ChannelId) -> bool {
        self.channels.get(&channel).is_some_and(|c| c.start)
    }

    /// The lines held reach the channel's first line.
    pub fn reached_start(&mut self, channel: ChannelId) {
        self.channels.entry(channel).or_default().start = true;
    }

    /// Drops the numbered lines of both kinds older than `seq`, and
    /// returns those in the window: lines that may not adjoin the newer
    /// ones.
    pub fn cut(&mut self, channel: ChannelId, seq: u64) -> Vec<Gone> {
        let Some(c) = self.channels.get_mut(&channel) else {
            return Vec::new();
        };
        let before = |l: &Line| l.seq.is_some_and(|s| s < seq);
        c.older.clear();
        c.older_events.clear();
        c.start = false;
        let lines = c
            .lines
            .iter()
            .filter(|l| before(l))
            .map(|l| Gone::Line(l.id));
        let events = c.events.iter().filter(|e| e.seq < seq);
        let gone = lines.chain(events.map(|e| Gone::Event(e.seq))).collect();
        c.lines.retain(|l| !before(l));
        c.events.retain(|e| e.seq >= seq);
        gone
    }

    /// Drops every numbered line of both kinds, and returns those in the
    /// window.
    pub fn cut_all(&mut self) -> Vec<Gone> {
        let channels: Vec<_> = self.channels.keys().copied().collect();
        let cut = |c| self.cut(c, u64::MAX);
        channels.into_iter().flat_map(cut).collect()
    }

    /// The line of the server's message `seq`, in whichever channel.
    pub fn numbered(&self, seq: u64) -> Option<&Line> {
        self.all().map(|(_, l)| l).find(|l| l.seq == Some(seq))
    }

    /// This user's line `say_id` that the server has not numbered yet:
    /// every other user's line comes numbered.
    pub fn unsent(&self, say_id: SayId) -> Option<&Line> {
        (self.all().map(|(_, l)| l)).find(|l| l.seq.is_none() && l.say_id == say_id)
    }

    /// Takes the line out of whichever channel holds it.
    pub fn take(&mut self, id: i64) -> Option<(ChannelId, Line)> {
        self.channels.iter_mut().find_map(|(channel, c)| {
            let lines = [&mut c.older, &mut c.lines].into_iter();
            let line = lines
                .into_iter()
                .find_map(|lines| Some(lines.remove(lines.iter().position(|l| l.id == id)?)))?;
            Some((*channel, line))
        })
    }

    /// Every line of every channel, with its channel.
    pub fn all(&self) -> impl Iterator<Item = (ChannelId, &Line)> {
        (self.channels.iter()).flat_map(|(id, c)| c.all().map(move |l| (*id, l)))
    }

    /// Drops each channel `keep` refuses, and returns its lines in the
    /// window.
    pub fn retain(&mut self, keep: impl Fn(ChannelId) -> bool) -> Vec<Gone> {
        let mut gone = Vec::new();
        self.channels.retain(|channel, c| {
            let kept = keep(*channel);
            if !kept {
                gone.extend(c.lines.iter().map(|l| Gone::Line(l.id)));
                gone.extend(c.events.iter().map(|e| Gone::Event(e.seq)));
            }
            kept
        });
        gone
    }

    pub fn find(&self, id: i64) -> Option<(ChannelId, &Line)> {
        self.all().find(|(_, l)| l.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(user: u8, start: u16, end: u16) -> Mention {
        Mention {
            user: UserId([user; 32]),
            start,
            end,
        }
    }

    #[test]
    fn a_mention_is_the_longest_name_after_an_at() {
        let people = [person(1, "林舟"), person(2, "阿岚"), person(3, "阿岚岚")];
        assert_eq!(mentions("@林舟 八点", &people), [at(1, 0, 7)]);
        assert_eq!(
            mentions("问@阿岚岚和@阿岚", &people),
            [at(3, 3, 13), at(2, 16, 23)]
        );
        assert_eq!(mentions("a@b @ @@", &people), []);
        assert_eq!(mentions("@林舟", &[]), [], "no one to name");
        let many = "@林舟 ".repeat(MAX_MENTIONS + 1);
        assert_eq!(mentions(&many, &people).len(), MAX_MENTIONS);
    }

    /// A name two people share names both, unless the text gives the
    /// suffix that tells one from the other.
    #[test]
    fn a_shared_name_names_each_holder_or_the_one_its_suffix_names() {
        let other = UserId([0x2a; 32]);
        let people = [person(0x3f, "Ann"), person(0x2a, "Ann")];
        let both = mentions("hi @Ann", &people);
        assert_eq!(both.len(), 2);
        assert!(both.iter().all(|m| (m.start, m.end) == (3, 7)));
        let one = format!("hi @Ann{} ok", id_suffix(other));
        assert_eq!(
            mentions(&one, &people),
            [Mention {
                user: other,
                start: 3,
                end: 12
            }]
        );
        assert!(howl_proto::valid_mentions(&one, &mentions(&one, &people)));
        assert!(howl_proto::valid_mentions("hi @Ann", &both));
    }

    /// A bot never gets a mention meant for a person: a name with a
    /// person's suffix names that person first, even when a bot's longer
    /// name spells it out, and a name a person and a bot share names the
    /// person alone.
    #[test]
    fn a_bot_gets_no_mention_meant_for_a_person() {
        let ann = person(0x3f, "Ann");
        let suffixed = format!("Ann{}", id_suffix(ann.id));
        let posing = Person {
            bot: true,
            ..person(9, &suffixed)
        };
        let twin = Person {
            bot: true,
            ..person(8, "Ann")
        };
        let people = [ann, posing, twin];
        let text = format!("hi @{suffixed}");
        assert_eq!(
            mentions(&text, &people),
            [Mention {
                user: ann.id,
                start: 3,
                end: 12
            }]
        );
        let users = |text: &str| mentions(text, &people).into_iter().map(|m| m.user);
        assert!(users("hi @Ann").eq([ann.id]), "the person alone");
        let dice = Person {
            bot: true,
            ..person(7, "Dice")
        };
        assert!(
            mentions("@Dice", &[ann, dice])
                .iter()
                .all(|m| m.user == dice.id)
        );
    }

    /// The text that mentions one person names them alone: their name
    /// while no one else has it, else with their suffix too, as the
    /// members show it; a person and a bot of one name each get their
    /// suffix. A bot posing as a person's suffixed name has none.
    #[test]
    fn a_mention_text_names_its_person_alone() {
        let ann = person(0x3f, "Ann");
        let anne = person(0x10, "Anne");
        let twin = person(0x2a, "Ann");
        let bot = Person {
            bot: true,
            ..person(8, "Ann")
        };
        let suffixed = format!("Ann{}", id_suffix(ann.id));
        let posing = Person {
            bot: true,
            ..person(9, &suffixed)
        };
        let text = |id: u8, people: &[Person]| mention_text(UserId([id; 32]), people);
        assert_eq!(text(0x3f, &[ann, anne]).as_deref(), Some("@Ann"));
        assert_eq!(text(0x10, &[ann, anne]).as_deref(), Some("@Anne"));
        assert_eq!(text(0x3f, &[ann, twin]).as_deref(), Some("@Ann#3f3f"));
        assert_eq!(text(0x3f, &[ann, bot]).as_deref(), Some("@Ann#3f3f"));
        assert_eq!(text(8, &[ann, bot]).as_deref(), Some("@Ann#0808"));
        let composed = person(4, "Jos\u{e9}");
        let decomposed = person(5, "Jose\u{301}");
        let both = [composed, decomposed];
        assert_eq!(
            text(4, &both).as_deref(),
            Some("@Jos\u{e9}#0404"),
            "as shown"
        );
        assert_eq!(text(9, &[ann, posing]), None);
        let lee = person(0x11, "Ann Lee");
        assert_eq!(
            text(0x3f, &[ann, lee]).as_deref(),
            Some("@Ann#3f3f"),
            "a longer name goes on with a space"
        );
        let written = "@Ann#3f3f Lee, here";
        assert_eq!(mentions(written, &[ann, lee])[0].user, ann.id);
        assert_eq!(text(0x11, &[ann, lee]).as_deref(), Some("@Ann Lee"));
        assert_eq!(text(7, &[ann]), None, "not among the people");
    }

    fn numbered(seq: u64) -> Line {
        Line {
            id: seq as i64,
            seq: Some(seq),
            say_id: SayId([0; 6]),
            author: UserId([2; 32]),
            name: "Bob".into(),
            color: Color::default(),
            at: seq,
            text: "hi".into(),
            mentions: Vec::new(),
            image: None,
            file: None,
            delivery: Delivery::Sent,
            bot: false,
            command: None,
            reply: None,
            recalled: None,
            live: false,
            sticker: None,
        }
    }

    /// A line that says all a line can keeps its place, its author and its
    /// time through a recall, and nothing it said.
    #[test]
    fn a_recall_takes_all_a_line_says() {
        let hash = Hash([1; 32]);
        let mut line = Line {
            mentions: vec![at(3, 0, 1)],
            image: Some(Picture {
                full: hash,
                thumb: hash,
                width: 1,
                height: 1,
            }),
            file: Some(ChatFile {
                hash,
                name: "a.zip".into(),
                size: 1,
            }),
            sticker: Some(Sticker {
                hash,
                width: 1,
                height: 1,
            }),
            command: Some(Invoke {
                bot: UserId([3; 32]),
                name: "roll".into(),
            }),
            reply: Some(Quote { seq: 1, said: None }),
            live: true,
            ..numbered(2)
        };
        line.recall(RecalledBy::Admin);
        let left = Line {
            text: String::new(),
            recalled: Some(RecalledBy::Admin),
            ..numbered(2)
        };
        assert_eq!(line, left);
    }

    fn event(seq: u64) -> Presence {
        Presence {
            seq,
            user: UserId([2; 32]),
            name: "Bob".into(),
            color: Color::default(),
            at: seq,
            from: None,
            to: None,
        }
    }

    /// The window holds `RETAIN` numbered lines of both kinds, the oldest
    /// of either going first, so it never skips a line between its oldest
    /// and newest. Only messages count as the newest for unread; a page
    /// goes back from the oldest line of either kind, and a gap shows past
    /// the newest of either.
    #[test]
    fn the_window_holds_both_kinds_and_drops_the_oldest_of_either() {
        let lobby = ChannelId(1);
        let mut chats = Chats::default();
        let mut gone = Vec::new();
        for seq in 1..=RETAIN as u64 {
            let added = match seq % 2 {
                0 => chats.add_event(lobby, event(seq)),
                _ => chats.add(lobby, numbered(seq)),
            };
            assert!(added.kept);
            gone.extend(added.gone);
        }
        assert!(gone.is_empty());
        let added = chats.add_event(lobby, event(RETAIN as u64 + 1));
        assert_eq!(added.gone, [Gone::Line(1)]);
        let added = chats.add(lobby, numbered(RETAIN as u64 + 2));
        assert_eq!(added.gone, [Gone::Event(2)]);
        assert_eq!(chats.oldest(lobby), Some(3));
        assert_eq!(chats.newest(lobby), Some(RETAIN as u64 + 2));
        assert_eq!(chats.tail(lobby), Some(RETAIN as u64 + 2));
        let again = chats.add_event(lobby, event(4));
        assert!(!again.kept && again.gone.is_empty(), "held already");
        let added = chats.add_event(lobby, event(RETAIN as u64 + 3));
        assert_eq!(chats.tail(lobby), Some(RETAIN as u64 + 3));
        assert_eq!(chats.newest(lobby), Some(RETAIN as u64 + 2));
        assert_eq!(added.gone, [Gone::Line(3)]);

        let cut = chats.cut(lobby, RETAIN as u64);
        assert_eq!(cut.len(), RETAIN - 4);
        assert!(cut.contains(&Gone::Event(4)) && cut.contains(&Gone::Line(5)));
        assert_eq!(chats.oldest(lobby), Some(RETAIN as u64));
        assert_eq!(chats.events(lobby).count(), 3);
    }

    fn person(n: u8, name: &str) -> Person<'_> {
        Person {
            id: UserId([n; 32]),
            name,
            bot: false,
        }
    }

    fn bot(n: u8, grant: Scopes, online: bool, commands: &[&str]) -> ExtensionInfo {
        let commands = (commands.iter())
            .map(|c| howl_proto::Command {
                name: (*c).into(),
                args: String::new(),
                about: String::new(),
            })
            .collect();
        ExtensionInfo {
            id: UserId([n; 32]),
            name: format!("bot{n}"),
            avatar: None,
            version: "1".into(),
            wants: Scopes::ALL,
            grant,
            decided: Scopes::ALL,
            enabled: true,
            online,
            by: None,
            at: 0,
            new_name: None,
            about: String::new(),
            commands,
        }
    }

    /// A typed command goes to its one bot online that may hear it: none
    /// or two such bots leave the choice to the user.
    #[test]
    fn a_command_resolves_to_its_one_bot() {
        let hears = Scopes::CHAT_COMMANDS;
        let dice = bot(1, hears, true, &["roll", "flip"]);
        let to =
            |text: &str, bots: &[ExtensionInfo]| command(text, None, bots).map(|i| (i.bot, i.name));
        let roll = Some((dice.id, "roll".to_owned()));
        assert_eq!(to("/roll 2d20", std::slice::from_ref(&dice)), roll);
        assert_eq!(to("/roll", std::slice::from_ref(&dice)), roll);
        assert_eq!(
            to("/flip\nnow", std::slice::from_ref(&dice)),
            Some((dice.id, "flip".into()))
        );
        for text in ["roll", "/rolls", "/roll2d20", " /roll", "/", "hi /roll"] {
            assert_eq!(to(text, std::slice::from_ref(&dice)), None, "{text}");
        }
        let unheard = bot(2, Scopes::CHAT_WRITE, true, &["roll"]);
        let offline = bot(3, hears, false, &["roll"]);
        assert_eq!(to("/roll", &[dice.clone(), unheard, offline]), roll);
        let wants_less = ExtensionInfo {
            wants: Scopes::CHAT_WRITE,
            ..bot(4, hears, true, &["roll"])
        };
        assert_eq!(to("/roll", &[dice.clone(), wants_less]), roll);
        assert_eq!(to("/roll", &[]), None);
        let twin = bot(5, hears, true, &["roll"]);
        assert_eq!(
            to("/roll", &[dice.clone(), twin.clone()]),
            None,
            "two bots: the user picks"
        );
        let picked = Invoke {
            bot: twin.id,
            name: "roll".into(),
        };
        let both = [dice.clone(), twin];
        let with = |text| command(text, Some(picked.clone()), &both);
        assert_eq!(with("/roll 2d20"), Some(picked.clone()), "the one picked");
        assert_eq!(with("/rolls"), None, "the text names another");
        assert_eq!(
            with("/flip").map(|i| i.bot),
            Some(dice.id),
            "the typed name"
        );
        assert_eq!(
            to("/flip", &[dice, bot(6, hears, true, &["roll"])]),
            Some((UserId([1; 32]), "flip".into()))
        );
    }
}
