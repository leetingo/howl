//! The notifications page: who mentioned or replied to this user and who
//! started to share where this user was, newest first. Both are the
//! core's: the mentions, in every channel, and whether this user read
//! them, it keeps across devices; the share starts it heard on this
//! device.

use std::collections::HashMap;

use howl_client::{ChannelId, Color, Server, ServerKey, ShareId, ShareKind, Update, UserId};

use crate::images::{self, Face};
use crate::language::Word;
use crate::scene::{Said, clock, day_heading, initial};
use crate::share;
use crate::strings;

/// Where opening an inbox entry or notification lands once its server
/// is online.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteTarget {
    Chat,
    Channel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    /// The message that names this user.
    Mention(Said),
    /// The message that replies to one of this user's.
    Reply(Said),
    /// A share of its kind started.
    Share(ShareId, ShareKind),
}

impl What {
    /// The words of the message.
    pub fn words(&self) -> Option<String> {
        match self {
            What::Mention(said) | What::Reply(said) => Some(said.words()),
            What::Share(..) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Unique in this run.
    pub id: u64,
    /// A mention's message, by the server's number.
    pub seq: Option<u64>,
    pub what: What,
    pub server: ServerKey,
    pub server_label: String,
    pub channel_id: ChannelId,
    /// As it is named now.
    pub channel: String,
    pub who: UserId,
    pub name: String,
    /// A bot said it, as the server marked it: the 机器人 tag follows the
    /// name.
    pub bot: bool,
    /// As the server gave it, for a face once they are gone.
    pub color: Color,
    /// By the server's clock: when the message came, or the share began.
    pub at_ms: u64,
    pub read: bool,
}

/// Where a share an entry names is, as its server states it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShareNow {
    Runs,
    Ended,
    /// The server is not in a session that listed its shares.
    Unknown,
}

/// What the core marks as this user reads entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// The channel is read up to the message `seq`.
    Chat {
        server: ServerKey,
        channel: ChannelId,
        seq: u64,
    },
    /// This user saw that the share started.
    Share { server: ServerKey, share: ShareId },
}

impl Entry {
    fn share_now(&self, servers: &[Server]) -> Option<ShareNow> {
        let What::Share(id, _) = self.what else {
            return None;
        };
        let room = (servers.iter().find(|s| s.key == self.server)).and_then(|s| s.room.as_ref());
        let Some(room) = room.filter(|r| r.shares_known) else {
            return Some(ShareNow::Unknown);
        };
        let runs = (room.members.iter()).any(|m| m.sharing.is_some_and(|s| s.id == id));
        Some(if runs {
            ShareNow::Runs
        } else {
            ShareNow::Ended
        })
    }

    /// Whether 观看 shows: the share still runs, and this device may watch
    /// it, by `share::may_watch`, on a device that `decodes` a share.
    pub fn watchable(&self, servers: &[Server], decodes: bool) -> bool {
        let What::Share(id, _) = self.what else {
            return false;
        };
        let room = (servers.iter().find(|s| s.key == self.server)).and_then(|s| s.room.as_ref());
        room.is_some_and(|r| {
            (r.members.iter()).any(|m| {
                m.sharing
                    .is_some_and(|s| s.id == id && share::may_watch(r, m.id, &s, decodes))
            })
        })
    }

    /// The line under the name: the server, the channel, and 已结束 for a
    /// share the server says ended.
    pub fn place(&self, servers: &[Server]) -> String {
        let mut parts = vec![self.server_label.as_str(), self.channel.as_str()];
        if self.share_now(servers) == Some(ShareNow::Ended) {
            parts.push(strings::ENDED.get());
        }
        strings::dotted(&parts)
    }

    pub fn does(&self) -> Word {
        match self.what {
            What::Mention(_) => strings::MENTIONED_YOU,
            What::Reply(_) => strings::REPLIED_TO_YOU,
            What::Share(_, ShareKind::Camera) => strings::STARTED_CAMERA,
            What::Share(_, ShareKind::Screen) => strings::STARTED_SHARING,
            What::Share(_, ShareKind::Window) => strings::STARTED_WINDOW,
        }
    }

    pub fn target(&self) -> NoteTarget {
        match self.what {
            What::Mention(_) | What::Reply(_) => NoteTarget::Chat,
            What::Share(..) => NoteTarget::Channel,
        }
    }

    pub fn face(&self, servers: &[Server]) -> Face {
        let member = servers
            .iter()
            .find(|s| s.key == self.server)
            .and_then(|s| s.room.as_ref())
            .and_then(|r| r.members.iter().find(|m| m.id == self.who));
        match member {
            Some(m) => images::member_face(m),
            None => Face {
                initial: initial(&self.name),
                color: self.color,
                picture: None,
            },
        }
    }

    /// What assistive technology reads for this entry.
    pub fn spoken(&self, servers: &[Server]) -> String {
        let place = self.place(servers);
        let time = clock(self.at_ms);
        let name = match self.bot {
            true => strings::bot_name(&self.name),
            false => self.name.clone(),
        };
        let did = strings::did(&name, self.does().get());
        let mut parts = vec![did, place, time];
        parts.extend(self.what.words());
        if !self.read {
            parts.push(strings::UNREAD.get().to_owned());
        }
        strings::spoken(&parts.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// What the core marks as this user reads the entry.
    fn mark(&self) -> Mark {
        match (&self.what, self.seq) {
            (What::Share(share, _), _) => Mark::Share {
                server: self.server,
                share: *share,
            },
            (What::Mention(_) | What::Reply(_), seq) => Mark::Chat {
                server: self.server,
                channel: self.channel_id,
                seq: seq.unwrap_or_default(),
            },
        }
    }
}

/// The core's word an entry stands for, which keeps its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Key {
    Mention(u64),
    Share(ShareId),
}

/// What the page lists, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inbox {
    entries: Vec<Entry>,
    next: u64,
    /// The id of each entry, by server and what it stands for, so it stays
    /// as the core sends it again.
    ids: HashMap<(ServerKey, Key), u64>,
}

impl Inbox {
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn entry(&self, id: u64) -> Option<Entry> {
        self.entries.iter().find(|e| e.id == id).cloned()
    }

    /// Entries grouped with each day's heading before its first entry.
    pub fn grouped(&self, now_ms: u64) -> Vec<(Option<String>, Entry)> {
        let mut last = String::new();
        self.entries
            .iter()
            .map(|e| {
                let day = day_heading(e.at_ms, now_ms);
                let head = (day != last).then(|| day.clone());
                last = day;
                (head, e.clone())
            })
            .collect()
    }

    pub fn unread(&self) -> bool {
        self.entries.iter().any(|e| !e.read)
    }

    /// Marks the entry `id` read, or every one for `None`. What the core
    /// must mark: the channel of each mention up to it, by server, and
    /// each share start.
    pub fn read(&mut self, id: Option<u64>) -> Vec<Mark> {
        let mut marks: Vec<Mark> = Vec::new();
        let picked = (self.entries.iter_mut()).filter(|e| id.is_none_or(|id| e.id == id));
        for e in picked.filter(|e| !e.read) {
            e.read = true;
            let mark = e.mark();
            let same = marks.iter_mut().find_map(|m| match (m, mark) {
                (
                    Mark::Chat {
                        server,
                        channel,
                        seq,
                    },
                    Mark::Chat {
                        server: s,
                        channel: c,
                        seq: newer,
                    },
                ) if (*server, *channel) == (s, c) => Some((seq, newer)),
                _ => None,
            });
            match same {
                Some((seq, newer)) => *seq = (*seq).max(newer),
                None => marks.push(mark),
            }
        }
        marks
    }

    /// Takes in the core's `blocks`: each server's mentions and share
    /// starts, in place of those listed.
    pub fn pass(&mut self, blocks: &[Update]) {
        for block in blocks {
            if let Update::Servers(all) = block {
                self.list(all);
            }
        }
    }

    fn list(&mut self, servers: &[Server]) {
        let kept = |k: &ServerKey| servers.iter().any(|s| s.key == *k);
        self.ids.retain(|(k, _), _| kept(k));
        self.entries.clear();
        for s in servers {
            let Some(room) = s.room.as_ref() else {
                continue;
            };
            let channel = |id| room.channel(id).map(|c| c.name.clone());
            for m in &room.mentions {
                let id = self.id(s.key, Key::Mention(m.seq));
                self.entries.push(Entry {
                    id,
                    seq: Some(m.seq),
                    what: match m.reply {
                        true => What::Reply(Said::of(m)),
                        false => What::Mention(Said::of(m)),
                    },
                    server: s.key,
                    server_label: s.label.clone(),
                    channel_id: m.channel,
                    channel: channel(m.channel).unwrap_or_default(),
                    who: m.author,
                    name: m.name.clone(),
                    bot: m.bot,
                    color: m.color,
                    at_ms: m.at_ms,
                    read: m.read,
                });
            }
            for st in &room.started {
                let id = self.id(s.key, Key::Share(st.share));
                self.entries.push(Entry {
                    id,
                    seq: None,
                    what: What::Share(st.share, st.kind),
                    server: s.key,
                    server_label: s.label.clone(),
                    channel_id: st.channel,
                    channel: channel(st.channel).unwrap_or_default(),
                    who: st.sharer,
                    name: st.name.clone(),
                    bot: false,
                    color: st.color,
                    at_ms: st.at_ms,
                    read: st.read,
                });
            }
        }
        self.entries.sort_by_key(|e| std::cmp::Reverse(e.at_ms));
        let listed = &self.entries;
        self.ids.retain(|_, id| listed.iter().any(|e| e.id == *id));
    }

    fn id(&mut self, server: ServerKey, key: Key) -> u64 {
        let next = &mut self.next;
        *self.ids.entry((server, key)).or_insert_with(|| {
            *next += 1;
            *next - 1
        })
    }
}

#[cfg(test)]
mod tests {
    use howl_client::{Member, Mentioned, Sharing, Started, Status};

    use super::*;
    use crate::fixture::{self, member, room};

    const A: ServerKey = ServerKey([1; 32]);
    /// When the shares began.
    const STARTED_MS: u64 = 1_765_000_000_000;

    fn online(members: Vec<Member>) -> Server {
        fixture::server(A, Status::Online, Some(room(members)))
    }

    fn sharing(m: Member) -> Member {
        let share = fixture::sharing(m.id.0[0], m.channel.0);
        shares(m, share)
    }

    fn shares(mut m: Member, share: Sharing) -> Member {
        m.sharing = Some(share);
        m
    }

    /// The core's word that `m`'s share began.
    fn started(m: &Member) -> Started {
        let s = m.sharing.unwrap();
        Started {
            share: s.id,
            channel: s.channel,
            sharer: m.id,
            name: m.name.clone(),
            color: m.color,
            kind: s.kind,
            at_ms: STARTED_MS,
            read: false,
        }
    }

    /// `server` with the core's share `starts`.
    fn with_starts(mut server: Server, starts: Vec<Started>) -> Server {
        server.room.as_mut().unwrap().started = starts;
        server
    }

    fn listed(inbox: &mut Inbox, server: Server) {
        inbox.pass(&[Update::Servers(vec![server])]);
    }

    /// The core's share starts are the page's, at the time the server
    /// gives; a share that runs with no start from the core is no news.
    #[test]
    fn the_cores_share_starts_are_listed_at_their_start() {
        let mut inbox = Inbox::default();
        let two = sharing(member(2, 1));
        let now = online(vec![member(1, 1), two.clone()]);
        listed(&mut inbox, now.clone());
        assert!(inbox.entries().is_empty(), "no word that it began");
        listed(&mut inbox, with_starts(now.clone(), vec![started(&two)]));
        let e = &inbox.entries()[0];
        let share = two.sharing.unwrap();
        assert_eq!(e.what, What::Share(share.id, ShareKind::Screen));
        assert_eq!((e.who, e.at_ms), (two.id, STARTED_MS));
        assert_eq!(e.channel, "大厅");
        assert_eq!(e.does(), strings::STARTED_SHARING);
        let window = Entry {
            what: What::Share(share.id, ShareKind::Window),
            ..e.clone()
        };
        assert_eq!(window.does(), strings::STARTED_WINDOW);
        let all = std::slice::from_ref(&now);
        assert!(e.watchable(all, true));
        assert!(!e.place(all).ends_with(strings::ENDED.get()));
        assert!(inbox.unread());
    }

    /// Reading a share's entry asks the core to mark it seen, and the
    /// page shows it read once the core says so; the entry keeps its id.
    #[test]
    fn a_share_entry_is_read_through_the_core() {
        let mut inbox = Inbox::default();
        let two = sharing(member(2, 1));
        let now = online(vec![member(1, 1), two.clone()]);
        listed(&mut inbox, with_starts(now.clone(), vec![started(&two)]));
        let id = inbox.entries()[0].id;
        let share = two.sharing.unwrap().id;
        assert_eq!(inbox.read(None), [Mark::Share { server: A, share }]);
        assert!(!inbox.unread());
        let seen = Started {
            read: true,
            ..started(&two)
        };
        listed(&mut inbox, with_starts(now, vec![seen]));
        assert_eq!((inbox.entries()[0].id, inbox.entries()[0].read), (id, true));
    }

    /// An entry names one share: the sharer's next share is another one,
    /// so the old entry ends and offers no 观看 of the new one.
    #[test]
    fn an_entry_ends_with_its_share_not_with_its_sharer() {
        let mut inbox = Inbox::default();
        let two = sharing(member(2, 1));
        let now = online(vec![member(1, 1), two.clone()]);
        listed(&mut inbox, with_starts(now, vec![started(&two)]));
        let next = Sharing {
            id: ShareId(99),
            kind: ShareKind::Camera,
            ..two.sharing.unwrap()
        };
        let again = [online(vec![member(1, 1), shares(member(2, 1), next)])];
        let e = &inbox.entries()[0];
        assert!(e.place(&again).ends_with(strings::ENDED.get()));
        assert!(!e.watchable(&again, true));
        let gone = [online(vec![member(1, 1), member(2, 1)])];
        assert!(e.place(&gone).ends_with(strings::ENDED.get()));
    }

    /// The server states every share on it, so a share runs on after this
    /// user leaves its channel, and 观看 takes them back to it. Until the
    /// server lists its shares again after a dropped link, or without a
    /// room, no entry says its share ended.
    #[test]
    fn an_entry_says_ended_only_as_the_server_says_so() {
        let mut inbox = Inbox::default();
        let two = sharing(member(2, 1));
        let now = online(vec![member(1, 1), two.clone()]);
        listed(&mut inbox, with_starts(now, vec![started(&two)]));
        let e = inbox.entries()[0].clone();
        let away = [online(vec![member(1, 2), two.clone()])];
        assert!(!e.place(&away).ends_with(strings::ENDED.get()));
        assert!(e.watchable(&away, true), "观看 goes back to its channel");
        let mut unlisted = online(vec![member(1, 1)]);
        unlisted.room.as_mut().unwrap().shares_known = false;
        assert!(!e.place(&[unlisted]).ends_with(strings::ENDED.get()));
        let off = fixture::server(A, Status::Off, None);
        assert!(!e.place(&[off]).ends_with(strings::ENDED.get()));
    }

    /// 观看 shows only where this device may watch: it decodes a share,
    /// and the share has room for one more.
    #[test]
    fn no_watch_is_offered_on_a_device_without_a_decoder_or_of_a_full_share() {
        let mut inbox = Inbox::default();
        let two = sharing(member(2, 1));
        let now = online(vec![member(1, 1), two.clone()]);
        listed(&mut inbox, with_starts(now.clone(), vec![started(&two)]));
        let e = &inbox.entries()[0];
        assert!(!e.watchable(std::slice::from_ref(&now), false));
        let full = Sharing {
            full: true,
            ..two.sharing.unwrap()
        };
        let full = [online(vec![member(1, 1), shares(member(2, 1), full)])];
        assert!(!e.watchable(&full, true));
        assert!(!e.place(&full).ends_with(strings::ENDED.get()));
    }

    /// A camera's note says it shares a camera, not a screen.
    #[test]
    fn a_camera_share_says_so() {
        let mut inbox = Inbox::default();
        let camera = Sharing {
            kind: ShareKind::Camera,
            ..fixture::sharing(2, 1)
        };
        let two = shares(member(2, 1), camera);
        let now = online(vec![member(1, 1), two.clone()]);
        listed(&mut inbox, with_starts(now, vec![started(&two)]));
        let e = &inbox.entries()[0];
        assert_eq!(e.what, What::Share(camera.id, ShareKind::Camera));
        assert_eq!(e.does(), strings::STARTED_CAMERA);
        assert_eq!(
            e.does().of(crate::language::Lang::En),
            "started sharing their camera"
        );
    }

    /// A bot's mention is marked as the bot's, and read out so.
    #[test]
    fn a_bots_mention_keeps_its_mark() {
        let said = Mentioned {
            channel: ChannelId(1),
            seq: 3,
            author: UserId([2; 32]),
            name: "m2".into(),
            color: Color::default(),
            at_ms: 3,
            text: "@m1 4".into(),
            read: false,
            live: true,
            bot: true,
            picture: false,
            file: None,
            sticker: false,
            reply: false,
        };
        let mut s = online(vec![member(1, 1)]);
        s.room.as_mut().unwrap().mentions = vec![said];
        let mut inbox = Inbox::default();
        listed(&mut inbox, s.clone());
        let e = &inbox.entries()[0];
        assert!(e.bot);
        assert!(e.spoken(&[s]).contains("m2（机器人）"), "{}", e.spoken(&[]));
    }

    /// The core's mentions, in any channel, are the page's, as it reads
    /// them; an entry keeps its id, and one marked read marks its channel.
    #[test]
    fn the_cores_mentions_are_listed_and_read_by_channel() {
        let mention = |channel, seq, read| Mentioned {
            channel: ChannelId(channel),
            seq,
            author: UserId([2; 32]),
            name: "m2".into(),
            color: Color::default(),
            at_ms: seq,
            text: format!("@m1 {seq}"),
            read,
            live: true,
            bot: false,
            picture: false,
            file: None,
            sticker: false,
            reply: false,
        };
        let with = |mentions| {
            let mut s = online(vec![member(1, 1), member(2, 2)]);
            s.room.as_mut().unwrap().mentions = mentions;
            s
        };
        let mut inbox = Inbox::default();
        listed(
            &mut inbox,
            with(vec![mention(2, 9, false), mention(1, 7, true)]),
        );
        let ids = |i: &Inbox| -> Vec<_> {
            (i.entries().iter())
                .map(|e| (e.id, e.channel.clone(), e.read))
                .collect()
        };
        assert_eq!(
            ids(&inbox),
            [(0, "游戏".into(), false), (1, "大厅".into(), true)]
        );
        let mark = Mark::Chat {
            server: A,
            channel: ChannelId(2),
            seq: 9,
        };
        assert_eq!(inbox.read(Some(0)), [mark]);
        assert!(!inbox.unread());
        listed(
            &mut inbox,
            with(vec![mention(2, 10, false), mention(2, 9, true)]),
        );
        assert_eq!(
            ids(&inbox),
            [(2, "游戏".into(), false), (0, "游戏".into(), true)],
            "an entry keeps its id; one the core no longer has goes"
        );
        listed(
            &mut inbox,
            with(vec![mention(2, 11, false), mention(2, 10, false)]),
        );
        assert_eq!(
            inbox.read(None),
            [Mark::Chat {
                server: A,
                channel: ChannelId(2),
                seq: 11,
            }],
            "one mark per channel, up to its newest"
        );
    }

    /// A server the core no longer holds takes its entries along.
    #[test]
    fn a_server_gone_takes_its_entries() {
        let mut inbox = Inbox::default();
        let two = sharing(member(2, 1));
        let now = online(vec![member(1, 1), two.clone()]);
        listed(&mut inbox, with_starts(now, vec![started(&two)]));
        inbox.pass(&[Update::Servers(Vec::new())]);
        assert!(inbox.entries().is_empty());
    }

    #[test]
    fn target_and_spoken_reflect_entry_kind_and_read_state() {
        let now = online(vec![member(1, 1), member(2, 2)]);
        let share_entry = Entry {
            id: 1,
            seq: None,
            what: What::Share(ShareId(1), ShareKind::Screen),
            server: A,
            server_label: "Hangzhou".into(),
            channel_id: ChannelId(1),
            channel: "大厅".into(),
            who: UserId([2; 32]),
            name: "老许".into(),
            bot: false,
            color: Color::default(),
            at_ms: 0,
            read: true,
        };
        assert_eq!(share_entry.target(), NoteTarget::Channel);
        let spoken_share = share_entry.spoken(std::slice::from_ref(&now));
        assert!(spoken_share.contains("老许"));
        assert!(!spoken_share.contains(strings::UNREAD.get()));

        let mention_entry = Entry {
            what: What::Mention(Said {
                text: "@林舟 hello".into(),
                ..Said::default()
            }),
            read: false,
            ..share_entry
        };
        assert_eq!(mention_entry.target(), NoteTarget::Chat);
        let spoken_mention = mention_entry.spoken(&[now]);
        assert!(spoken_mention.contains("@林舟 hello"));
        assert!(spoken_mention.contains(strings::UNREAD.get()));
    }
}
