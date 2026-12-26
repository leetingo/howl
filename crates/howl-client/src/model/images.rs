//! The images and files this device keeps, the images it makes off the
//! core's thread, the avatars that wait to become the setting, and what
//! the user opened or asked for on each server.

use std::collections::{HashSet, VecDeque};

use howl_proto::{ChatFile, safe_file_name};

use super::Out;
use super::fx::Fx;
use super::names::Names;
use super::{Setting, Update};
use crate::cache::{Cache, Content, FileDone, FileJob};
use crate::prepare::Shape;
use crate::store::NamedBy;
use crate::view::{
    Added, ChannelId, FileState, Hash, ImageError, Img, ImgState, MessageFile, NotAdded, ServerKey,
    Source, Unfetched,
};

/// What to do with an image or a file once it is made.
#[derive(Debug)]
pub(super) enum Job {
    Set(Target),
    /// A chat message of its own: a picture or a file.
    Attach {
        server: ServerKey,
        channel: ChannelId,
        name: String,
        /// The seq of the message it replies to, if any.
        reply: Option<u64>,
    },
    /// A sticker for the server's set, or for 我的表情.
    Sticker(Option<ServerKey>),
}

impl Job {
    fn shape(&self) -> Shape {
        match self {
            Self::Set(Target::Game(Art::Icon)) => Shape::GameIcon,
            Self::Set(Target::Game(Art::Wide)) => Shape::GameWide,
            Self::Set(_) => Shape::Avatar,
            Self::Attach { .. } => Shape::Attachment,
            Self::Sticker(_) => Shape::Sticker,
        }
    }

    fn lane(&self) -> usize {
        usize::from(matches!(self, Self::Sticker(_)))
    }
}

/// How many are made at once: one sticker, which may take seconds, and one
/// of the rest, so that no picture or file of the chat waits for a sticker.
const LANES: usize = 2;

/// A sticker of this user's that no set shows yet.
struct Adding {
    /// The job whose answer waits.
    job: u64,
    to: Option<ServerKey>,
    sticker: Hash,
}

/// The avatar or icon a made image becomes, or the picture of the game
/// played. A later job for the same target makes an earlier one moot. A chat
/// message has no target, so two with the same text stay two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Avatar(Option<ServerKey>),
    ServerIcon(ServerKey),
    ChannelIcon(ServerKey, ChannelId),
    Game(Art),
}

/// The pictures of a game.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Art {
    Icon,
    Wide,
}

impl Target {
    /// The server an icon is for, and the icon.
    pub(super) fn icon(self) -> Option<(ServerKey, Setting)> {
        match self {
            Self::Avatar(_) | Self::Game(_) => None,
            Self::ServerIcon(key) => Some((key, Setting::ServerIcon)),
            Self::ChannelIcon(key, channel) => Some((key, Setting::ChannelIcon(channel))),
        }
    }
}

/// An avatar the user picked. It becomes the setting once every online
/// server it applies to has stored it, so an upload that fails changes
/// nothing.
struct NewAvatar {
    /// `None` for the global avatar.
    scope: Option<ServerKey>,
    hash: Hash,
    /// The online servers it still waits for.
    waiting: Vec<ServerKey>,
}

pub(super) struct Images {
    cache: Cache,
    names: Names,
    /// The images and files to make, in the order asked, with their job's
    /// number.
    jobs: VecDeque<(u64, Job, Source)>,
    /// The one being made in each lane; its job is `None` once a later change
    /// made it moot.
    making: [Option<(u64, Option<Job>)>; LANES],
    next_job: u64,
    /// Avatars made that are not the setting yet, one for each scope.
    avatars: Vec<NewAvatar>,
    adding: Vec<Adding>,
}

impl Images {
    pub(super) fn new(cache: Cache, named: Vec<(Hash, NamedBy)>, fx: &mut Fx) -> Self {
        Self {
            names: Names::new(named, &cache, fx),
            cache,
            jobs: VecDeque::new(),
            making: Default::default(),
            next_job: 0,
            avatars: Vec::new(),
            adding: Vec::new(),
        }
    }

    pub(super) fn cache(&self) -> &Cache {
        &self.cache
    }

    pub(super) fn names(&self) -> &Names {
        &self.names
    }

    pub(super) fn names_mut(&mut self) -> &mut Names {
        &mut self.names
    }

    #[cfg(test)]
    pub(super) fn cache_mut(&mut self) -> &mut Cache {
        &mut self.cache
    }

    /// Starts making `source` for the job off the core's thread, once the
    /// jobs asked before in its lane are made. An avatar, an icon or a game's
    /// picture makes moot any job for the same one not made yet. Returns the
    /// job's number.
    pub(super) fn make(&mut self, job: Job, source: Source, fx: &mut Fx) -> u64 {
        if let Job::Set(target) = job {
            self.cancel(target);
        }
        let id = self.number();
        self.make_as(id, job, source, fx);
        id
    }

    /// As `make`, for a job that has its number.
    pub(super) fn make_as(&mut self, id: u64, job: Job, source: Source, fx: &mut Fx) {
        self.jobs.push_back((id, job, source));
        self.next_makes(fx);
    }

    /// The number of a new job.
    pub(super) fn number(&mut self) -> u64 {
        self.next_job += 1;
        self.next_job - 1
    }

    fn next_makes(&mut self, fx: &mut Fx) {
        for lane in 0..LANES {
            if self.making[lane].is_some() {
                continue;
            }
            let next = self.jobs.iter().position(|(_, job, _)| job.lane() == lane);
            let Some((id, job, source)) = next.and_then(|at| self.jobs.remove(at)) else {
                continue;
            };
            let shape = job.shape();
            self.making[lane] = Some((id, Some(job)));
            fx.out(Out::Make {
                job: id,
                shape,
                source,
            });
        }
    }

    /// A later change to the same target: what an earlier one still makes or
    /// waits for comes to nothing.
    pub(super) fn cancel(&mut self, target: Target) {
        let moot = |job: &Job| matches!(job, Job::Set(t) if *t == target);
        self.jobs.retain(|(_, job, _)| !moot(job));
        for (_, making) in self.making.iter_mut().flatten() {
            making.take_if(|job| moot(job));
        }
        if let Target::Avatar(scope) = target {
            self.avatars.retain(|a| a.scope != scope);
        }
    }

    /// The job `id` made, which starts the next; `Some(None)` for one a
    /// later change made moot.
    pub(super) fn made(&mut self, id: u64, fx: &mut Fx) -> Option<Option<Job>> {
        let mut lanes = self.making.iter_mut();
        let (_, job) = lanes.find_map(|lane| lane.take_if(|(made, _)| *made == id))?;
        self.next_makes(fx);
        Some(job)
    }

    /// The sticker is on its way to the set `to`: `job` is answered once it is
    /// there or cannot be.
    pub(super) fn add(&mut self, job: u64, to: Option<ServerKey>, sticker: Hash) {
        self.adding.push(Adding { job, to, sticker });
    }

    /// The server refused the sticker for its set.
    pub(super) fn refused(&mut self, key: ServerKey, sticker: Hash, why: NotAdded, fx: &mut Fx) {
        let refused = |a: &Adding| a.to == Some(key) && a.sticker == sticker;
        if let Some(at) = self.adding.iter().position(refused) {
            fx.added(self.adding.remove(at).job, Err(why));
        }
    }

    /// Answers each sticker added whose set has it now, or never will.
    /// `server` tells of one for a server's set, `None` while it is on its
    /// way. One of 我的表情 is there once its file is written.
    pub(super) fn settle_added(
        &mut self,
        server: impl Fn(ServerKey, Hash) -> Option<Added>,
        fx: &mut Fx,
    ) {
        let cache = &self.cache;
        self.adding.retain(|a| {
            let settled = match a.to {
                Some(key) => server(key, a.sticker),
                None if cache.ready(a.sticker) => Some(Ok(())),
                None if cache.has(a.sticker) => None,
                None => Some(Err(NotAdded::Image(ImageError::NotSaved))),
            };
            settled.map(|added| fx.added(a.job, added)).is_none()
        });
    }

    /// Drops the stickers not made yet for the set of a server that is not
    /// `online`: none of them can join it now.
    pub(super) fn drop_unaddable(&mut self, online: impl Fn(ServerKey) -> bool, fx: &mut Fx) {
        let lost = |job: &Job| matches!(job, Job::Sticker(Some(key)) if !online(*key));
        let mut drop = |id| fx.added(id, Err(NotAdded::Unavailable));
        self.jobs.retain(|(id, job, _)| match lost(job) {
            true => {
                drop(*id);
                false
            }
            false => true,
        });
        for (id, making) in self.making.iter_mut().flatten() {
            if making.take_if(|job| lost(job)).is_some() {
                drop(*id);
            }
        }
    }

    /// Keeps the image or file in the cache, written off the core's thread.
    pub(super) fn save(&mut self, hash: Hash, content: Content, fx: &mut Fx) {
        fx.extend(self.cache.save(hash, content).map(Out::Files));
    }

    /// A copy found at the start is checked at its first use.
    pub(super) fn touch(&mut self, hash: Hash, fx: &mut Fx) {
        fx.extend(self.cache.touch(hash).map(Out::Files));
    }

    pub(super) fn done(&mut self, done: FileDone, fx: &mut Fx) {
        if let Some(gone) = self.cache.done(done) {
            self.names.forget(gone, fx);
        }
    }

    pub(super) fn over(&self) -> bool {
        self.cache.over()
    }

    /// Lets the files go that are not `pinned`.
    pub(super) fn evict(&mut self, pinned: &HashSet<Hash>, fx: &mut Fx) {
        let gone = self.cache.evict(pinned);
        if let Some(FileJob::Delete(blobs)) = &gone {
            blobs.iter().for_each(|b| self.names.forget(*b, fx));
        }
        fx.extend(gone.map(Out::Files));
    }

    /// Lets the files go, whatever the quota.
    pub(super) fn drop(&mut self, hashes: Vec<Hash>, fx: &mut Fx) {
        hashes.iter().for_each(|h| self.names.forget(*h, fx));
        fx.extend(self.cache.drop(hashes).map(Out::Files));
    }

    /// An avatar made for `scope`, which becomes the setting once each
    /// of the `waiting` servers stored it.
    pub(super) fn new_avatar(
        &mut self,
        scope: Option<ServerKey>,
        hash: Hash,
        waiting: Vec<ServerKey>,
    ) {
        self.avatars.push(NewAvatar {
            scope,
            hash,
            waiting,
        });
    }

    /// The avatar on its way for `scope`.
    pub(super) fn pending(&self, scope: Option<ServerKey>) -> Option<Hash> {
        (self.avatars.iter().find(|a| a.scope == scope)).map(|a| a.hash)
    }

    pub(super) fn pending_hashes(&self) -> impl Iterator<Item = Hash> + '_ {
        self.avatars.iter().map(|a| a.hash)
    }

    /// `key` was sent these avatars.
    pub(super) fn sent(&mut self, key: ServerKey, avatars: &[Hash]) {
        for a in &mut self.avatars {
            if avatars.contains(&a.hash) {
                a.waiting.retain(|k| *k != key);
            }
        }
    }

    /// `key` did not store `hash`; whether the user picked it, which then
    /// is not saved.
    pub(super) fn unstored(&mut self, key: ServerKey, hash: Hash) -> bool {
        let picked = |a: &NewAvatar| a.hash == hash && a.waiting.contains(&key);
        let any = self.avatars.iter().any(picked);
        self.avatars.retain(|a| !picked(a));
        any
    }

    /// The new avatars whose file is written and that no `online` server
    /// waits for, which become the setting, and how many could not be
    /// written, which are not saved.
    pub(super) fn settle(
        &mut self,
        online: &[ServerKey],
    ) -> (Vec<(Option<ServerKey>, Hash)>, usize) {
        let (mut done, mut lost) = (Vec::new(), 0);
        let cache = &self.cache;
        self.avatars.retain_mut(|a| {
            a.waiting.retain(|k| online.contains(k));
            if !cache.has(a.hash) {
                lost += 1;
                return false;
            }
            let settled = a.waiting.is_empty() && cache.ready(a.hash);
            if settled {
                done.push((a.scope, a.hash));
            }
            !settled
        });
        (done, lost)
    }

    /// One of a server's images, as far as it got; `gone` if the server
    /// had none when last asked.
    pub(super) fn img(&self, hash: Hash, gone: bool) -> Img {
        let state = if self.cache.ready(hash) {
            ImgState::Ready(self.cache.path(hash))
        } else if gone && !self.cache.has(hash) {
            ImgState::Gone
        } else {
            ImgState::Loading
        };
        Img { hash, state }
    }

    /// One of a server's files, as far as it got.
    pub(super) fn file(&self, f: &ChatFile, gone: bool, asked: bool) -> MessageFile {
        let state = if self.cache.ready(f.hash) {
            FileState::Ready(self.cache.path(f.hash))
        } else if gone && !self.cache.has(f.hash) {
            FileState::Gone
        } else if self.cache.busy(f.hash) || asked {
            FileState::Loading
        } else {
            FileState::Remote
        };
        MessageFile {
            hash: f.hash,
            name: safe_file_name(&f.name),
            size: u64::from(f.size),
            state,
        }
    }

    /// One of this user's own, which no server need have.
    pub(super) fn own_img(&self, hash: Hash) -> Img {
        let state = if self.cache.ready(hash) {
            ImgState::Ready(self.cache.path(hash))
        } else if self.cache.has(hash) {
            ImgState::Loading
        } else {
            ImgState::Gone
        };
        Img { hash, state }
    }
}

/// What the user opened or asked for on a server.
#[derive(Default)]
pub(super) struct Asked {
    /// The full picture the user opened last, which the viewer may show.
    opened: Option<Hash>,
    /// The files the user asked for while in the room and not ready yet,
    /// which the cache keeps; once ready, it may let them go as any other.
    files: HashSet<Hash>,
    /// The user opened the server's set of stickers.
    stickers: bool,
}

impl Asked {
    pub(super) fn open_stickers(&mut self) {
        self.stickers = true;
    }

    pub(super) fn stickers(&self) -> bool {
        self.stickers
    }

    pub(super) fn open(&mut self, image: Hash) {
        self.opened = Some(image);
    }

    /// The picture `image` is gone, so it is open no more.
    pub(super) fn close(&mut self, image: Hash) {
        self.opened.take_if(|open| *open == image);
    }

    pub(super) fn ask(&mut self, file: Hash) {
        self.files.insert(file);
    }

    pub(super) fn opened(&self) -> Option<Hash> {
        self.opened
    }

    pub(super) fn files(&self) -> impl Iterator<Item = Hash> + '_ {
        self.files.iter().copied()
    }

    pub(super) fn asks(&self, file: Hash) -> bool {
        self.files.contains(&file)
    }

    /// Answers that `file` did not come, if it was asked for.
    pub(super) fn unfetched(&mut self, key: ServerKey, file: Hash, why: Unfetched, fx: &mut Fx) {
        if self.files.remove(&file) {
            fx.chat_changed(key);
            let got = Err(why);
            fx.answer(Update::Fetched {
                server: key,
                file,
                got,
            });
        }
    }

    /// Each file asked for is answered once it is here.
    pub(super) fn answer_ready(&mut self, key: ServerKey, cache: &Cache, fx: &mut Fx) {
        for &file in self.files.iter().filter(|h| cache.ready(**h)) {
            let (server, got) = (key, Ok(cache.path(file)));
            fx.answer(Update::Fetched { server, file, got });
        }
        self.files.retain(|h| !cache.ready(*h));
    }

    /// The room ended: nothing stays open, and each file asked for fails.
    pub(super) fn end(&mut self, key: ServerKey, fx: &mut Fx) {
        self.opened = None;
        self.stickers = false;
        for file in std::mem::take(&mut self.files) {
            let got = Err(Unfetched::Failed);
            fx.answer(Update::Fetched {
                server: key,
                file,
                got,
            });
        }
    }
}
