//! The client: one thread whose loop owns the model, every server's link
//! handles and the media. Actions come in on a channel and whole blocks of
//! state go out to the sink. Images are made, and files written, checked
//! and deleted, on blocking threads, as the loop carries the voice.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use howl_audio::trigger::{Access, Busy, Listener, Report, Trigger};
use howl_proto::{Keypair, UserId, load_or_create_keypair};
use tokio::sync::{mpsc, oneshot};
use tokio::task::spawn_blocking;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep_until, timeout_at};

use crate::blobs::Blobs;
use crate::cache::{self, Cache, FileDone, IMAGES_DIR};
use crate::link::{BYE_WAIT, Dial, FromLink, Handle, probe};
use crate::model::{Answer, LinkEvent, Model, Out};
use crate::platform::keep_private;
use crate::prepare::{Made, Source, make};
use crate::store::{STORE_FILE, Store, Write};
use crate::video::Video;
use crate::view::{
    Action, AudioEvent, ChannelId, Cue, Failure, ImageError, MicLevel, NotSent, Sent, ServerKey,
    ShareProblem, ShareSource, Threshold, Update,
};

/// The media encodes one packet per 20 ms frame but cannot wake the loop,
/// so the loop polls it, 100 times a second. A packet waits for the next
/// poll, which is due at most 10 ms later; a busy loop adds to that.
const COLLECT_INTERVAL: Duration = Duration::from_millis(10);
pub const IDENTITY_FILE: &str = "identity.key";
/// Held locked while a client runs, so a second client on the same
/// directory fails at its start instead of overwriting the first's state.
const LOCK_FILE: &str = "howl.lock";
/// How often the store thread retries transient SQLite lock/busy errors.
const STORE_RETRY: Duration = Duration::from_millis(200);
/// Upper bound on SQLite's wait during final flush on `Client::drop`, keeping
/// teardown within the documented 5 s budget.
const STORE_SHUTDOWN_WAIT: Duration = Duration::from_secs(4);

/// The one audio device of the client, for every server at once. No method
/// may block: the client's loop calls them all. Each default does nothing,
/// as media with no device does.
pub trait Media: Send + 'static {
    /// Takes one packet from a speaker as soon as it arrives. The client
    /// gives each user's session on each server its own speaker id and
    /// never gives it to another.
    fn deliver(&mut self, _speaker: u32, _frame: u32, _packet: &[u8]) {}
    /// Takes one packet of a watched share's sound, 48 kHz stereo Opus,
    /// which plays with the voices: the client gives each watch a speaker
    /// id as it does a session. Its picture shows `picture` after the
    /// first of its packets came; the sound waits for it, up to 80 ms.
    fn deliver_share(&mut self, _speaker: u32, _frame: u32, _packet: &[u8], _picture: Duration) {}
    /// Hands over every packet encoded since the last call, oldest first.
    fn collect(&mut self, _send: &mut dyn FnMut(u32, &[u8])) {}
    /// Whether to encode what the microphone hears. The client drops what
    /// is collected while closed, but a closed mic should send nothing at
    /// all, not even the end of a frame.
    fn set_mic(&mut self, _open: bool) {}
    fn set_sound(&mut self, _on: bool) {}
    /// The factor for the speaker's samples: 1 plays them as they arrive,
    /// 0 silences them. A new speaker starts at 1.
    fn set_gain(&mut self, _speaker: u32, _gain: f32) {}
    /// The speaker's session ended and the client never names it again, so
    /// the media may drop what it holds for it, its gain included.
    fn forget(&mut self, _speaker: u32) {}
    /// Reports each speaker that started or stopped playing since the last
    /// call, and `MIC` for the user's own speech. The media decides how
    /// long a pause ends speech.
    fn speaking(&mut self, _report: &mut dyn FnMut(u32, bool)) {}
    /// Whether microphone audio goes out with background noise removed.
    fn set_denoise(&mut self, _on: bool) {}
    /// How loud speech must be for the voice gate to open.
    fn set_threshold(&mut self, _threshold: Threshold) {}
    /// While on, the microphone is rated for `level` also while muted;
    /// it sends nothing more.
    fn set_metering(&mut self, _on: bool) {}
    /// The microphone as a meter shows it now; the floor while no device
    /// runs.
    fn level(&mut self) -> MicLevel {
        MicLevel::default()
    }
    /// The voice's Opus bitrate from the next frame on, without a restart
    /// of the capture.
    fn set_bitrate(&mut self, _bitrate: u32) {}
    /// Who decides when the open microphone sends: `None`, the voice gate;
    /// `Some(down)`, the talk key. With the key, every frame goes from the
    /// press to a short tail after a real release, the quiet ones too.
    fn set_talk(&mut self, _key: Option<bool>) {}
    /// Switches the audio device to the chosen input and output UIDs;
    /// `None` follows the system default.
    fn choose(&mut self, _input: Option<&str>, _output: Option<&str>) {}
    /// Outputs on this backend that route only with the system's own
    /// microphone, so picking one clears any chosen input.
    fn outputs_without_input(&self) -> &'static [&'static str] {
        &[]
    }
    /// Reports any audio device list, switch, or failure events since the
    /// last call.
    fn events(&mut self, _report: &mut dyn FnMut(AudioEvent)) {}
    /// Whether the output chosen carries the microphone too, so no input
    /// is listed apart.
    fn output_carries_mic(&self) -> bool {
        false
    }
    /// Plays `cue` over the voice, deafened too: the front end decides what
    /// plays.
    fn cue(&mut self, _cue: Cue) {}
    /// Marks a capture boundary (uplink change): nothing captured before it
    /// may go out after it, not queued packets, half frames, a gate's
    /// pre-roll, or encoder and denoiser history.
    fn reset_capture(&mut self) {}
    /// Closes the audio duplex device when no call is online or has just
    /// dropped.
    fn close_device(&mut self) {}
    /// Refreshes available device lists without opening a duplex device.
    fn refresh_devices(&mut self) {}
    /// Starts the talk key's listener, which reports to `sink` from any
    /// thread. The default sees no keys at all.
    fn listen(&mut self, mut sink: KeySink) -> Result<Box<dyn TalkKeys>, Busy> {
        sink(Report::Access(Access::Unsupported));
        Ok(Box::new(NoKeys))
    }
}

/// Takes a talk key listener's reports; it never blocks.
pub type KeySink = Box<dyn FnMut(Report) + Send>;

/// What the loop tells the talk key's listener. Dropping it stops it.
pub trait TalkKeys: Send {
    fn bind(&self, trigger: Option<Trigger>);
    fn capture(&self, request: Option<u64>);
    fn request_access(&self);
}

impl TalkKeys for Listener {
    fn bind(&self, trigger: Option<Trigger>) {
        Listener::bind(self, trigger);
    }

    fn capture(&self, request: Option<u64>) {
        Listener::capture(self, request);
    }

    fn request_access(&self) {
        Listener::request_access(self);
    }
}

struct NoKeys;

impl TalkKeys for NoKeys {
    fn bind(&self, _: Option<Trigger>) {}
    fn capture(&self, _: Option<u64>) {}
    fn request_access(&self) {}
}

/// Media that plays nothing and records nothing.
impl Media for () {}

/// What the loop takes from the front end, in the order it was sent.
enum Request {
    Act(Action),
    Say {
        server: ServerKey,
        channel: ChannelId,
        text: String,
        kept: oneshot::Sender<Sent>,
    },
    Attach {
        server: ServerKey,
        channel: ChannelId,
        name: String,
        source: Source,
        kept: oneshot::Sender<Sent>,
    },
    Cue(Cue),
}

/// Plays cues on the client's media from any thread; it never blocks. A
/// cue asked after the client stopped plays nowhere.
#[derive(Clone)]
pub struct Chime(mpsc::UnboundedSender<Request>);

impl Chime {
    pub fn play(&self, cue: Cue) {
        let _ = self.0.send(Request::Cue(cue));
    }
}

pub struct Client {
    actions: mpsc::UnboundedSender<Request>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
    store: Option<thread::JoinHandle<()>>,
    _lock: std::fs::File,
    _network: Option<howl_audio::NetworkWatch>,
}

impl Client {
    /// Starts the client's thread with `media` for the voice and `video` to
    /// share and watch with. `dir` holds the identity, the store and the
    /// images, and is made when missing. `sink` runs on the client's thread
    /// and must return at once, as the same thread carries the voice. After
    /// each step it gets the blocks whose value changed: the servers and
    /// the settings at the start, and a server's chat once it has a room
    /// and again, as `None`, once it has none.
    pub fn start(
        dir: &Path,
        media: Box<dyn Media>,
        video: Arc<dyn Video>,
        sink: impl Fn(Vec<Update>) + Send + 'static,
    ) -> io::Result<Self> {
        let me = identity(dir)?;
        let lock = std::fs::File::create(dir.join(LOCK_FILE))?;
        lock.try_lock().map_err(|_| {
            io::Error::new(
                io::ErrorKind::ResourceBusy,
                format!("another Howl client uses {}", dir.display()),
            )
        })?;
        let store = Store::open(&dir.join(STORE_FILE))?;
        let kept = store.load().map_err(io::Error::other)?;
        let cache = Cache::open(&dir.join(IMAGES_DIR))?;
        let mut model = Model::new(UserId(*me.public()), kept, cache);
        model.set_output_carries_mic(media.output_carries_mic());
        model.set_outputs_without_input(media.outputs_without_input());
        let (to_store, batches) = std::sync::mpsc::channel::<Vec<Write>>();
        let store = thread::Builder::new()
            .name("howl-store".into())
            .spawn(move || run_store(store, batches, STORE_RETRY, STORE_SHUTDOWN_WAIT))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (actions, rx) = mpsc::unbounded_channel();
        let network = {
            let actions = actions.clone();
            howl_audio::watch_network(move || {
                let _ = actions.send(Request::Act(Action::NetworkChanged));
            })
        };
        let (stop, stopped) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("howl-client".into())
            .spawn(move || {
                let parts = Parts { me, media, video };
                runtime.block_on(run(model, parts, rx, stopped, to_store, sink));
                // A link may still be resolving its address on a blocking
                // thread, which nothing can cancel.
                runtime.shutdown_background();
            })?;
        Ok(Self {
            actions,
            stop: Some(stop),
            thread: Some(thread),
            store: Some(store),
            _lock: lock,
            _network: network,
        })
    }

    /// Never blocks; any thread may call it.
    pub fn act(&self, action: Action) {
        let _ = self.actions.send(Request::Act(action));
    }

    /// Sends a chat message to `channel` on `server`. Each one is a
    /// message of its own, so the text may repeat. Only the core knows
    /// whether this user is still in that channel when it reads the
    /// message, so it answers, once it has: `Ok` if it kept the message,
    /// to send or as failed, else why not. The text goes as `chat_text`
    /// makes it. Never blocks.
    pub fn say(
        &self,
        server: ServerKey,
        channel: ChannelId,
        text: String,
    ) -> impl Future<Output = Sent> + Send + use<> {
        let (kept, answer) = oneshot::channel();
        let _ = self.actions.send(Request::Say {
            server,
            channel,
            text,
            kept,
        });
        async move { answer.await.unwrap_or(Err(NotSent::NotHere)) }
    }

    /// Sends a file the user chose, as its name and its bytes or path, as
    /// a chat message of its own to `channel` on `server`: a picture if the
    /// core can make one of it, a JPEG, PNG, WebP or GIF of at most
    /// `MAX_PIXELS`, else a file. The answer comes once the core has made
    /// the picture or named the file by its hash, about 0.1 s for a phone
    /// photo and up to a second for a whole chat file. Never blocks.
    pub fn attach(
        &self,
        server: ServerKey,
        channel: ChannelId,
        name: String,
        source: Source,
    ) -> impl Future<Output = Sent> + Send + use<> {
        let (kept, answer) = oneshot::channel();
        let _ = self.actions.send(Request::Attach {
            server,
            channel,
            name,
            source,
            kept,
        });
        async move { answer.await.unwrap_or(Err(NotSent::NotHere)) }
    }

    /// Plays cues from where the front end watches the state.
    pub fn chime(&self) -> Chime {
        Chime(self.actions.clone())
    }
}

/// Ends every link, each online one after its `Bye`, closes the mic and
/// the sound, and waits for the threads, so the sink is not called after
/// this returns. Actions still queued are kept but not carried out. A
/// server that does not close a link after its `Bye` delays the return by
/// `BYE_WAIT`, 1 s, and a store that another process holds locked by
/// SQLite's wait, 5 s.
impl Drop for Client {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // The core's end dropped the store's sender: it writes what is
        // left, so the next start finds every change it could save.
        if let Some(store) = self.store.take() {
            let _ = store.join();
        }
    }
}

/// Keeps writing queued batches, retrying transient SQLite lock/busy errors
/// without dropping pending settings or state. On disconnect, tries one last
/// flush bounded by `shutdown_wait` and exits so client teardown stays bounded.
fn run_store(
    mut store: Store,
    batches: std::sync::mpsc::Receiver<Vec<Write>>,
    retry: Duration,
    shutdown_wait: Duration,
) {
    use std::sync::mpsc::RecvTimeoutError;

    let _ = store.set_busy_timeout(retry);
    let mut pending: Vec<Vec<Write>> = Vec::new();
    let mut deferred = false;
    loop {
        if pending.is_empty() {
            let Ok(first) = batches.recv() else {
                break;
            };
            pending.push(first);
            pending.extend(batches.try_iter());
        } else {
            match batches.recv_timeout(retry) {
                Ok(first) => {
                    pending.push(first);
                    pending.extend(batches.try_iter());
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    let _ = store.set_busy_timeout(shutdown_wait);
                    pending = store.save_or_defer(pending);
                    if !pending.is_empty() {
                        let count: usize = pending.iter().map(Vec::len).sum();
                        eprintln!(
                            "howl: {count} changes were not saved before exit: the store is busy"
                        );
                    }
                    break;
                }
            }
        }
        pending = store.save_or_defer(pending);
        if pending.is_empty() {
            deferred = false;
        } else if !deferred {
            let count: usize = pending.iter().map(Vec::len).sum();
            eprintln!("howl: {count} changes wait for the store");
            deferred = true;
        }
    }
}

/// The key that is this user on every server. Only its owner may read it,
/// nor the store beside it.
pub(crate) fn identity(dir: &Path) -> io::Result<Keypair> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(IDENTITY_FILE);
    let me = load_or_create_keypair(&path)?;
    keep_private(dir, &path)?;
    Ok(me)
}

/// The devices and identity the loop runs with.
struct Parts {
    me: Keypair,
    media: Box<dyn Media>,
    video: Arc<dyn Video>,
}

async fn run(
    mut model: Model,
    parts: Parts,
    mut actions: mpsc::UnboundedReceiver<Request>,
    mut stop: oneshot::Receiver<()>,
    to_store: std::sync::mpsc::Sender<Vec<Write>>,
    sink: impl Fn(Vec<Update>),
) {
    let Parts {
        me,
        mut media,
        video,
    } = parts;
    let (events, mut from_links) = mpsc::unbounded_channel();
    let (made_tx, mut made_rx) = mpsc::unbounded_channel::<(u64, Result<Made, ImageError>)>();
    let (probed_tx, mut probed_rx) = mpsc::unbounded_channel::<(u64, Result<ServerKey, Failure>)>();
    let dir = model.images_dir().to_owned();
    let (files, jobs) = mpsc::unbounded_channel();
    let (done_tx, mut files_done) = mpsc::unbounded_channel::<FileDone>();
    tokio::spawn(cache::run(dir.clone(), jobs, move |done| {
        let _ = done_tx.send(done);
    }));
    let mut links: HashMap<ServerKey, Handle> = HashMap::new();
    // Unbounded, so a listener's `Up` is never dropped.
    let (key_sink, mut keys) = mpsc::unbounded_channel();
    let mut listener: Option<Box<dyn TalkKeys>> = None;
    // Each server's blob links, opened on the first transfer of a session,
    // and what opened that session.
    let mut blobs: HashMap<ServerKey, Blobs> = HashMap::new();
    let mut dials: HashMap<ServerKey, (u64, Dial)> = HashMap::new();
    // The answers to chat pictures and files, by job.
    let mut answers: HashMap<u64, oneshot::Sender<Sent>> = HashMap::new();
    let mut collect = interval(COLLECT_INTERVAL);
    // After a stall, a collect or two take every waiting packet, not one
    // collect per missed tick.
    collect.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut sending_to = None;
    // The share goal the video was last told of, and the captures the
    // system ended, each with the goal the device held it for.
    let mut held = None;
    let (stopped_tx, mut stopped_rx) = mpsc::unbounded_channel::<(ShareSource, ShareProblem)>();
    loop {
        // What the media captured so far was said to people the user is
        // leaving, so reset the capture boundary before sending to the new
        // uplink (dropping queued packets, half frames, gate pre-roll, and
        // encoder/denoiser history).
        let uplink = model.uplink();
        if uplink != sending_to {
            media.reset_capture();
            sending_to = uplink;
        }
        if model.share_goal() != held.as_ref() {
            held = model.share_goal().cloned();
            let (stopped, source) = (stopped_tx.clone(), held.clone());
            let stopped = Box::new(move |problem| {
                if let Some(source) = source {
                    let _ = stopped.send((source, problem));
                }
            });
            video.hold(held.as_ref(), stopped);
        }
        for out in model.take_out() {
            match out {
                Out::Dial {
                    server,
                    link,
                    addr,
                    name,
                    avatar,
                    invite,
                } => {
                    let dial = Dial {
                        addr,
                        me: me.clone(),
                        server: server.0,
                        name,
                        avatar,
                        invite,
                    };
                    let handle =
                        Handle::spawn(dial.clone(), server, link, events.clone(), video.clone());
                    links.insert(server, handle);
                    blobs.remove(&server);
                    dials.insert(server, (link, dial));
                }
                Out::Probe { request, addr } => {
                    let probed = probed_tx.clone();
                    tokio::spawn(async move {
                        let _ = probed.send((request, probe(&addr).await));
                    });
                }
                Out::Hang(server) => {
                    links.remove(&server);
                    blobs.remove(&server);
                    dials.remove(&server);
                }
                Out::Bye(server) => {
                    // The task ends by itself, while a new link may start.
                    if let Some(link) = links.remove(&server) {
                        link.bye();
                    }
                    blobs.remove(&server);
                    dials.remove(&server);
                }
                Out::Send(server, msg) => {
                    if let Some(link) = links.get(&server) {
                        link.send(msg);
                    }
                }
                Out::Put(server, hash) | Out::Get(server, hash, _) => {
                    let Some((link, dial)) = dials.get(&server) else {
                        continue;
                    };
                    let blob = blobs.entry(server).or_insert_with(|| {
                        let (events, link) = (events.clone(), *link);
                        let tell = move |event| {
                            let event = FromLink::Event(Box::new(LinkEvent::Blob(event)));
                            let _ = events.send((server, link, event));
                        };
                        Blobs::spawn(dial.clone(), dir.clone(), tell)
                    });
                    match out {
                        Out::Get(_, _, purpose) => blob.get(hash, purpose),
                        _ => blob.put(hash),
                    }
                }
                Out::Make { job, shape, source } => {
                    let (made_tx, dir) = (made_tx.clone(), dir.clone());
                    tokio::spawn(async move {
                        let done = spawn_blocking(move || make(shape, source, &dir)).await;
                        let made = done.unwrap_or(Err(ImageError::Unreadable));
                        let _ = made_tx.send((job, made));
                    });
                }
                Out::Files(job) => {
                    let _ = files.send(job);
                }
                Out::Mic(open) => media.set_mic(open),
                Out::Sound(on) => media.set_sound(on),
                Out::Gain { speaker, gain } => media.set_gain(speaker, gain),
                Out::Forget(speaker) => media.forget(speaker),
                Out::Denoise(on) => media.set_denoise(on),
                Out::Threshold(threshold) => media.set_threshold(threshold),
                Out::Meter(on) => media.set_metering(on),
                Out::Bitrate(bitrate) => media.set_bitrate(bitrate),
                Out::Devices { input, output } => {
                    media.choose(input.as_deref(), output.as_deref());
                }
                Out::CloseDevice => media.close_device(),
                Out::RefreshAudio => media.refresh_devices(),
                Out::Talk(key) => media.set_talk(key),
                Out::Listen(on) => {
                    // The old one goes first: one runs in a process.
                    listener = None;
                    if on {
                        let sink = key_sink.clone();
                        let sink = Box::new(move |report| {
                            let _ = sink.send(report);
                        });
                        match media.listen(sink) {
                            Ok(started) => listener = Some(started),
                            Err(Busy) => model.key_busy(),
                        }
                    }
                }
                Out::Bind(key) => {
                    if let Some(listener) = &listener {
                        listener.bind(key);
                    }
                }
                Out::Capture(request) => {
                    if let Some(listener) = &listener {
                        listener.capture(request);
                    }
                }
                Out::AskKeyAccess => {
                    if let Some(listener) = &listener {
                        listener.request_access();
                    }
                }
                Out::Plane(server, cmd) => {
                    if let Some(link) = links.get(&server) {
                        link.plane(cmd);
                    }
                }
            }
        }
        media.events(&mut |event| model.on_audio(event));
        let writes = model.take_writes();
        if !writes.is_empty() {
            let _ = to_store.send(writes);
        }
        let updates = model.updates();
        if !updates.is_empty() {
            sink(updates);
        }
        let deadline = model.deadline();
        tokio::select! {
            // First, so a stop never waits behind a queue.
            biased;
            _ = &mut stop => break,
            request = actions.recv() => match request {
                Some(request) => take(&mut model, &mut *media, request, &mut answers),
                None => break,
            },
            Some(report) = keys.recv() => model.on_key(report),
            Some((job, made)) = made_rx.recv() => {
                let answer = model.made(job, made);
                if let (Some(kept), Some(answer)) = (answers.remove(&job), answer) {
                    let _ = kept.send(answer);
                }
            }
            Some(done) = files_done.recv() => model.on_file(done, Instant::now()),
            Some((request, found)) = probed_rx.recv() => model.probed(request, found),
            Some((source, problem)) = stopped_rx.recv() => {
                model.hold_stopped(&source, problem, Instant::now());
            }
            Some((server, link, from)) = from_links.recv() => match from {
                FromLink::Event(event) => model.on_link(server, link, *event, Instant::now()),
                FromLink::Voice { speaker, frame, packet } => {
                    if let Some(speaker) = model.speaker(server, link, speaker) {
                        media.deliver(speaker, frame, &packet);
                    }
                }
                FromLink::Sound(heard) => {
                    if let Some(speaker) = model.share_speaker(server, link) {
                        media.deliver_share(speaker, heard.frame, &heard.packet, heard.picture);
                    }
                }
            },
            _ = collect.tick() => {
                let uplink = sending_to.and_then(|key| links.get(&key));
                media.collect(&mut |frame, packet| {
                    if let Some(link) = uplink {
                        link.voice(frame, packet);
                    }
                });
                media.speaking(&mut |speaker, on| model.speaking(speaker, on));
                if model.metering() {
                    model.on_level(media.level());
                }
            }
            () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                model.on_time(Instant::now());
            }
        }
    }
    // The user quit: each server ends their share for good. A link that
    // cannot say so within `BYE_WAIT` ends as one that dropped.
    let byes: Vec<_> = (model.online())
        .filter_map(|server| links.remove(&server))
        .map(Handle::bye)
        .collect();
    let deadline = Instant::now() + BYE_WAIT;
    for bye in byes {
        let _ = timeout_at(deadline, bye).await;
    }
    // Kept for the next start, but no link carries them out and no sink
    // hears of them.
    while let Ok(request) = actions.try_recv() {
        take(&mut model, &mut *media, request, &mut answers);
    }
    let _ = to_store.send(model.take_writes());
    // A held capture, such as Android's screen recording, would outlive
    // the client.
    if held.is_some() {
        video.hold(None, Box::new(|_| {}));
    }
    drop(listener);
    media.set_mic(false);
    media.set_sound(false);
    media.close_device();
}

fn take(
    model: &mut Model,
    media: &mut dyn Media,
    request: Request,
    answers: &mut HashMap<u64, oneshot::Sender<Sent>>,
) {
    match request {
        Request::Cue(cue) => media.cue(cue),
        Request::Act(action) => model.act(action),
        Request::Say {
            server,
            channel,
            text,
            kept,
        } => {
            let _ = kept.send(model.say(server, channel, &text));
        }
        Request::Attach {
            server,
            channel,
            name,
            source,
            kept,
        } => match model.attach(server, channel, name, source) {
            Answer::Now(sent) => {
                let _ = kept.send(sent);
            }
            Answer::Later(job) => {
                answers.insert(job, kept);
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::task::yield_now;
    use tokio::time::advance;

    use super::*;

    /// Media that notes when the loop collects.
    #[derive(Clone, Default)]
    struct Polls(Arc<Mutex<Vec<Instant>>>);

    impl Media for Polls {
        fn collect(&mut self, _: &mut dyn FnMut(u32, &[u8])) {
            self.0.lock().unwrap().push(Instant::now());
        }
    }

    /// Media that passes on each cue it is asked to play.
    struct Cues(std::sync::mpsc::Sender<Cue>);

    impl Media for Cues {
        fn cue(&mut self, cue: Cue) {
            let _ = self.0.send(cue);
        }
    }

    /// A chime from another thread plays on the client's media, in order,
    /// and one rung after the client stopped neither blocks nor fails.
    #[test]
    fn a_chime_plays_on_the_media_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, played) = std::sync::mpsc::channel();
        let client = Client::start(dir.path(), Box::new(Cues(tx)), Arc::new(()), |_| {}).unwrap();
        let chime = client.chime();
        std::thread::spawn(move || {
            chime.play(Cue::Mute);
            chime.play(Cue::Unmute);
        })
        .join()
        .unwrap();
        let next = || played.recv_timeout(Duration::from_secs(2));
        assert_eq!((next(), next()), (Ok(Cue::Mute), Ok(Cue::Unmute)));
        let chime = client.chime();
        drop(client);
        chime.play(Cue::Join);
    }

    /// The media cannot wake the loop, so the loop polls it every
    /// COLLECT_INTERVAL. After a stall it polls once, not once for every
    /// poll it missed.
    #[tokio::test(start_paused = true)]
    async fn the_media_is_polled_every_10_ms_and_not_in_a_burst_after_a_stall() {
        async fn run_for(ms: u32) {
            for _ in 0..ms {
                advance(Duration::from_millis(1)).await;
                for _ in 0..3 {
                    yield_now().await;
                }
            }
        }
        let every =
            |from: Instant, polls: u32| (0..polls).map(move |k| from + k * COLLECT_INTERVAL);
        let polls = Polls::default();
        let (_actions, rx) = mpsc::unbounded_channel();
        let me = Keypair::generate();
        let kept = Store::open(":memory:".as_ref()).unwrap().load().unwrap();
        let model = Model::new(UserId(*me.public()), kept, Cache::empty("/".into()));
        let (to_store, _batches) = std::sync::mpsc::channel();
        let (_stop, stopped) = oneshot::channel();
        let parts = Parts {
            me,
            media: Box::new(polls.clone()),
            video: Arc::new(()),
        };
        tokio::spawn(run(model, parts, rx, stopped, to_store, |_| {}));
        yield_now().await;
        let start = Instant::now();
        run_for(100).await;
        let on_time: Vec<_> = every(start, 11).collect();
        assert_eq!(*polls.0.lock().unwrap(), on_time);

        advance(12 * COLLECT_INTERVAL).await;
        yield_now().await;
        let late = Instant::now();
        run_for(30).await;
        let after: Vec<_> = on_time.into_iter().chain(every(late, 4)).collect();
        assert_eq!(*polls.0.lock().unwrap(), after);
    }

    #[test]
    fn locked_store_retains_and_retries_pending_settings_while_running() {
        use rusqlite::Connection;

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(STORE_FILE);
        let store = Store::open(&db_path).unwrap();

        let lock = Connection::open(&db_path).unwrap();
        lock.execute_batch("BEGIN EXCLUSIVE").unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            run_store(
                store,
                rx,
                Duration::from_millis(20),
                Duration::from_millis(50),
            )
        });

        let prefs = crate::store::Prefs {
            name: "Ann".into(),
            mic: crate::store::Mic::Muted,
            ..crate::store::Prefs::default()
        };
        tx.send(vec![Write::Settings(prefs)]).unwrap();
        // Give the store thread time to attempt and defer on the locked db.
        thread::sleep(Duration::from_millis(80));
        lock.execute_batch("ROLLBACK").unwrap();

        // Verify the store thread flushes while the sender is still live.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let kept = Store::open(&db_path).unwrap().load().unwrap();
            if kept.prefs.name == "Ann" && kept.prefs.mic == crate::store::Mic::Muted {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "settings did not flush while client store thread remained running"
            );
            thread::sleep(Duration::from_millis(15));
        }
        drop(tx);
        handle.join().unwrap();
    }

    #[test]
    fn locked_store_exits_within_shutdown_bound() {
        use rusqlite::Connection;

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(STORE_FILE);
        let store = Store::open(&db_path).unwrap();

        let lock = Connection::open(&db_path).unwrap();
        lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            run_store(
                store,
                rx,
                Duration::from_millis(20),
                Duration::from_millis(80),
            )
        });
        tx.send(vec![Write::Settings(crate::store::Prefs {
            name: "Locked".into(),
            ..crate::store::Prefs::default()
        })])
        .unwrap();
        thread::sleep(Duration::from_millis(60));
        let started_drop = std::time::Instant::now();
        drop(tx);
        handle.join().unwrap();
        assert!(
            started_drop.elapsed() < Duration::from_secs(1),
            "store thread exit exceeded bounded shutdown wait: {:?}",
            started_drop.elapsed()
        );
    }
}
