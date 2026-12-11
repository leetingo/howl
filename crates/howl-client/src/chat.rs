//! A server's chat as this client holds it, by channel: each channel's last
//! `RETAIN` messages the server numbered, which the store keeps too, and
//! every message of this user's that it has not. The channel open also
//! holds, in memory alone, the older pages the user asked for.

use std::collections::HashMap;

use howl_proto::{ChannelId, ChatFile, Hash, MAX_MENTIONS, Mention, Picture, SayId};

use crate::view::{Color, Delivery, UserId, id_suffix};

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
    /// The server's stamp once sent, this device's clock before.
    pub at: u64,
    pub text: String,
    pub mentions: Vec<Mention>,
    pub image: Option<Picture>,
    pub file: Option<ChatFile>,
    pub delivery: Delivery,
    /// News to this run: it came as `ServerMsg::Chat`, or in a `History`
    /// that caught up after the link dropped; not in the first `History` of
    /// a channel, a page, or from disk.
    pub live: bool,
}

impl Line {
    /// The blobs it names, which the server must store before it goes.
    pub fn blobs(&self) -> Vec<Hash> {
        let picture = self.image.iter().flat_map(|p| [p.full, p.thumb]);
        picture.chain(self.file.as_ref().map(|f| f.hash)).collect()
    }
}

/// A person this user may mention: their id and name.
pub type Person<'a> = (UserId, &'a str);

/// The mentions of `people` in `text`, as the sender's client sends them:
/// at each `@`, the longest name of theirs that follows. A name and its
/// suffix, such as "Ann#3f2a", name the one person whose id it is; a name
/// alone names everyone who has it. An `@` before no name names no one.
/// At most `MAX_MENTIONS`, the first ones.
pub fn mentions(text: &str, people: &[Person]) -> Vec<Mention> {
    let mut names: Vec<&str> = people.iter().map(|(_, n)| *n).collect();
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
        let Some(name) = names.iter().find(|n| after.starts_with(**n)) else {
            continue;
        };
        let rest = &after[name.len()..];
        let holders = people.iter().filter(|(_, n)| n == name).map(|(id, _)| *id);
        let picked = holders.clone().find(|id| rest.starts_with(&id_suffix(*id)));
        let (ids, end): (Vec<_>, _) = match picked {
            Some(id) => (vec![id], start + 1 + name.len() + id_suffix(id).len()),
            None => (holders.collect(), start + 1 + name.len()),
        };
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

#[derive(Default)]
struct Channel {
    /// The window the store keeps. In time order.
    lines: Vec<Line>,
    /// Numbered lines older than every numbered one in `lines`, in memory
    /// alone; only the open channel has any. In time order.
    older: Vec<Line>,
    /// The lines held reach the channel's first message.
    start: bool,
}

impl Channel {
    fn all(&self) -> impl Iterator<Item = &Line> {
        self.older.iter().chain(&self.lines)
    }
}

/// What `Chats::add` did with a line.
pub struct Added {
    /// The line is in the window the store keeps.
    pub kept: bool,
    /// The lines not in that window now, which the store must not keep:
    /// those that left it, and the line itself when it did not stay, as a
    /// failed line of the store's that a page confirms.
    pub gone: Vec<i64>,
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

impl Chats {
    /// Oldest first.
    pub fn lines(&self, channel: ChannelId) -> impl Iterator<Item = &Line> {
        self.channels
            .get(&channel)
            .into_iter()
            .flat_map(Channel::all)
    }

    /// Opens `channel`, and drops the older pages of every other one.
    pub fn open(&mut self, channel: Option<ChannelId>) {
        self.open = channel;
        for (id, c) in &mut self.channels {
            if Some(*id) != channel && !c.older.is_empty() {
                c.older.clear();
                c.start = false;
            }
        }
    }

    pub fn is_open(&self, channel: ChannelId) -> bool {
        self.open == Some(channel)
    }

    /// Puts the line in time order. Only the newest `RETAIN` numbered lines
    /// stay in the window, by seq, as the server's clock may step back; a
    /// line not numbered yet stays there too: one sending until its echo
    /// finds it, one failed until the user resends or discards it. A line
    /// that leaves the window goes to the older pages of the open channel
    /// when it is one, or would leave a gap between them and the window.
    pub fn add(&mut self, channel: ChannelId, line: Line) -> Added {
        let open = self.open == Some(channel);
        let c = self.channels.entry(channel).or_default();
        let id = line.id;
        insert(&mut c.lines, line);
        let mut added = Added {
            kept: true,
            gone: Vec::new(),
        };
        while c.lines.iter().filter(|l| l.seq.is_some()).count() > RETAIN {
            let oldest = (c.lines.iter().enumerate())
                .filter_map(|(i, l)| Some((l.seq?, i)))
                .min();
            let out = c.lines.remove(oldest.unwrap().1);
            added.kept &= out.id != id;
            added.gone.push(out.id);
            if open && (out.id == id || !c.older.is_empty()) {
                insert(&mut c.older, out);
            } else {
                c.start = false;
            }
        }
        added
    }

    /// The oldest seq the channel holds.
    pub fn oldest(&self, channel: ChannelId) -> Option<u64> {
        self.lines(channel).filter_map(|l| l.seq).min()
    }

    /// The newest seq the channel holds.
    pub fn newest(&self, channel: ChannelId) -> Option<u64> {
        self.lines(channel).filter_map(|l| l.seq).max()
    }

    pub fn start(&self, channel: ChannelId) -> bool {
        self.channels.get(&channel).is_some_and(|c| c.start)
    }

    /// The lines held reach the channel's first message.
    pub fn reached_start(&mut self, channel: ChannelId) {
        self.channels.entry(channel).or_default().start = true;
    }

    /// Drops the numbered lines older than `seq`, and returns the ids of
    /// those in the window: lines that may not adjoin the newer ones.
    pub fn cut(&mut self, channel: ChannelId, seq: u64) -> Vec<i64> {
        let Some(c) = self.channels.get_mut(&channel) else {
            return Vec::new();
        };
        let before = |l: &Line| l.seq.is_some_and(|s| s < seq);
        c.older.clear();
        c.start = false;
        let gone = c.lines.iter().filter(|l| before(l)).map(|l| l.id).collect();
        c.lines.retain(|l| !before(l));
        gone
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

    /// Drops each channel `keep` refuses, and returns the ids of its lines
    /// in the window.
    pub fn retain(&mut self, keep: impl Fn(ChannelId) -> bool) -> Vec<i64> {
        let mut gone = Vec::new();
        self.channels.retain(|channel, c| {
            let kept = keep(*channel);
            if !kept {
                gone.extend(c.lines.iter().map(|l| l.id));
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
        let people = [
            (UserId([1; 32]), "林舟"),
            (UserId([2; 32]), "阿岚"),
            (UserId([3; 32]), "阿岚岚"),
        ];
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
        let (ann, other) = (UserId([0x3f; 32]), UserId([0x2a; 32]));
        let people = [(ann, "Ann"), (other, "Ann")];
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
}
