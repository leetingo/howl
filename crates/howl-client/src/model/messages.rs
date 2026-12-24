//! Each server's chat: the lines held, what this user read, the mentions
//! of them, and what a session asked for and sent of it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::Duration;

use howl_proto::{
    ChannelRead, Chat as Said, ChatFile, ClientMsg, Invoke, KEPT_MENTIONS, Mention, PAGE, Picture,
    Posted, Presence, Quote, Recall, RecalledBy, SayId, ServerMsg, Sticker, User, now_ms,
    safe_file_name, valid_say,
};
use tokio::time::Instant;

use super::fx::Fx;
use super::names::Names;
use super::outbox::Outbox;
use super::{Entry, RoomState, Session, Want};
use crate::chat::{Added, Chats, Gone, Line};
use crate::send::file_fits;
use crate::store::{NamedBy, Write};
use crate::view::{
    ChannelId, Delivery, Hash, Mentioned, NotSent, Older, Recalled, ServerKey, Update, UserId,
};

/// Read marks go to a server at most this often: one that comes with each
/// message read would spend the link's message budget.
pub(super) const READ_GAP: Duration = Duration::from_secs(1);

/// The most pages `Messages::fill` asks for of one channel on one link:
/// about 800 presence lines with no message among them. Past them, a
/// channel used for voice alone would page back to its start.
pub(super) const FILL_PAGES: usize = 8;

/// The ids of this device's lines, on from the last the store kept.
pub(super) struct LineIds(i64);

impl LineIds {
    pub(super) fn new(next: i64) -> Self {
        Self(next)
    }

    fn take(&mut self) -> i64 {
        self.0 += 1;
        self.0 - 1
    }
}

/// How a message from the server came to this device.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Came {
    /// As it was said.
    Live,
    /// In a `History` of the channel followed, past what this device held
    /// as the login began: it came while the link was down, news.
    Missed,
    /// In a `History` or a page, from before.
    Old,
}

#[derive(Default)]
pub(super) struct Messages {
    chats: Chats,
    /// The channel whose chat the user chose to see, one the room has;
    /// `None` is this user's own.
    viewing: Option<ChannelId>,
    /// By channel: the seq of the newest message this identity read
    /// there, on any device. Sorted, so the marks go in one order.
    reads: BTreeMap<ChannelId, u64>,
    /// By channel: the seq of the newest message there that is not
    /// recalled, as the last login, and the messages and recalls since,
    /// told it.
    lasts: HashMap<ChannelId, u64>,
    /// By channel: the seq of the newest line of either kind there, as
    /// the last login and the lines since told it.
    tails: HashMap<ChannelId, u64>,
    /// The messages from others that mention this identity, by seq, the
    /// newest `KEPT_MENTIONS`; their read state is `reads`'.
    mentions: VecDeque<Note>,
    /// A login's `Unread` came since the link last ended for good, so the
    /// mentions a later login adds came while the link was down: news.
    summed: bool,
    /// The channel this user goes to whose `History` came since the link
    /// last ended for good, and the newest seq this device has held there
    /// as a login began: the messages past it that a later `History` of it
    /// brings came while the link was down, news. A login to a server
    /// before wire revision 5 lands in the first channel, so its `History`
    /// there is no catch-up.
    followed: Option<(ChannelId, u64)>,
}

/// A message kept as it mentions this identity.
struct Note {
    said: Mentioned,
    /// The message of theirs it replies to, when that alone makes it a
    /// mention: with that recalled, it is none.
    reply: Option<u64>,
}

/// What a session asked for and told the server of the chat.
pub(super) struct Sent {
    /// The page asked for and not answered yet, by channel and `before`:
    /// one at a time keeps the requests within the server's budget.
    paging: Option<(ChannelId, u64)>,
    /// This user's messages that the server answered `NotSaid` or
    /// `SayBusy` once on this link: the next such answer fails them.
    retried: HashSet<SayId>,
    /// The channels of which a `History` or a page came on this link.
    brought: HashSet<ChannelId>,
    /// By channel: the `before` of the last page `Messages::fill` asked
    /// for on this link, and how many it asked for; none once a page was
    /// dropped, as it brought no line.
    filled: HashMap<ChannelId, (u64, usize)>,
    /// The read marks the server holds, by channel, once its `Unread`
    /// told them; marks newer than these go to it.
    sent_reads: Option<HashMap<ChannelId, u64>>,
    /// Whether the mentions of this login's `Unread` messages are news, as
    /// the first one found: a login may bring several.
    unread_news: Option<bool>,
    /// When the next read marks may go.
    read_at: Instant,
    /// By channel: the seq of its newest line as this login's `Unread`
    /// told it.
    tails: HashMap<ChannelId, u64>,
    /// The recalls this session heard of, by the message's seq. A page the
    /// server read before one of them may come after it, and still hold the
    /// text.
    recalled: HashMap<u64, RecalledBy>,
}

impl Sent {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            paging: None,
            retried: HashSet::new(),
            brought: HashSet::new(),
            filled: HashMap::new(),
            sent_reads: None,
            unread_news: None,
            read_at: now,
            tails: HashMap::new(),
            recalled: HashMap::new(),
        }
    }

    /// Takes from `said` what the recalls heard of took.
    fn settle(&self, said: &mut Said) {
        if let Some(by) = self.recalled.get(&said.seq) {
            said.recall(*by);
        }
        if let Some(quote) = &mut said.reply
            && self.recalled.contains_key(&quote.seq)
        {
            quote.said = None;
        }
    }
}

/// A message of this user's own, kept as failed until a link takes it.
pub(super) fn own(
    id: &mut LineIds,
    me: &User,
    text: String,
    mentions: Vec<Mention>,
    (image, file, sticker): (Option<Picture>, Option<ChatFile>, Option<Sticker>),
    command: Option<Invoke>,
    reply: Option<Quote>,
) -> Line {
    // A server closes a link for a message it cannot take.
    assert!(
        valid_say(&text, image.is_some(), file.as_ref(), sticker.as_ref()),
        "{text:?} {file:?} {sticker:?}"
    );
    Line {
        id: id.take(),
        seq: None,
        say_id: SayId::generate(),
        author: me.id,
        name: me.name.clone(),
        color: me.color,
        at: now_ms(),
        text,
        mentions,
        image,
        file,
        sticker,
        delivery: Delivery::Failed,
        bot: false,
        command,
        reply,
        recalled: None,
        live: true,
    }
}

impl Messages {
    pub(super) fn keep_line(&mut self, channel: ChannelId, line: Line) {
        self.chats.add(channel, line);
    }

    pub(super) fn keep_event(&mut self, channel: ChannelId, event: Presence) {
        self.chats.add_event(channel, event);
    }

    pub(super) fn keep_read(&mut self, channel: ChannelId, seq: u64) {
        self.reads.insert(channel, seq);
    }

    pub(super) fn chats(&self) -> &Chats {
        &self.chats
    }

    pub(super) fn lines(&self, channel: ChannelId) -> impl Iterator<Item = &Line> {
        self.chats.lines(channel)
    }

    pub(super) fn events(&self, channel: ChannelId) -> impl Iterator<Item = &Presence> {
        self.chats.events(channel)
    }

    pub(super) fn holds(&self, id: i64) -> bool {
        self.chats.find(id).is_some()
    }

    /// The seq of the newest message this user read in `channel`.
    fn read(&self, channel: ChannelId) -> u64 {
        self.reads.get(&channel).copied().unwrap_or(0)
    }

    /// The seq of the newest message known in `channel`, but for those
    /// recalled, which no one has left to read.
    fn last(&self, channel: ChannelId) -> u64 {
        let told = self.lasts.get(&channel).copied().unwrap_or(0);
        told.max(self.chats.newest_left(channel).unwrap_or(0))
    }

    /// What a reply in `channel` to its message `seq` quotes until its echo
    /// brings the server's quote. One this device no longer holds quotes
    /// nothing until then.
    pub(super) fn quote(&self, channel: ChannelId, seq: u64) -> Quote {
        let original = self.chats.lines(channel).find(|l| l.seq == Some(seq));
        let said = original.and_then(Line::excerpt);
        Quote { seq, said }
    }

    pub(super) fn is_unread(&self, channel: ChannelId) -> bool {
        self.read(channel) < self.last(channel)
    }

    pub(super) fn mentions_view(&self) -> Vec<Mentioned> {
        (self.mentions.iter().rev())
            .map(|Note { said, reply }| Mentioned {
                read: said.seq <= self.read(said.channel),
                reply: reply.is_some(),
                ..said.clone()
            })
            .collect()
    }

    /// The channel whose chat shows: the one the user chose to see, else
    /// the one a move of theirs goes to, else where the server holds them.
    /// So a login to a server before wire revision 5, which lands in the
    /// first channel, shows the channel it goes back to.
    pub(super) fn viewed(
        &self,
        going: Option<ChannelId>,
        room: Option<&RoomState>,
    ) -> Option<ChannelId> {
        (self.viewing.or(going)).or_else(|| room.map(RoomState::here))
    }

    /// The channel whose chat the user chose to see; `None` follows them.
    pub(super) fn viewing(&self) -> Option<ChannelId> {
        self.viewing
    }

    pub(super) fn open_viewed(&mut self, going: Option<ChannelId>, room: Option<&RoomState>) {
        let open = self.viewed(going, room);
        self.chats.open(open);
    }

    /// The user chose to see `channel`'s chat, one the room has.
    pub(super) fn view(
        &mut self,
        channel: Option<ChannelId>,
        going: Option<ChannelId>,
        room: Option<&RoomState>,
    ) {
        self.viewing = channel.filter(|c| room.is_some_and(|r| r.channel(*c).is_some()));
        self.open_viewed(going, room);
    }

    /// Asks for a page of `channel`, whose chat shows, while it holds no
    /// message and the login's `Unread` says it has one: a channel with no
    /// line held, never opened on this device or cut by the catch-up as
    /// its lines stopped short of its newest, asks for its newest lines;
    /// one with presence lines alone, which a `History`, a page or a live
    /// line brings, pages back from them. A `History` brings only the
    /// user's own channel, which asks for nothing before it. So the lines
    /// of any other may be a few that came live after a cut: until this
    /// link brought a page of it, one with less than a page of messages
    /// asks for what is before them, too. Each page goes back from the one
    /// before it, so one the server answers with nothing is not asked for
    /// again, and at most `FILL_PAGES` go on one link.
    pub(super) fn fill(&self, key: ServerKey, channel: ChannelId, sent: &mut Sent, fx: &mut Fx) {
        let held = self.chats.oldest(channel);
        let told = match held {
            None => self.tails.get(&channel).is_some_and(|t| *t > 0),
            Some(_) => self.last(channel) > 0,
        };
        let told = told && sent.sent_reads.is_some();
        let enough = match sent.brought.contains(&channel) {
            true => 1,
            false => PAGE,
        };
        let numbered = self.lines(channel).filter(|l| l.seq.is_some());
        let whole = self.chats.start(channel) || numbered.take(enough).count() == enough;
        let coming = self.viewing.is_none() && !sent.brought.contains(&channel);
        if !told || whole || coming || sent.paging.is_some() {
            return;
        }
        let before = held.unwrap_or(u64::MAX);
        let goes_on = |&(last, pages): &(u64, usize)| before < last && pages < FILL_PAGES;
        let pages = match sent.filled.get(&channel) {
            None => 0,
            Some(f) if goes_on(f) => f.1,
            Some(_) => return,
        };
        sent.filled.insert(channel, (before, pages + 1));
        sent.paging = Some((channel, before));
        fx.send(key, ClientMsg::Page { channel, before });
        fx.chat_changed(key);
    }

    pub(super) fn older(&self, channel: ChannelId, sent: Option<&Sent>) -> Older {
        let paging = sent.and_then(|s| s.paging);
        match paging {
            _ if self.chats.start(channel) => Older::Start,
            Some((c, _)) if c == channel => Older::Loading,
            _ => Older::More,
        }
    }

    /// Asks for the page before the oldest line held in `channel`, one at
    /// a time.
    /// Whether it asked the server.
    pub(super) fn page(
        &self,
        key: ServerKey,
        channel: ChannelId,
        sent: &mut Sent,
        fx: &mut Fx,
    ) -> bool {
        let before = self.chats.oldest(channel).unwrap_or(u64::MAX);
        if self.chats.start(channel) || sent.paging.is_some() {
            return false;
        }
        sent.paging = Some((channel, before));
        fx.send(key, ClientMsg::Page { channel, before });
        fx.chat_changed(key);
        true
    }

    /// The device is another identity: `reads` and `mentions` were the old
    /// one's, and the next login's `Unread` brings the new one's.
    pub(super) fn forget_identity(&mut self) {
        self.reads.clear();
        self.mentions.clear();
    }

    pub(super) fn mark_read(
        &mut self,
        (key, me): (ServerKey, UserId),
        channel: ChannelId,
        seq: u64,
        fx: &mut Fx,
    ) {
        let seq = seq.min(self.last(channel));
        if self.read(channel) < seq {
            self.reads.insert(channel, seq);
            fx.write(Write::Read {
                user: me,
                server: key,
                channel,
                seq,
            });
            fx.server_changed();
        }
    }

    /// Sends the read marks newer than the server's, at most once each
    /// `READ_GAP`.
    pub(super) fn send_reads(&self, key: ServerKey, s: &mut Sent, now: Instant, fx: &mut Fx) {
        let Some(sent) = &mut s.sent_reads else {
            return;
        };
        if s.read_at > now {
            return;
        }
        let mut any = false;
        for (&channel, &seq) in &self.reads {
            if sent.get(&channel).is_none_or(|s| *s < seq) {
                sent.insert(channel, seq);
                fx.send(key, ClientMsg::Read { channel, seq });
                any = true;
            }
        }
        if any {
            s.read_at = now + READ_GAP;
        }
    }

    /// When the read marks that wait go, if any wait.
    pub(super) fn reads_at(&self, s: &Sent) -> Option<Instant> {
        let sent = s.sent_reads.as_ref()?;
        let due = (self.reads.iter()).any(|(c, seq)| sent.get(c).is_none_or(|s| s < seq));
        due.then_some(s.read_at)
    }

    /// Keeps the message, shown at once as sending while a session takes
    /// it.
    pub(super) fn say(
        &mut self,
        key: ServerKey,
        channel: ChannelId,
        mut line: Line,
        outbox: Option<&mut Outbox>,
        fx: &mut Fx,
    ) {
        line.at = line.at.max(self.chats.latest(channel));
        if let Some(outbox) = outbox {
            outbox.line(line.id, line.uploads());
            line.delivery = Delivery::Sending;
        }
        self.add_line(key, channel, line, fx);
    }

    /// Sends a failed message of `me`'s again, in the channel it was
    /// written for, if the room has it, on a server before wire revision
    /// 3 only while the user is there, and if its file fits the room's
    /// `max_file`, and a sticker if the session speaks of them. Returns
    /// whether it went to the outbox; a file too large
    /// stays failed, as does a message of another identity, which `me`
    /// cannot send as its author.
    pub(super) fn resend(
        &mut self,
        (key, me): (ServerKey, UserId),
        id: i64,
        room: &RoomState,
        s: &mut Session,
        fx: &mut Fx,
    ) -> Result<bool, NotSent> {
        let Some((channel, line)) = self.chats.find(id) else {
            return Ok(false);
        };
        let there = match room.presence() {
            true => room.channel(channel).is_some(),
            false => s.presence.channel() == channel,
        };
        let old = line.sticker.is_some() && !room.stickers();
        if line.delivery != Delivery::Failed || line.author != me || !there || old {
            return Ok(false);
        }
        let max = room.max_file;
        if let Some(file) = &line.file {
            file_fits(file.size.into(), max)?;
        }
        s.messages.retried.remove(&line.say_id);
        let (channel, mut line) = self.chats.take(id).unwrap();
        line.delivery = Delivery::Sending;
        line.at = now_ms().max(self.chats.latest(channel));
        s.outbox.line(id, line.uploads());
        self.add_line(key, channel, line, fx);
        Ok(true)
    }

    pub(super) fn discard(&mut self, key: ServerKey, id: i64, names: &mut Names, fx: &mut Fx) {
        let found = self.chats.find(id).map(|(_, l)| l);
        if found.is_some_and(|l| l.delivery == Delivery::Failed) {
            self.drop_line(key, id, names, fx);
        }
    }

    fn drop_line(&mut self, key: ServerKey, id: i64, names: &mut Names, fx: &mut Fx) {
        if let Some((_, line)) = self.chats.take(id) {
            names.release(line.blobs());
            fx.write(Write::RemoveLine(id));
            fx.chat_changed(key);
        }
    }

    /// Marks the lines failed: they may never have reached the server.
    pub(super) fn fail(&mut self, key: ServerKey, ids: impl IntoIterator<Item = i64>, fx: &mut Fx) {
        for id in ids {
            if let Some((channel, mut line)) = self.chats.take(id) {
                line.delivery = Delivery::Failed;
                // Not numbered, so it fits.
                self.chats.add(channel, line.clone());
                fx.write(Write::Line {
                    server: key,
                    channel,
                    line,
                });
            }
        }
    }

    /// The link dropped. Those sent may have reached the server: its copy,
    /// by the `say_id`, turns them sent again.
    pub(super) fn fail_sending(&mut self, key: ServerKey, fx: &mut Fx) {
        let sending = (self.chats.all())
            .filter(|(_, l)| l.delivery == Delivery::Sending)
            .map(|(_, l)| l.id)
            .collect::<Vec<_>>();
        self.fail(key, sending, fx);
    }

    /// The link ended for good: the next login's catch-up is no news, and
    /// the chat follows the user again.
    pub(super) fn end(&mut self) {
        (self.summed, self.followed) = (false, None);
        self.viewing = None;
    }

    pub(super) fn welcome(&mut self) {
        // The `Unread` to come may drop the lines held, and one of a login
        // that dropped before its `History` came did: the tail it took
        // still stands.
        if let Some((channel, tail)) = &mut self.followed {
            *tail = self.chats.newest(*channel).unwrap_or(0).max(*tail);
        }
    }

    /// A channel the server lacks was deleted, and its chat with it. The
    /// chat of one the user chose to see goes back to theirs, the list
    /// and the send target together.
    pub(super) fn forget_gone(
        &mut self,
        key: ServerKey,
        going: Option<ChannelId>,
        room: &RoomState,
        names: &mut Names,
        fx: &mut Fx,
    ) {
        let there = |c| room.channel(c).is_some();
        let gone = self.chats.retain(there);
        names.lose(said_in(key, |channel, _| !there(channel)), fx);
        if self.viewing.is_some_and(|c| room.channel(c).is_none()) {
            self.viewing = None;
            self.open_viewed(going, Some(room));
            fx.chat_changed(key);
        }
        self.reads.retain(|c, _| room.channel(*c).is_some());
        self.lasts.retain(|c, _| room.channel(*c).is_some());
        self.tails.retain(|c, _| room.channel(*c).is_some());
        self.mentions
            .retain(|m| room.channel(m.said.channel).is_some());
        fx.writes(removes(key, gone));
    }

    /// The images the chat names that stay in the cache: those of the chat
    /// that shows, or of `here`. Its full pictures stay only while open, as
    /// they would fill the cache, and its files only while asked for; a
    /// message not sent yet stays whole.
    pub(super) fn pins(&self, here: Option<ChannelId>) -> impl Iterator<Item = Hash> + '_ {
        let shows = self.viewing.or(here);
        (self.chats.all()).flat_map(move |(channel, line)| {
            if line.delivery != Delivery::Sent {
                line.blobs()
            } else if Some(channel) == shows {
                let thumb = line.image.map(|p| p.thumb);
                thumb
                    .into_iter()
                    .chain(line.sticker.map(|s| s.hash))
                    .collect()
            } else {
                Vec::new()
            }
        })
    }

    /// The thumbnails of the chat that shows, or of `here`.
    pub(super) fn thumbs(&self, here: ChannelId) -> impl Iterator<Item = Hash> + '_ {
        (self.chats.lines(self.viewing.unwrap_or(here))).filter_map(|l| Some(l.image?.thumb))
    }

    /// As `thumbs`, the stickers.
    pub(super) fn stickers(&self, here: ChannelId) -> impl Iterator<Item = Hash> + '_ {
        (self.chats.lines(self.viewing.unwrap_or(here))).filter_map(|l| Some(l.sticker?.hash))
    }

    /// What this user read, and the mentions they did not, as a login
    /// tells it after the `History`. A mark that another device moved on
    /// counts here too; one this device moved past the server's goes to
    /// it. A channel whose lines held stop before its newest line of
    /// either kind, or that was empty, has a gap after them, so they go,
    /// and pages bring them back. A server before wire revision 5 tells no
    /// presence line: its newest message is its newest line.
    fn unread(
        &mut self,
        (key, me): (ServerKey, UserId),
        channels: Vec<ChannelRead>,
        mentions: Vec<Posted>,
        s: &mut Sent,
        fx: &mut Fx,
    ) {
        let mut sent = HashMap::new();
        for r in channels {
            sent.insert(r.channel, r.read);
            self.lasts.insert(r.channel, r.last);
            let tail = r.tail.max(r.last);
            self.tails.insert(r.channel, tail);
            s.tails.insert(r.channel, tail);
            if self.chats.tail(r.channel).unwrap_or(0) < tail {
                let gone = self.chats.cut(r.channel, tail);
                fx.writes(removes(key, gone));
            }
            if self.reads.get(&r.channel).is_none_or(|s| *s < r.read) {
                self.reads.insert(r.channel, r.read);
                fx.write(Write::Read {
                    user: me,
                    server: key,
                    channel: r.channel,
                    seq: r.read,
                });
            }
        }
        s.sent_reads = Some(sent);
        let summed = &mut self.summed;
        let missed = *s
            .unread_news
            .get_or_insert_with(|| std::mem::replace(summed, true));
        for Posted { channel, chat } in mentions {
            self.mentioned((channel, me), &chat, missed);
        }
        fx.chat_changed(key);
    }

    /// The server lost a blob of the message `say_id` (`reupload_blobs`
    /// = true via `NotSaid`) or refused it under write backpressure
    /// (`reupload_blobs` = false via `SayBusy`). Retry once, re-uploading
    /// blobs only when needed; after that it fails. A line that shows
    /// failed waits for the user to resend it. Returns whether it went to
    /// the outbox again.
    fn not_said(
        &mut self,
        key: ServerKey,
        say_id: SayId,
        reupload_blobs: bool,
        s: &mut Session,
        fx: &mut Fx,
    ) -> bool {
        let sending = |l: &&Line| l.delivery == Delivery::Sending;
        let Some(line) = self.chats.unsent(say_id).filter(sending) else {
            return false;
        };
        let id = line.id;
        if !s.messages.retried.insert(say_id) {
            self.fail(key, [id], fx);
            fx.chat_changed(key);
            return false;
        }
        let blobs = if reupload_blobs {
            line.blobs()
        } else {
            Vec::new()
        };
        s.outbox.line(id, blobs);
        true
    }

    /// Whether message `seq` of `channel` is from before the login, and
    /// lines this device lacks may lie between it and those held.
    fn past_a_gap(&self, channel: ChannelId, seq: u64, s: &Sent) -> bool {
        s.tails.get(&channel).is_some_and(|tail| seq < *tail)
            && self.chats.oldest(channel).is_none_or(|oldest| seq < oldest)
    }

    /// Keeps a message from the server, once: the seq names it. A
    /// message of this user's turns the line of its `say_id` sent, whether
    /// it comes live, in a history or in a page, so a line that failed as
    /// the link dropped shows once when the server had taken it.
    #[allow(clippy::too_many_arguments)]
    fn heard(
        &mut self,
        key: ServerKey,
        channel: ChannelId,
        mut said: Said,
        came: Came,
        room: &RoomState,
        s: &mut Session,
        ids: &mut LineIds,
        names: &mut Names,
        fx: &mut Fx,
    ) {
        let me = room.me_id();
        let viewed = self.viewed(s.presence.going(), Some(room)) == Some(channel);
        let history = came != Came::Live;
        let mine = said.from == me;
        s.messages.settle(&mut said);
        let blobs: Vec<_> = said.blobs().collect();
        let by = NamedBy::Message {
            server: key,
            channel,
            seq: said.seq,
        };
        blobs.iter().for_each(|b| names.add(*b, by, fx));
        if said.recalled.is_none() {
            let last = self.lasts.entry(channel).or_default();
            *last = (*last).max(said.seq);
        }
        let tail = self.tails.entry(channel).or_default();
        *tail = (*tail).max(said.seq);
        // The server marks its author's message read for them.
        if mine && self.read(channel) < said.seq {
            self.reads.insert(channel, said.seq);
            if let Some(sent) = &mut s.messages.sent_reads {
                sent.insert(channel, said.seq);
            }
            fx.write(Write::Read {
                user: me,
                server: key,
                channel,
                seq: said.seq,
            });
        }
        if !history && said.names(me) {
            self.mentioned((channel, me), &said, true);
        }
        let waiting = match mine {
            true => self.chats.unsent(said.say_id).map(|l| l.id),
            false => None,
        };
        // This user sent it again, and the server took it long ago. Kept
        // here, it would hide the lines between it and those held, as pages
        // go back from the oldest. The page on its way, or one the user
        // scrolls back to, brings it with them.
        if !history && self.past_a_gap(channel, said.seq, &s.messages) {
            if let Some(id) = waiting {
                self.drop_line(key, id, names, fx);
            }
            return;
        }
        if waiting.is_none()
            && let Some(kept) = self.chats.numbered(said.seq)
        {
            // A cache from before server colors holds a stand-in color,
            // and one from before the bot mark holds none. The sender's
            // own line holds the command and the quote it asked for, which
            // the server may have dropped: the server's word stands.
            let same = (kept.color, kept.bot) == (said.color, said.bot)
                && (&kept.command, &kept.reply) == (&said.command, &said.reply)
                && kept.recalled == said.recalled;
            if !same {
                let (channel, line) = self.chats.take(kept.id).unwrap();
                let mut line = Line {
                    color: said.color,
                    bot: said.bot,
                    command: said.command,
                    reply: said.reply,
                    ..line
                };
                if let Some(by) = said.recalled {
                    names.lose(said_in(key, |_, seq| seq == said.seq), fx);
                    line.recall(by);
                }
                self.add_line(key, channel, line, fx);
            }
            return;
        }
        if waiting.is_none() {
            s.outbox.renew(blobs);
        }
        let mut line = match waiting.and_then(|id| self.chats.take(id)) {
            Some((_, line)) => Line {
                seq: Some(said.seq),
                name: said.name,
                color: said.color,
                at: said.at,
                mentions: said.mentions,
                // The server keeps the command only if its bot takes it.
                command: said.command,
                reply: said.reply,
                delivery: Delivery::Sent,
                ..line
            },
            None => Line {
                id: ids.take(),
                seq: Some(said.seq),
                say_id: said.say_id,
                author: said.from,
                name: said.name,
                color: said.color,
                at: said.at,
                text: said.text,
                mentions: said.mentions,
                image: said.image,
                file: said.file,
                sticker: said.sticker,
                delivery: Delivery::Sent,
                bot: said.bot,
                command: said.command,
                reply: said.reply,
                recalled: None,
                live: viewed && came != Came::Old,
            },
        };
        // A line sent again after its recall comes back recalled.
        if let Some(by) = said.recalled {
            names.release(line.blobs());
            line.recall(by);
        }
        self.add_line(key, channel, line, fx);
    }

    /// Takes what `recalls` took from the lines held, the quotes of them
    /// and the notes, and the names the messages gave files.
    fn recalled(
        &mut self,
        key: ServerKey,
        recalls: &[Recall],
        s: &mut Sent,
        names: &mut Names,
        fx: &mut Fx,
    ) {
        for r in recalls {
            s.recalled.insert(r.seq, r.by);
            if let Some(last) = self.lasts.get_mut(&r.channel) {
                *last = r.last;
            }
        }
        let now: HashMap<u64, RecalledBy> = recalls.iter().map(|r| (r.seq, r.by)).collect();
        let quoted = |l: &Line| l.reply.as_ref().is_some_and(|q| now.contains_key(&q.seq));
        let own = |l: &Line| l.seq.and_then(|seq| now.get(&seq)).copied();
        let touched: Vec<_> = (self.chats.all())
            .filter(|(_, l)| own(l).is_some() || quoted(l))
            .map(|(_, l)| l.id)
            .collect();
        for id in touched {
            let (channel, mut line) = self.chats.take(id).unwrap();
            if let Some(by) = own(&line) {
                line.recall(by);
            } else if let Some(quote) = &mut line.reply {
                quote.said = None;
            }
            self.add_line(key, channel, line, fx);
        }
        let gone = |seq: u64| now.contains_key(&seq);
        names.lose(said_in(key, |_, seq| gone(seq)), fx);
        (self.mentions).retain(|m| !gone(m.said.seq) && !m.reply.is_some_and(gone));
    }

    /// More recalls came than the server tells one by one: any line held,
    /// quote or note, and any file, may be of a recalled message. The
    /// numbered lines and the notes go, to come back as they are now, the
    /// files lose the names messages gave them, and a line not sent yet
    /// quotes nothing until its echo.
    fn forget_recalled(&mut self, key: ServerKey, names: &mut Names, fx: &mut Fx) {
        names.lose(said_in(key, |_, _| true), fx);
        fx.writes(removes(key, self.chats.cut_all()));
        let replies: Vec<_> = (self.chats.all())
            .filter(|(_, l)| l.reply.as_ref().is_some_and(|q| q.said.is_some()))
            .map(|(_, l)| l.id)
            .collect();
        for id in replies {
            let (channel, mut line) = self.chats.take(id).unwrap();
            line.reply = line.reply.map(|q| Quote { said: None, ..q });
            self.add_line(key, channel, line, fx);
        }
        self.mentions.clear();
    }

    /// The blobs that the lines held of server `key` name by a message it
    /// numbered.
    pub(super) fn named(&self, key: ServerKey) -> impl Iterator<Item = (Hash, NamedBy)> + '_ {
        (self.chats.all()).flat_map(move |(channel, line)| {
            let by = line.seq.map(|seq| NamedBy::Message {
                server: key,
                channel,
                seq,
            });
            let blobs = by.map(|by| line.blobs().into_iter().map(move |b| (b, by)));
            blobs.into_iter().flatten()
        })
    }

    /// Keeps `said`, which mentions `me`, once.
    fn mentioned(&mut self, (channel, me): (ChannelId, UserId), said: &Said, live: bool) {
        let at = self.mentions.partition_point(|m| m.said.seq < said.seq);
        if (self.mentions.get(at)).is_some_and(|m| m.said.seq == said.seq) {
            return;
        }
        let by_text = said.mentions.iter().any(|m| m.user == me);
        let note = Note {
            said: Mentioned {
                channel,
                seq: said.seq,
                author: said.from,
                name: said.name.clone(),
                color: said.color,
                at_ms: said.at,
                text: said.text.clone(),
                picture: said.image.is_some(),
                file: said.file.as_ref().map(|f| safe_file_name(&f.name)),
                sticker: said.sticker.is_some(),
                read: false,
                live,
                bot: said.bot,
                reply: false,
            },
            reply: (said.reply.as_ref().filter(|_| !by_text)).map(|q| q.seq),
        };
        self.mentions.insert(at, note);
        if self.mentions.len() > KEPT_MENTIONS {
            self.mentions.pop_front();
        }
    }

    fn add_line(&mut self, key: ServerKey, channel: ChannelId, line: Line, fx: &mut Fx) {
        let write = Write::Line {
            server: key,
            channel,
            line: line.clone(),
        };
        let added = self.chats.add(channel, line);
        self.stored(key, write, added, fx);
    }

    /// Keeps a presence line from the server, once: the seq names it.
    fn add_event(&mut self, key: ServerKey, channel: ChannelId, event: Presence, fx: &mut Fx) {
        let tail = self.tails.entry(channel).or_default();
        *tail = (*tail).max(event.seq);
        let write = Write::Presence {
            server: key,
            channel,
            presence: event.clone(),
        };
        let added = self.chats.add_event(channel, event);
        self.stored(key, write, added, fx);
    }

    fn stored(&mut self, key: ServerKey, write: Write, added: Added, fx: &mut Fx) {
        if added.kept {
            fx.write(write);
        }
        fx.writes(removes(key, added.gone));
        fx.chat_changed(key);
    }
}

/// The names that messages of server `key` gave, those `which` picks by
/// channel and seq.
fn said_in(key: ServerKey, which: impl Fn(ChannelId, u64) -> bool) -> impl Fn(&NamedBy) -> bool {
    move |by| match *by {
        NamedBy::Message {
            server,
            channel,
            seq,
        } => server == key && which(channel, seq),
        NamedBy::Face(_) | NamedBy::Set(_) | NamedBy::Mine { .. } => false,
    }
}

/// The writes that drop `gone` from the store of server `key`.
fn removes(key: ServerKey, gone: Vec<Gone>) -> impl Iterator<Item = Write> {
    gone.into_iter().map(move |g| match g {
        Gone::Line(id) => Write::RemoveLine(id),
        Gone::Event(seq) => Write::RemovePresence { server: key, seq },
    })
}

impl Entry {
    /// Takes the server's word that messages were recalled. The number goes
    /// to the store with what it took, so a crash keeps both or neither.
    pub(super) fn on_recalled(
        &mut self,
        (recalls, newest, cut): (&[Recall], u64, bool),
        names: &mut Names,
        fx: &mut Fx,
    ) {
        let Some(s) = self.conn.session_mut() else {
            return;
        };
        let key = self.saved.key;
        match cut {
            true => self.messages.forget_recalled(key, names, fx),
            false => (self.messages).recalled(key, recalls, &mut s.messages, names, fx),
        }
        let which = match cut {
            true => Recalled::Any,
            false => Recalled::These(recalls.iter().map(|r| (r.channel, r.seq)).collect()),
        };
        self.drafts.recalled(key, &which, fx);
        // The login catch-up precedes History and Unread. A reconnect
        // can leave the room visible through all three.
        let live = !cut && s.messages.sent_reads.is_some();
        fx.answer(Update::Recalled {
            server: key,
            which,
            live,
        });
        self.saved.recalled = newest;
        fx.write(Write::Server(self.saved.clone()));
        fx.chat_changed(key);
        fx.server_changed();
    }

    /// Takes the server's messages of the chat. Returns whether the outbox
    /// may send now.
    pub(super) fn on_chat(
        &mut self,
        msg: ServerMsg,
        ids: &mut LineIds,
        names: &mut Names,
        fx: &mut Fx,
    ) -> bool {
        let (Some(s), Some(room)) = (self.conn.session_mut(), self.room.as_ref()) else {
            return false;
        };
        let (key, me, want, messages) =
            (self.saved.key, room.me_id(), &self.want, &mut self.messages);
        match msg {
            ServerMsg::Chat { channel, chat } => {
                messages.heard(key, channel, chat, Came::Live, room, s, ids, names, fx);
            }
            ServerMsg::NotSaid(say_id) => return messages.not_said(key, say_id, true, s, fx),
            ServerMsg::SayBusy(say_id) => return messages.not_said(key, say_id, false, s, fx),
            ServerMsg::History {
                channel,
                chats,
                events,
            } => {
                s.messages.brought.insert(channel);
                let tail = (messages.followed).and_then(|(c, tail)| (c == channel).then_some(tail));
                // After a login to a server before wire revision 5, the
                // move back to the channel shown is on its way.
                messages.open_viewed(s.presence.going(), Some(room));
                // A short history may be cut to fit one message: only a
                // page tells the start of a channel that has lines.
                let firsts = chats.first().map(|c| c.seq).into_iter();
                match firsts.chain(events.first().map(|e| e.seq)).min() {
                    None => messages.chats.reached_start(channel),
                    Some(first) if !messages.chats.holds(channel, first) => {
                        // Lines may have come between those held and these.
                        let gone = messages.chats.cut(channel, first);
                        fx.writes(removes(key, gone));
                    }
                    Some(_) => {}
                }
                for event in events {
                    messages.add_event(key, channel, event, fx);
                }
                for chat in chats {
                    let came = match tail {
                        Some(tail) if chat.seq > tail => Came::Missed,
                        _ => Came::Old,
                    };
                    messages.heard(key, channel, chat, came, room, s, ids, names, fx);
                }
                if matches!(want, Want::Channel(c) if *c == channel) {
                    messages.followed =
                        Some((channel, messages.chats.newest(channel).unwrap_or(0)));
                }
                fx.chat_changed(key);
            }
            ServerMsg::Unread { channels, mentions } => {
                messages.unread((key, me), channels, mentions, &mut s.messages, fx);
            }
            ServerMsg::Presence { channel, presence } => {
                messages.add_event(key, channel, presence, fx);
            }
            ServerMsg::Page {
                channel,
                before,
                chats,
                start,
                events,
            } => {
                // The page asked for. One that no longer adjoins the
                // oldest line held, as a `History` cut the lines it went
                // before, is dropped: `fill` or the user may ask again. So
                // is one for a channel the user left, as only the open
                // channel holds lines past the window.
                if s.messages.paging != Some((channel, before)) {
                    return false;
                }
                s.messages.paging = None;
                let known = room.channel(channel).is_some();
                let adjoins = messages.chats.oldest(channel).unwrap_or(u64::MAX) == before;
                let open = messages.chats.is_open(channel);
                fx.chat_changed(key);
                if !known || !adjoins || !open {
                    s.messages.filled.remove(&channel);
                    return false;
                }
                s.messages.brought.insert(channel);
                // Newest first, of both kinds, so each line is the oldest
                // held as it comes, and one that leaves the window goes to
                // the older pages.
                let mut chats = chats.into_iter().rev().peekable();
                let mut events = events.into_iter().rev().peekable();
                loop {
                    let chat_first = match (chats.peek(), events.peek()) {
                        (Some(c), Some(e)) => c.seq > e.seq,
                        (Some(_), None) => true,
                        (None, Some(_)) => false,
                        (None, None) => break,
                    };
                    if chat_first {
                        let chat = chats.next().unwrap();
                        messages.heard(key, channel, chat, Came::Old, room, s, ids, names, fx);
                    } else {
                        let event = events.next().unwrap();
                        messages.add_event(key, channel, event, fx);
                    }
                }
                if start {
                    messages.chats.reached_start(channel);
                }
            }
            // The model routes only the messages above here.
            _ => {}
        }
        false
    }
}
