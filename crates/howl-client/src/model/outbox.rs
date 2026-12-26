//! What a session sends that waits for the server to store its blobs, and
//! the blobs it moves to and from the server.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use howl_proto::ClientMsg;
use tokio::time::Instant;

use super::fx::Fx;
use super::{Out, RoomState, Setting};
use crate::cache::Cache;
use crate::chat::Chats;
use crate::view::{ChannelId, Hash, ImageError, ServerKey, Update};

/// A fetch that failed is tried again after this, not at once, as the
/// server or the network may need the time.
pub(super) const FETCH_RETRY: Duration = Duration::from_secs(5);
/// The doublings of `FETCH_RETRY` before a blob the disk does not take is
/// fetched again: 5 min 20 s at most.
const UNWRITTEN_DOUBLINGS: u32 = 6;

pub(super) struct Outbox {
    /// What waits to be sent. Text alone goes at once, as an upload
    /// takes seconds on a slow uplink; a picture or image setting waits
    /// for its blobs and for each one before it, so they arrive in
    /// order.
    queue: VecDeque<Queued>,
    /// The avatar the server has for this user once it reads what was
    /// sent or queued.
    sent_avatar: Option<Hash>,
    blobs: Transfers,
    unseen: Vec<Unseen>,
}

/// A message that waits for the server to store the blobs it names. Each
/// one takes an upload of its own, as a blob stored before may be gone.
pub(super) struct Queued {
    msg: Queue,
    /// The blobs it names.
    blobs: Vec<Hash>,
    /// Those the server has not stored for it yet.
    left: Vec<Hash>,
    /// Sent once before, and denied.
    retried: bool,
}

impl Queued {
    fn new(msg: Queue, blobs: Vec<Hash>) -> Self {
        Self {
            msg,
            left: blobs.clone(),
            blobs,
            retried: false,
        }
    }
}

enum Queue {
    /// One of this user's chat lines, by id.
    Line(i64),
    /// An avatar or icon to set, or with `None` to remove, or a sticker to
    /// add to the server's set.
    Image(Setting, Option<Hash>),
}

/// What one session does with its server's blobs, or learned of them.
#[derive(Default)]
struct Transfers {
    blobs: HashMap<Hash, Transfer>,
    /// When the fetches that failed go again.
    retry: Option<Instant>,
    /// How often this device's disk did not take a blob: each fetch of it
    /// is a whole download, so the wait before the next one doubles.
    unwritten: HashMap<Hash, u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Transfer {
    Putting,
    Fetching,
    /// On its way, and named by nothing since: it goes once here.
    Unwanted,
    /// The server had none when last asked; a new reference asks again.
    Gone,
    /// Fetched again at `retry`.
    Failed,
    /// The disk did not take it: fetched again then, or once asked for.
    Unwritten(Instant),
}

impl Transfers {
    /// Uploads the blob, unless it is on its way up already.
    fn put(&mut self, key: ServerKey, blob: Hash, fx: &mut Fx) {
        if self.blobs.insert(blob, Transfer::Putting) != Some(Transfer::Putting) {
            fx.out(Out::Put(key, blob));
        }
    }
}

/// An image message sent whose effect the room does not show yet. The
/// server denies it if the blob went meanwhile; it then goes once more.
struct Unseen {
    setting: Setting,
    image: Option<Hash>,
    retried: bool,
}

impl Unseen {
    fn is_sticker(&self) -> bool {
        matches!(self.setting, Setting::Sticker(_))
    }
}

/// The messages that cannot go: each line fails, and each avatar and icon
/// says it was not saved.
#[derive(Default)]
pub(super) struct Unsent {
    pub(super) lines: Vec<i64>,
    pub(super) images: Vec<(Setting, Option<Hash>)>,
}

impl Unsent {
    fn from(items: Vec<Queued>) -> Self {
        let mut unsent = Self::default();
        for q in items {
            match q.msg {
                Queue::Line(id) => unsent.lines.push(id),
                Queue::Image(setting, image) => unsent.images.push((setting, image)),
            }
        }
        unsent
    }
}

/// The channels a session's lines may go to.
#[derive(Clone, Copy)]
pub(super) enum To {
    /// Any the room has: the server puts each where it names.
    Any,
    /// Only where the server holds this user, as a server before wire
    /// revision 3 puts each line there.
    Here(ChannelId),
}

/// What a blob link's answer leaves for the model.
pub(super) enum Landed {
    Nothing,
    /// The server did not store a blob these wait for.
    Lost(Unsent),
    /// The server has no such blob.
    Missing(Hash),
    Fetched(Hash, crate::cache::Content),
    /// The disk did not take the blob.
    Unwritten(Hash),
}

impl Outbox {
    pub(super) fn new(sent_avatar: Option<Hash>) -> Self {
        Self {
            queue: VecDeque::new(),
            sent_avatar,
            blobs: Transfers::default(),
            unseen: Vec::new(),
        }
    }

    /// Queues this user's line `id`, which names `blobs`.
    pub(super) fn line(&mut self, id: i64, blobs: Vec<Hash>) {
        self.queue.push_back(Queued::new(Queue::Line(id), blobs));
    }

    /// An image setting sent once the server stores its blob, in place of
    /// one for the same setting still waiting.
    pub(super) fn image(&mut self, setting: Setting, image: Option<Hash>) {
        (self.queue).retain(|q| !matches!(q.msg, Queue::Image(s, _) if s == setting));
        let blobs = image.into_iter().collect();
        self.queue
            .push_back(Queued::new(Queue::Image(setting, image), blobs));
    }

    /// A server takes an avatar only once it stored the blob.
    pub(super) fn avatar(&mut self, want: Option<Hash>) {
        if want != self.sent_avatar {
            self.sent_avatar = want;
            self.image(Setting::Avatar, want);
        }
    }

    /// Whether the server already has `avatar` as this user's, so nothing is
    /// sent for it.
    pub(super) fn has_avatar(&self, avatar: Hash) -> bool {
        let queued = |q: &Queued| matches!(q.msg, Queue::Image(Setting::Avatar, _));
        self.sent_avatar == Some(avatar) && !self.queue.iter().any(queued)
    }

    /// Whether nothing the user sends waits for an upload.
    pub(super) fn idle(&self) -> bool {
        self.queue.is_empty()
    }

    /// Uploads a blob that no queued message names.
    pub(super) fn put(&mut self, key: ServerKey, blob: Hash, fx: &mut Fx) {
        self.blobs.put(key, blob, fx);
    }

    /// The blobs the queued messages name.
    pub(super) fn blobs(&self) -> impl Iterator<Item = Hash> + '_ {
        self.queue.iter().flat_map(|q| q.blobs.iter().copied())
    }

    /// The icons that the link lost: an avatar goes with the next login.
    pub(super) fn lost_icons(&self) -> usize {
        let icon = |q: &&Queued| match q.msg {
            Queue::Image(Setting::Avatar | Setting::Sticker(_), _) | Queue::Line(_) => false,
            Queue::Image(_, image) => image.is_some(),
        };
        self.queue.iter().filter(icon).count()
    }

    /// Whether the sticker is on its way to the server's set: it waits for
    /// its upload, or the server has not answered.
    pub(super) fn adds(&self, sticker: Hash) -> bool {
        let sticker = Setting::Sticker(sticker);
        let queued = |q: &Queued| matches!(q.msg, Queue::Image(s, _) if s == sticker);
        self.queue.iter().any(queued) || self.unseen.iter().any(|u| u.setting == sticker)
    }

    /// The server refused a sticker for its set. It answers in order, so that
    /// was the first one asked for, which goes no more; returns it.
    pub(super) fn sticker_refused(&mut self) -> Option<Hash> {
        let refused = self.unseen.iter().position(Unseen::is_sticker)?;
        self.unseen.remove(refused).image
    }

    /// The image settings the room shows now need no retry.
    pub(super) fn seen(&mut self, room: &RoomState) {
        self.unseen.retain(|u| !room.shows(u.setting, u.image));
    }

    /// Whether to start downloading the blob, which is then on its way.
    pub(super) fn fetch(&mut self, hash: Hash) -> bool {
        match self.blobs.blobs.get_mut(&hash) {
            None => {
                self.blobs.blobs.insert(hash, Transfer::Fetching);
                true
            }
            Some(blob) => {
                if *blob == Transfer::Unwanted {
                    *blob = Transfer::Fetching;
                }
                false
            }
        }
    }

    /// Nothing names the blob any more: a fetch of it keeps nothing.
    pub(super) fn unwant(&mut self, hash: Hash) {
        match self.blobs.blobs.get_mut(&hash) {
            Some(blob @ Transfer::Fetching) => *blob = Transfer::Unwanted,
            Some(Transfer::Putting) | None => {}
            Some(_) => drop(self.blobs.blobs.remove(&hash)),
        }
    }

    /// Whether the server had none of the blob when last asked.
    pub(super) fn gone(&self, hash: Hash) -> bool {
        self.blobs.blobs.get(&hash) == Some(&Transfer::Gone)
    }

    /// The user or a message asked for the blobs again, so a fetch asks
    /// again.
    pub(super) fn renew(&mut self, hashes: impl IntoIterator<Item = Hash>) {
        for hash in hashes {
            let blob = self.blobs.blobs.get(&hash);
            if let Some(Transfer::Gone | Transfer::Unwritten(_)) = blob {
                self.blobs.blobs.remove(&hash);
            }
        }
    }

    fn fail(&mut self, hash: Hash, now: Instant) {
        self.blobs.blobs.insert(hash, Transfer::Failed);
        self.blobs.retry.get_or_insert(now + FETCH_RETRY);
    }

    /// The disk did not take the blob: it is fetched again later, not at
    /// once.
    pub(super) fn unwritten(&mut self, hash: Hash, now: Instant) {
        if self.blobs.blobs.contains_key(&hash) {
            return;
        }
        let times = self.blobs.unwritten.entry(hash).or_default();
        let wait = FETCH_RETRY * (1 << (*times).min(UNWRITTEN_DOUBLINGS));
        *times += 1;
        (self.blobs.blobs).insert(hash, Transfer::Unwritten(now + wait));
    }

    pub(super) fn retry_at(&self) -> Option<Instant> {
        let unwritten = self.blobs.blobs.values().filter_map(|t| match t {
            Transfer::Unwritten(until) => Some(*until),
            _ => None,
        });
        unwritten.chain(self.blobs.retry).min()
    }

    /// The fetches that failed may go again once due.
    pub(super) fn retry_due(&mut self, now: Instant) {
        if self.blobs.retry.is_some_and(|at| at <= now) {
            self.blobs.retry = None;
            self.blobs.blobs.retain(|_, t| *t != Transfer::Failed);
        }
        (self.blobs.blobs).retain(|_, t| !matches!(t, Transfer::Unwritten(at) if *at <= now));
    }

    pub(super) fn on_blob(&mut self, event: super::BlobEvent, now: Instant) -> Landed {
        use super::BlobEvent;
        match event {
            // From now the server may be named the blob by what waits for it.
            BlobEvent::Stored(hash) => {
                self.blobs.blobs.remove(&hash);
                for q in &mut self.queue {
                    q.left.retain(|h| *h != hash);
                }
            }
            BlobEvent::Unstored(hash) => {
                self.blobs.blobs.remove(&hash);
                let (lost, kept): (Vec<_>, Vec<_>) = (std::mem::take(&mut self.queue).into_iter())
                    .partition(|q| q.left.contains(&hash));
                self.queue = kept.into();
                return Landed::Lost(Unsent::from(lost));
            }
            BlobEvent::Missing(hash) => {
                self.blobs.blobs.insert(hash, Transfer::Gone);
                return Landed::Missing(hash);
            }
            BlobEvent::Unfetched(hash) => self.fail(hash, now),
            BlobEvent::Unwritten(hash) => {
                self.blobs.blobs.remove(&hash);
                return Landed::Unwritten(hash);
            }
            BlobEvent::Fetched(hash, content) => {
                if self.blobs.blobs.remove(&hash) != Some(Transfer::Unwanted) {
                    return Landed::Fetched(hash, content);
                }
            }
        }
        Landed::Nothing
    }

    /// Sends what in the queue may go, and starts the uploads the rest
    /// wait for. A line goes only to the channel it was written for, as
    /// `to` allows: one it does not, which the user may have left or which
    /// went meanwhile, fails, as does a message whose blob the cache lost.
    /// Returns those, and the avatars sent.
    pub(super) fn flush(
        &mut self,
        key: ServerKey,
        to: To,
        chats: &Chats,
        room: &RoomState,
        cache: &Cache,
        fx: &mut Fx,
    ) -> (Unsent, Vec<Hash>) {
        let (mut unsent, mut go, mut waiting) = (Vec::new(), Vec::new(), false);
        for q in std::mem::take(&mut self.queue) {
            let moved = match (&q.msg, to) {
                (Queue::Line(id), To::Here(here)) => chats.find(*id).is_none_or(|(c, _)| c != here),
                (Queue::Line(id), To::Any) => {
                    (chats.find(*id)).is_none_or(|(c, _)| room.channel(c).is_none())
                }
                (Queue::Image(..), _) => false,
            };
            if moved || q.left.iter().any(|h| !cache.has(*h)) {
                unsent.push(q);
                continue;
            }
            for &blob in &q.left {
                if cache.ready(blob) {
                    self.blobs.put(key, blob, fx);
                }
            }
            waiting |= !q.left.is_empty();
            if q.blobs.is_empty() || !waiting {
                go.push(q);
            } else {
                self.queue.push_back(q);
            }
        }
        let mut avatars = Vec::new();
        for q in go {
            let msg = match q.msg {
                Queue::Line(id) => {
                    let Some((channel, line)) = chats.find(id) else {
                        continue;
                    };
                    ClientMsg::Say {
                        say_id: line.say_id,
                        text: line.text.clone(),
                        mentions: line.mentions.clone(),
                        image: line.image,
                        file: line.file.clone(),
                        sticker: line.sticker,
                        channel: Some(channel),
                        command: line.command.clone(),
                        reply: line.reply.as_ref().map(|q| q.seq),
                    }
                }
                Queue::Image(setting, image) => {
                    if image.is_some() && !room.shows(setting, image) {
                        self.unseen.push(Unseen {
                            setting,
                            image,
                            retried: q.retried,
                        });
                    }
                    if let (Setting::Avatar, Some(hash)) = (setting, image) {
                        avatars.push(hash);
                    }
                    setting.msg(image)
                }
            };
            fx.send(key, msg);
        }
        (Unsent::from(unsent), avatars)
    }

    /// Sends again, once, each image message the room does not show yet:
    /// the server denied one of them. One sent again before is not saved.
    pub(super) fn retry_images(&mut self, fx: &mut Fx) {
        let mut lost = 0;
        for u in std::mem::take(&mut self.unseen) {
            // Only what the user still wants goes again.
            let later = self.queue.iter().any(|q| match &q.msg {
                Queue::Image(setting, _) => *setting == u.setting,
                Queue::Line(_) => false,
            });
            let stale = match u.setting {
                Setting::Avatar => u.image != self.sent_avatar,
                _ => later,
            };
            if stale {
                continue;
            }
            if u.retried {
                // A sticker is answered: `Images::settle_added`.
                lost += usize::from(!u.is_sticker());
                continue;
            }
            self.queue.push_back(Queued {
                retried: true,
                ..Queued::new(
                    Queue::Image(u.setting, u.image),
                    u.image.into_iter().collect(),
                )
            });
        }
        let not_saved = Update::BadImage(ImageError::NotSaved);
        fx.answers(std::iter::repeat_n(not_saved, lost));
    }
}
