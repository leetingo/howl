use std::time::Duration;

use howl_proto::sample::Say;
use howl_proto::{
    ChannelInfo, ChannelRead, ClientMsg, CloseReason, Denied, EXTENSIONS_REV, HISTORY,
    MAX_CHANNELS, Mention, Posted, SayId, ServerInfo, ServerMsg, ShareEnd, ShareId, ShareInfo,
    ShareKind, ShareRefusal, Token, User, VERSION, VoiceId, VoiceState, WIRE_REV, now_ms,
};
use tokio::time::Instant;

use super::conn::{ASKED_HOLD, DEVICE_HOLD, backoff};
use super::messages::READ_GAP;
use super::outbox::FETCH_RETRY;
use super::*;
use crate::store::Store;
use crate::view::{
    AdminChange, Chat, Color, Delivery, Feed, FileState, Img, ImgState, Member, MemberInfo,
    Message, MessageImage, Older, Playback, Rights, Room, Server, Settings, ShareBitrate, ShareFps,
    ShareLayer, ShareQuality, Sharing, Status, Talk, Transport, WatchGoal, WatchLayers,
};

mod admin;
mod conn;
mod drafts;
mod extensions;
mod health;
mod images;
mod media;
mod messages;
mod outbox;
mod presence;
mod probe;
mod recall;
mod room;
mod settings;
mod shares;
mod show;
mod sim;
mod stickers;
mod talk;
mod voice;

const A: ServerKey = ServerKey([0xa; 32]);
const B: ServerKey = ServerKey([0xb; 32]);
const ME: UserId = UserId([1; 32]);
const LOBBY: ChannelId = ChannelId(1);
const SIDE: ChannelId = ChannelId(2);
/// A `History` or a `Page` that is full.
const H: u64 = HISTORY as u64;

fn user(n: u8, channel: u32) -> User {
    User {
        availability: Default::default(),
        note: None,
        playing: None,
        id: UserId([n; 32]),
        name: format!("user {n}"),
        color: Color::new(n % Color::COUNT).unwrap(),
        voice: VoiceId(n.into()),
        channel: ChannelId(channel),
        state: VoiceState::default(),
        admin: false,
        avatar: None,
        silenced: false,
        bot: false,
    }
}

/// The info of a server of Lobby and Side that no admin changed, as
/// `T::online` dials.
fn two_channels() -> ServerInfo {
    ServerInfo {
        channels: vec![
            ChannelInfo::new(ChannelId(1), "Lobby"),
            ChannelInfo::new(ChannelId(2), "Side"),
        ],
        ..ServerInfo::default()
    }
}

/// A server's welcome to a new session of this user, as Ann, in the first
/// channel, with `others` online. Lobby and Side keep ids 1 and 2 wherever
/// they are.
fn welcome(channels: Vec<String>, mut others: Vec<User>) -> LinkEvent {
    let channels: Vec<_> = (channels.into_iter().zip(3..))
        .map(|(name, other)| {
            let id = match name.as_str() {
                "Lobby" => 1,
                "Side" => 2,
                _ => other,
            };
            ChannelInfo::new(ChannelId(id), name)
        })
        .collect();
    others.push(User {
        name: "Ann".into(),
        voice: VoiceId(99),
        ..user(1, channels[0].id.0)
    });
    LinkEvent::Welcome {
        users: others,
        server: ServerInfo {
            channels,
            ..ServerInfo::default()
        },
        version: VERSION,
        rev: WIRE_REV,
    }
}

/// The identity an import makes this device.
const OTHER: UserId = UserId([7; 32]);

/// The welcome of `T::online` with no one else online, to `me`.
fn welcome_of(me: UserId) -> LinkEvent {
    let channels = vec!["Lobby".into(), "Side".into()];
    let LinkEvent::Welcome {
        mut users,
        server,
        version,
        rev,
    } = welcome(channels, vec![])
    else {
        unreachable!()
    };
    users.last_mut().unwrap().id = me;
    LinkEvent::Welcome {
        users,
        server,
        version,
        rev,
    }
}

/// The model as the client's loop drives it, its writes kept in `store`.
struct T {
    m: Model,
    store: Store,
    now: Instant,
    /// The jobs the files task took, which it does at once.
    files: Vec<FileJob>,
    /// The files the disk fails to write, or finds changed.
    bad_files: HashSet<Hash>,
    /// What the front end was told since the last `updates`.
    news: Vec<Update>,
}

impl T {
    fn new() -> Self {
        Self::with(Store::open(":memory:".as_ref(), ME).unwrap())
    }

    /// On a device that learned it encodes H.264, as after its first
    /// share.
    fn with(store: Store) -> Self {
        Self::with_me(store, ME)
    }

    /// The model of a device that is `me`, as a start after an import,
    /// that learned it encodes H.264.
    fn with_me(store: Store, me: UserId) -> Self {
        let mut t = Self::unlearned(store, me);
        let h264 = [howl_proto::Codec::H264].into_iter().collect();
        t.m.learned_encodes(h264, t.now);
        t.m.take_out();
        t
    }

    fn unlearned(store: Store, me: UserId) -> Self {
        let mut m = Model::new(me, store.load(me).unwrap(), Cache::empty("/images".into()));
        // This user's shares take 1, 2 and on.
        m.shares.number_from(ShareId(1));
        let mut t = Self {
            m,
            store,
            now: Instant::now(),
            files: Vec::new(),
            bad_files: HashSet::new(),
            news: Vec::new(),
        };
        t.act(Action::SetName("Ann".into()));
        for key in [A, B] {
            let addr = format!("{}:1", key.0[0]);
            t.act(Action::AddServer {
                key,
                addr,
                invite: None,
                channel: None,
            });
        }
        // The user chose A for the mic.
        t.act(Action::SetActive(A));
        t.m.take_out();
        t
    }

    /// Ends a step, as the loop does: the front end is told what changed.
    /// Returns what the model asked for.
    fn step(&mut self) -> Vec<Out> {
        let outs = self.run_out();
        self.tell();
        outs
    }

    /// Tells the front end what changed. A change the model did not mark
    /// is told to no one, and fails here.
    fn tell(&mut self) {
        self.news.extend(self.m.updates());
        self.m.assert_told();
    }

    /// What the front end was told since the last call.
    fn updates(&mut self) -> Vec<Update> {
        self.tell();
        std::mem::take(&mut self.news)
    }

    /// Does what the model asked of the store and the files task; returns
    /// all else it asked for.
    fn run_out(&mut self) -> Vec<Out> {
        let mut outs = Vec::new();
        loop {
            let writes = self.m.take_writes();
            self.store.write(&writes).unwrap();
            let mut done = Vec::new();
            for out in self.m.take_out() {
                match out {
                    Out::Files(job) => {
                        let good = |h| !self.bad_files.contains(h);
                        done.extend(match &job {
                            FileJob::Write(h, _) => Some(FileDone::Saved(*h, good(h))),
                            FileJob::Check(h) => Some(FileDone::Checked(*h, good(h))),
                            FileJob::Delete(_) => None,
                        });
                        self.files.push(job);
                    }
                    out => outs.push(out),
                }
            }
            if done.is_empty() {
                return outs;
            }
            for done in done {
                self.m.on_file(done, self.now);
            }
        }
    }

    /// The files deleted since the last call.
    fn deleted(&mut self) -> Vec<Hash> {
        let jobs = std::mem::take(&mut self.files).into_iter();
        (jobs.filter_map(|j| match j {
            FileJob::Delete(gone) => Some(gone),
            _ => None,
        }))
        .flatten()
        .collect()
    }

    fn act(&mut self, action: Action) -> Vec<Out> {
        self.m.act(action);
        self.step()
    }

    /// Sends the failed message `id` again; returns what that sent.
    fn resend(&mut self, id: i64) -> Vec<Out> {
        let _ = self.m.resend(id);
        self.step()
    }

    /// Says `text` in Lobby on A: whether the model kept it, and what it
    /// sent.
    fn say(&mut self, text: &str) -> (bool, Vec<Out>) {
        let kept = self.m.say(A, LOBBY, text, None, None) == Ok(());
        (kept, self.step())
    }

    /// The generation of the link the model last dialed to `key`.
    fn dialed(out: &[Out], key: ServerKey) -> u64 {
        (out.iter())
            .find_map(|o| match o {
                Out::Dial { server, link, .. } if *server == key => Some(*link),
                _ => None,
            })
            .expect("a dial")
    }

    fn event(&mut self, key: ServerKey, link: u64, event: LinkEvent) -> Vec<Out> {
        self.m.on_link(key, link, event, self.now);
        self.step()
    }

    fn msg(&mut self, key: ServerKey, link: u64, msg: ServerMsg) -> Vec<Out> {
        self.event(key, link, LinkEvent::Msg(msg))
    }

    /// Connects `key` with `others` online in two channels and no share
    /// running; returns the link's generation.
    fn online(&mut self, key: ServerKey, others: Vec<User>) -> u64 {
        self.online_at(key, others, WIRE_REV)
    }

    /// As `online`, on a session of wire revision `rev`.
    fn online_at(&mut self, key: ServerKey, others: Vec<User>, rev: u16) -> u64 {
        self.act(Action::Connect(key));
        let link = self.link(key);
        let channels = vec!["Lobby".into(), "Side".into()];
        let welcome = at_rev(welcome(channels, others), rev);
        self.event(key, link, welcome);
        // The server lists the shares that run after each welcome.
        self.msg(key, link, ServerMsg::Shares(Vec::new()));
        link
    }

    fn pass(&mut self, d: Duration) -> Vec<Out> {
        self.now += d;
        self.m.on_time(self.now);
        self.step()
    }

    /// The whole state as the front end would see it now.
    fn servers(&mut self) -> Vec<Server> {
        self.m.servers.iter().map(|e| self.m.server(e)).collect()
    }

    fn server(&mut self, key: ServerKey) -> Server {
        self.servers().into_iter().find(|s| s.key == key).unwrap()
    }

    fn room(&mut self, key: ServerKey) -> Room {
        self.server(key).room.expect("a room")
    }

    fn settings(&mut self) -> Settings {
        self.m.settings()
    }

    /// The generation of the link to `key`, dialing or online.
    fn link(&self, key: ServerKey) -> u64 {
        let e = self.m.servers.iter().find(|e| e.saved.key == key);
        e.and_then(|e| e.conn.link_id()).expect("a link")
    }

    /// When the retry of `key`'s dropped link is due.
    fn retry_until(&self, key: ServerKey) -> Instant {
        let e = self.m.servers.iter().find(|e| e.saved.key == key).unwrap();
        let Conn::Waiting { until, .. } = e.conn else {
            panic!("not waiting")
        };
        until
    }

    /// Passes the time until `key`'s retry is due, which dials it.
    fn retry(&mut self, key: ServerKey) -> Vec<Out> {
        let wait = self.retry_until(key) - self.now;
        self.pass(wait)
    }

    /// The lines `key` holds in `channel`.
    fn held(&self, key: ServerKey, channel: ChannelId) -> usize {
        let e = self.m.servers.iter().find(|e| e.saved.key == key).unwrap();
        e.messages.lines(channel).count()
    }

    /// The member list of `key` as the model keeps it.
    fn member_list(&self, key: ServerKey) -> Option<Vec<MemberInfo>> {
        let e = self.m.servers.iter().find(|e| e.saved.key == key).unwrap();
        e.lists.list().cloned()
    }

    fn cache(&self) -> &Cache {
        self.m.images.cache()
    }

    fn cache_mut(&mut self) -> &mut Cache {
        self.m.images.cache_mut()
    }
}

fn set_state(key: ServerKey, muted: bool, deafened: bool) -> Out {
    Out::Send(
        key,
        ClientMsg::SetState(VoiceState {
            muted,
            deafened,
            off: false,
        }),
    )
}

const C: ServerKey = ServerKey([0xc; 32]);

/// The welcome of a session of wire revision `rev`.
fn at_rev(welcome: LinkEvent, rev: u16) -> LinkEvent {
    match welcome {
        LinkEvent::Welcome {
            users,
            server,
            version,
            ..
        } => LinkEvent::Welcome {
            users,
            server,
            version,
            rev,
        },
        other => other,
    }
}

impl T {
    fn welcome(&mut self, key: ServerKey, link: u64, channels: &[&str]) -> Vec<Out> {
        self.welcome_at(key, link, channels, WIRE_REV)
    }

    /// As `welcome`, of a session of wire revision `rev`.
    fn welcome_at(&mut self, key: ServerKey, link: u64, channels: &[&str], rev: u16) -> Vec<Out> {
        let channels = channels.iter().map(|c| c.to_string()).collect();
        let welcome = at_rev(welcome(channels, vec![]), rev);
        self.event(key, link, welcome)
    }

    /// This device becomes `OTHER`, as an import makes it, and `key`'s
    /// next session welcomes it; returns that link's generation.
    fn become_other(&mut self, key: ServerKey) -> u64 {
        self.m.set_me(OTHER);
        let link = T::dialed(&self.step(), key);
        self.event(key, link, welcome_of(OTHER));
        self.msg(key, link, ServerMsg::Shares(Vec::new()));
        link
    }

    fn active(&mut self) -> Option<ServerKey> {
        self.settings().active
    }
}

impl T {
    /// The chat the front end would show for `key` now.
    fn chat(&mut self, key: ServerKey) -> Option<Chat> {
        self.m.chat(key)
    }

    fn said(&mut self, key: ServerKey) -> Vec<(String, Delivery)> {
        let chat = self.chat(key).expect("a chat");
        (chat.messages.into_iter())
            .map(|m| (m.text, m.delivery))
            .collect()
    }
}

/// A message the server stamped at `at`, which also numbers it.
fn chat(from: UserId, at: u64, text: &str) -> howl_proto::Chat {
    howl_proto::Chat {
        seq: at,
        from,
        say_id: ANY,
        name: "someone".into(),
        color: Color::default(),
        at,
        text: text.into(),
        mentions: Vec::new(),
        image: None,
        file: None,
        bot: false,
        command: None,
        reply: None,
        recalled: None,
        sticker: None,
    }
}

/// Where a test does not care which `SayId` a `Say` holds: `masked` puts
/// this in its place.
const ANY: SayId = SayId([0; 6]);

/// `out` with `ANY` as the `say_id` of each `Say`.
fn masked(mut out: Vec<Out>) -> Vec<Out> {
    for o in &mut out {
        if let Out::Send(_, ClientMsg::Say { say_id, .. }) = o {
            *say_id = ANY;
        }
    }
    out
}

/// The server's copy of each `Say` in `out`, in order: the first numbered
/// and stamped `seq`, the next `seq + 1`, and so on.
fn echoes(out: &[Out], seq: u64) -> Vec<howl_proto::Chat> {
    let says = out.iter().filter_map(|o| match o {
        Out::Send(
            _,
            ClientMsg::Say {
                say_id,
                text,
                mentions,
                image,
                file,
                sticker,
                ..
            },
        ) => Some((*say_id, text, mentions, *image, file, *sticker)),
        _ => None,
    });
    (says.zip(seq..))
        .map(
            |((say_id, text, mentions, image, file, sticker), seq)| howl_proto::Chat {
                say_id,
                mentions: mentions.clone(),
                image,
                file: file.clone(),
                sticker,
                ..chat(ME, seq, text)
            },
        )
        .collect()
}

/// The server's copy of the one `Say` in `out`.
fn echo(out: &[Out], seq: u64) -> howl_proto::Chat {
    let mut all = echoes(out, seq);
    assert_eq!(all.len(), 1, "{out:?}");
    all.remove(0)
}

fn heard(channel: u32, chat: howl_proto::Chat) -> ServerMsg {
    let channel = ChannelId(channel);
    ServerMsg::Chat { channel, chat }
}

fn s(text: &str, delivery: Delivery) -> (String, Delivery) {
    (text.into(), delivery)
}

/// The summary of a login: each channel's newest message and the newest
/// read there, in Lobby and Side.
fn unread(lasts: [u64; 2], reads: [u64; 2], mentions: Vec<Posted>) -> ServerMsg {
    let channel = |i: usize| ChannelRead {
        tail: lasts[i],
        channel: [LOBBY, SIDE][i],
        last: lasts[i],
        read: reads[i],
    };
    ServerMsg::Unread {
        channels: vec![channel(0), channel(1)],
        mentions,
    }
}

impl T {
    /// Whether Lobby and Side are unread on `key`.
    fn unread(&mut self, key: ServerKey) -> [bool; 2] {
        let room = self.room(key);
        let of = |c| room.channel(c).unwrap().unread;
        [of(LOBBY), of(SIDE)]
    }
}

fn read(key: ServerKey, channel: ChannelId, seq: u64) -> Out {
    Out::Send(key, ClientMsg::Read { channel, seq })
}

impl T {
    /// The lines kept for `key`, as the next start reads them.
    fn kept(&mut self, key: ServerKey) -> Vec<(String, Delivery)> {
        let lines = self.store.load(ME).unwrap().lines.into_iter();
        (lines.filter(|(server, ..)| *server == key))
            .map(|(_, _, l)| (l.text, l.delivery))
            .collect()
    }
}

const TEST: ShareSource = ShareSource::Test {
    width: 64,
    height: 36,
    fps: 30,
};

/// This user's first share, of `source`, or its end.
fn share(source: Option<ShareSource>, request: u64) -> Out {
    share_as(1, source, request)
}

/// Whether `out` starts or changes a share of this user's.
fn shares(out: &[Out]) -> bool {
    (out.iter()).any(|o| {
        matches!(
            o,
            Out::Plane(_, share::ToPlane::Share { share: Some(_), .. })
        )
    })
}

/// This user's share `id`, of `source`, or its end.
fn share_as(id: u64, source: Option<ShareSource>, request: u64) -> Out {
    Out::Plane(
        A,
        share::ToPlane::Share {
            share: source.map(|s| (ShareId(id), s)),
            shape: crate::share::Shape::default(),
            paused: false,
            request,
        },
    )
}

/// The plane hears who is in the channel of this user's share.
fn viewers<const N: usize>(ids: [u8; N]) -> Out {
    let ids = ids.map(|n| UserId([n; 32]));
    Out::Plane(A, share::ToPlane::Viewers(ids.into()))
}

fn watch(sharer: Option<UserId>, request: u64) -> Out {
    Out::Plane(
        A,
        share::ToPlane::Watch {
            watch: sharer.map(target),
            request,
        },
    )
}

fn plane(event: PlaneEvent) -> LinkEvent {
    LinkEvent::Plane(event)
}

/// The screen share `sharer` runs in Lobby, named by the sharer's number.
fn lobby_share(sharer: UserId) -> ShareInfo {
    ShareInfo {
        id: ShareId(sharer.0[0].into()),
        user: sharer,
        channel: LOBBY,
        kind: ShareKind::Screen,
        started: 1_000,
        paused: false,
        full: false,
    }
}

fn started(sharer: UserId) -> ServerMsg {
    ServerMsg::ShareStarted(lobby_share(sharer))
}

/// The end of `sharer`'s share with their link, which may come back.
fn lost(sharer: UserId) -> ServerMsg {
    ServerMsg::ShareEnded {
        id: lobby_share(sharer).id,
        end: ShareEnd::Lost,
    }
}

fn target(sharer: UserId) -> share::Target {
    share::Target {
        share: lobby_share(sharer).id,
        sharer,
    }
}

/// The plane's word that a lane to `sharer` is open, and a path carries
/// it.
fn watching(sharer: Option<UserId>) -> LinkEvent {
    LinkEvent::Plane(PlaneEvent::Watching(sharer.map(|u| (u, true))))
}

/// Online on A and B, with `other` sharing in Lobby on A, which this
/// user shares to and watches.
fn sharing_and_watching(t: &mut T, other: &User) -> u64 {
    let link = t.online(A, vec![other.clone()]);
    t.online(B, vec![]);
    t.msg(A, link, started(other.id));
    t.act(Action::Share {
        server: A,
        channel: LOBBY,
        source: TEST,
    });
    t.act(Action::Watch {
        server: A,
        share: Some(lobby_share(other.id).id),
    });
    let room = t.room(A);
    assert_eq!(
        (room.share, room.watch.map(|w| w.sharer)),
        (Some(TEST), Some(other.id))
    );
    link
}

/// What a member shows of `info`.
fn shown(info: ShareInfo) -> Sharing {
    Sharing {
        id: info.id,
        channel: info.channel,
        kind: info.kind,
        started_ms: info.started,
        paused: info.paused,
        full: info.full,
    }
}

/// The share starts the room on `A` lists: by whom, which, when, and
/// whether this user saw it.
fn starts(t: &mut T) -> Vec<(UserId, ShareId, u64, bool)> {
    (t.room(A).started.iter())
        .map(|s| (s.sharer, s.share, s.at_ms, s.read))
        .collect()
}

fn member(room: &Room, id: UserId) -> &Member {
    room.members.iter().find(|m| m.id == id).unwrap()
}

fn hash(n: u8) -> Hash {
    Hash([n; 32])
}

/// A picture whose blobs are `n` and `n + 100`.
fn picture(n: u8) -> Picture {
    Picture {
        full: hash(n),
        thumb: hash(n + 100),
        width: 1600,
        height: 1200,
    }
}

fn ready(t: &T, n: u8) -> ImgState {
    ImgState::Ready(t.cache().path(hash(n)))
}

/// An avatar's bytes, under `hash(n)`.
fn face(n: u8) -> Made {
    Made::Avatar(hash(n), vec![n; 100])
}

fn set_avatar(server: Option<ServerKey>) -> Action {
    Action::SetAvatar {
        server,
        image: Some(vec![1]),
    }
}

fn server_icon(image: Option<Vec<u8>>) -> Action {
    Action::Admin {
        server: A,
        change: AdminChange::ServerIcon(image),
    }
}

/// What someone else says in a channel: a picture alone.
fn theirs(n: u8, channel: u32) -> ServerMsg {
    let chat = howl_proto::Chat {
        image: Some(picture(n)),
        ..chat(UserId([2; 32]), n.into(), "")
    };
    heard(channel, chat)
}

fn get(hash: Hash, purpose: Purpose) -> Out {
    Out::Get(A, hash, purpose)
}

fn fetched(n: u8, size: usize) -> BlobEvent {
    BlobEvent::Fetched(hash(n), Content::Bytes(vec![n; size]))
}

impl T {
    /// The image the step started to make, made as `made` says.
    fn made(&mut self, out: &[Out], made: Result<Made, ImageError>) -> (Option<Sent>, Vec<Out>) {
        let job = (out.iter())
            .find_map(|o| match o {
                Out::Make { job, .. } => Some(*job),
                _ => None,
            })
            .expect("an image to make");
        let answer = self.m.made(job, made);
        (answer, self.step())
    }

    fn blob(&mut self, key: ServerKey, link: u64, event: BlobEvent) -> Vec<Out> {
        self.event(key, link, LinkEvent::Blob(event))
    }

    /// Asks to send a file in Lobby on A; returns what that sent.
    fn ask(&mut self) -> Vec<Out> {
        let answer = self
            .m
            .attach(A, LOBBY, "a.jpg".into(), Source::Bytes(vec![1]), None);
        assert!(matches!(answer, Answer::Later(_)));
        self.step()
    }

    /// Sends a file in Lobby on A, which the core then makes into
    /// `picture`.
    fn show(&mut self, picture: Picture) -> (Option<Sent>, Vec<Out>) {
        let out = self.ask();
        self.made(
            &out,
            Ok(Made::Picture(picture, [vec![1; 1000], vec![2; 100]])),
        )
    }

    fn image(&mut self, key: ServerKey, i: usize) -> MessageImage {
        self.chat(key).unwrap().messages[i].image.clone().unwrap()
    }

    fn bad_images(&mut self) -> Vec<ImageError> {
        (self.updates().into_iter())
            .filter_map(|u| match u {
                Update::BadImage(why) => Some(why),
                _ => None,
            })
            .collect()
    }

    fn join(&mut self, link: u64, channel: u32) {
        let channel = ChannelId(channel);
        self.act(Action::Join { server: A, channel });
        self.msg(
            A,
            link,
            ServerMsg::Moved {
                id: ME,
                channel,
                by: None,
            },
        );
    }
}

fn set(h: Option<u8>) -> Out {
    Out::Send(A, ClientMsg::SetAvatar(h.map(hash)))
}

impl T {
    fn file_state(&mut self, key: ServerKey, n: u8) -> FileState {
        let chat = self.chat(key).unwrap();
        let mut files = chat.messages.into_iter().filter_map(|m| m.file);
        files.find(|f| f.hash == hash(n)).expect("the file").state
    }

    fn fetch_file(&mut self, n: u8) -> Vec<Out> {
        self.act(Action::FetchFile {
            server: A,
            file: hash(n),
        })
    }

    /// The answers to `FetchFile` since the last updates.
    fn fetched(&mut self) -> Vec<(Hash, Result<std::path::PathBuf, Unfetched>)> {
        (self.updates().into_iter())
            .filter_map(|u| match u {
                Update::Fetched {
                    server: A,
                    file,
                    got,
                } => Some((file, got)),
                _ => None,
            })
            .collect()
    }
}

const ADMIN: UserId = UserId([2; 32]);

fn moved_by(channel: ChannelId, by: Option<UserId>) -> ServerMsg {
    ServerMsg::Moved {
        id: ME,
        channel,
        by,
    }
}

/// The moves among `out`.
fn moves(out: &[Out]) -> Vec<ChannelId> {
    (out.iter())
        .filter_map(|o| match o {
            Out::Send(A, ClientMsg::Move(c)) => Some(*c),
            _ => None,
        })
        .collect()
}

fn history(channel: u32, seqs: std::ops::Range<u64>) -> ServerMsg {
    let bob = UserId([2; 32]);
    ServerMsg::History {
        events: Vec::new(),
        channel: ChannelId(channel),
        chats: seqs.map(|n| chat(bob, n, &n.to_string())).collect(),
    }
}

fn page(before: u64, seqs: std::ops::Range<u64>, start: bool) -> ServerMsg {
    let bob = UserId([2; 32]);
    ServerMsg::Page {
        events: Vec::new(),
        channel: LOBBY,
        before,
        chats: seqs.map(|n| chat(bob, n, &n.to_string())).collect(),
        start,
    }
}

fn older(t: &mut T) -> Older {
    t.chat(A).unwrap().older
}
