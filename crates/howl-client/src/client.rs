//! The client: one thread whose loop owns the model, every server's link
//! handles and the media. Actions come in on a channel and whole blocks of
//! state go out to the sink. Images are made, and files written, checked
//! and deleted, on blocking threads, as the loop carries the voice.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use howl_audio::Choice;
use howl_audio::trigger::{Access, Bindings, Busy, Listener, Report};
use howl_proto::{Invoke, Keypair, Sticker, UserId, load_or_create_keypair, log, replace_keypair};
use tokio::sync::{mpsc, oneshot};
use tokio::task::spawn_blocking;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval, sleep_until, timeout_at};

use crate::blobs::Blobs;
use crate::cache::{self, Cache, FileDone, IMAGES_DIR};
use crate::identity::{IdentityError, Imported, Opened, passphrase_bytes, passphrase_fits};
use crate::link::{BYE_WAIT, Dial, FromLink, Handle, probe};
use crate::model::{Answer, LinkEvent, Model, Out};
use crate::platform::keep_private;
use crate::prepare::{Made, make};
use crate::store::{STORE_FILE, Store, Write};
use crate::survive::survive;
use crate::video::Video;
use crate::view::{
    Action, Added, AudioEvent, ChannelId, Cue, Draft, Failure, ImageError, MicLevel, NewSticker,
    NotAdded, NotSent, Sent, ServerKey, ShareProblem, ShareSource, Source, Threshold, Update,
};

/// The media encodes one packet per 20 ms frame but cannot wake the loop,
/// so the loop polls it, 100 times a second unless it is idle. A packet
/// waits for the next poll, which is due at most 10 ms later; a busy loop
/// adds to that.
const COLLECT_INTERVAL: Duration = Duration::from_millis(10);
/// The poll while the media is idle: only the device lists it was asked to
/// refresh wait for it.
const IDLE_INTERVAL: Duration = Duration::from_millis(250);
pub const IDENTITY_FILE: &str = "identity.key";
/// Held locked while a client runs, so a second client on the same
/// directory fails at its start instead of overwriting the first's state.
const LOCK_FILE: &str = "howl.lock";
/// How soon the store thread first tries again to save what the store,
/// locked or on a full disk, did not take.
const STORE_RETRY: Duration = Duration::from_millis(200);
/// The longest it waits between two tries: each writes all that waits,
/// which grows for as long as the disk stays full.
const STORE_RETRY_MAX: Duration = Duration::from_secs(5);
/// How long the last try, as the client goes, waits for a store that another
/// process holds locked.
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
    /// Whether no device runs, opens or waits to close, so nothing is
    /// played or captured until the next `choose`.
    fn idle(&self) -> bool {
        false
    }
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
    /// The speaker's voice stops here now: the media drops what it holds
    /// to play of it and keeps its gain. Their next packet plays as their
    /// first.
    fn hush(&mut self, _speaker: u32) {}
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
    /// 试音: while on, the output plays the microphone as it would go out,
    /// muted too, and sends nothing more.
    fn set_loopback(&mut self, _on: bool) {}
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
    /// Switches the audio device to `choice`.
    fn choose(&mut self, _choice: &Choice) {}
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
    /// Marks a capture boundary (another audience): nothing captured before it
    /// may go out after it, not queued packets, half frames, a gate's
    /// pre-roll, or encoder and denoiser history.
    fn reset_capture(&mut self) {}
    /// Closes the audio duplex device when no call is online or has just
    /// dropped, and no meter reads the microphone.
    fn close_device(&mut self) {}
    /// Refreshes available device lists without opening a duplex device.
    fn refresh_devices(&mut self) {}
    /// Starts the hotkeys' listener, which reports to `sink` from any
    /// thread. The default sees no keys at all.
    fn listen(&mut self, mut sink: KeySink) -> Result<Box<dyn TalkKeys>, Busy> {
        sink(Report::Access(Access::Unsupported));
        Ok(Box::new(NoKeys))
    }
}

/// Takes a hotkey listener's reports; it never blocks.
pub type KeySink = Box<dyn FnMut(Report) + Send>;

/// What the loop tells the hotkeys' listener. Dropping it stops it.
pub trait TalkKeys: Send {
    fn bind(&self, bindings: Bindings);
    fn capture(&self, request: Option<u64>);
    fn request_access(&self);
}

impl TalkKeys for Listener {
    fn bind(&self, bindings: Bindings) {
        Listener::bind(self, bindings);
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
    fn bind(&self, _: Bindings) {}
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
        picked: Option<Invoke>,
        reply: Option<u64>,
        kept: oneshot::Sender<Sent>,
    },
    Attach {
        server: ServerKey,
        channel: ChannelId,
        name: String,
        source: Source,
        reply: Option<u64>,
        kept: oneshot::Sender<Sent>,
    },
    SaySticker {
        server: ServerKey,
        channel: ChannelId,
        sticker: Sticker,
        reply: Option<u64>,
        kept: oneshot::Sender<Sent>,
    },
    AddSticker {
        to: Option<ServerKey>,
        new: NewSticker,
        added: oneshot::Sender<Added>,
    },
    Draft {
        server: ServerKey,
        channel: ChannelId,
        draft: Option<Draft>,
    },
    Resend {
        id: i64,
        kept: oneshot::Sender<Sent>,
    },
    Cue(Cue),
    ExportIdentity {
        passphrase: Vec<u8>,
        sealed: oneshot::Sender<Vec<u8>>,
    },
    OpenIdentity {
        file: Vec<u8>,
        passphrase: Vec<u8>,
        opened: oneshot::Sender<Result<Opened, IdentityError>>,
    },
    UseIdentity {
        opened: Opened,
        done: oneshot::Sender<Result<Imported, IdentityError>>,
    },
}

/// Who waits for each job.
#[derive(Default)]
struct Answers {
    sent: HashMap<u64, oneshot::Sender<Sent>>,
    added: HashMap<u64, oneshot::Sender<Added>>,
}

impl Answers {
    fn sent(&mut self, job: u64, sent: Sent) {
        self.sent.remove(&job).map(|kept| kept.send(sent));
    }

    fn added(&mut self, job: u64, added: Added) {
        self.added.remove(&job).map(|waits| waits.send(added));
    }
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
    /// and again, as `None`, once it has none. A `sink` dropped before the
    /// client is tells that the client's thread died, or ended because the
    /// store's did: nothing it is asked from then on is done.
    pub fn start(
        dir: &Path,
        media: Box<dyn Media>,
        video: Arc<dyn Video>,
        sink: impl Fn(Vec<Update>) + Send + 'static,
    ) -> io::Result<Self> {
        let me = identity(dir)?;
        let user = UserId(*me.public());
        let lock = std::fs::File::create(dir.join(LOCK_FILE))?;
        lock.try_lock().map_err(|_| {
            io::Error::new(
                io::ErrorKind::ResourceBusy,
                format!("another Howl client uses {}", dir.display()),
            )
        })?;
        let store = Store::open(&dir.join(STORE_FILE), user)?;
        let kept = store.load(user).map_err(io::Error::other)?;
        let cache = Cache::open(&dir.join(IMAGES_DIR))?;
        let mut model = Model::new(user, kept, cache);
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
        let key = dir.join(IDENTITY_FILE);
        let thread = thread::Builder::new()
            .name("howl-client".into())
            .spawn(move || {
                let parts = Parts {
                    me,
                    key,
                    media,
                    video,
                };
                let video = parts.video.clone();
                let ended = survive(run(model, parts, rx, stopped, to_store, sink));
                if runtime.block_on(ended).is_none() {
                    // As at the end of `run`, which the panic skipped.
                    video.hold(None, Box::new(|_| {}));
                }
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
    /// whether that channel takes it when it reads the message, as
    /// `Model::say` tells, so it answers, once it has: `Ok` if it kept
    /// the message, to send or as failed, else why not. The text goes as
    /// `chat_text` makes it, and a bot command in it to `picked`, the bot
    /// the user picked it from, as `chat::command` tells. With `reply` it
    /// replies to the message of that `Message::seq` in the channel, where
    /// `Room::replies` holds. The draft kept for the channel is this
    /// message, so it goes as the core keeps the message. Never blocks.
    pub fn say(
        &self,
        server: ServerKey,
        channel: ChannelId,
        text: String,
        picked: Option<Invoke>,
        reply: Option<u64>,
    ) -> impl Future<Output = Sent> + Send + use<> {
        let (kept, answer) = oneshot::channel();
        let _ = self.actions.send(Request::Say {
            server,
            channel,
            text,
            picked,
            reply,
            kept,
        });
        async move { answer.await.unwrap_or(Err(NotSent::NotHere)) }
    }

    /// Keeps what the user typed in `channel` on `server` and has not sent
    /// for the next start, which tells it by `Update::Drafts`; `None` for
    /// nothing. It goes to the disk shortly after the last change, or at
    /// once as the app goes to the background or the client ends. Never
    /// blocks.
    pub fn set_draft(&self, server: ServerKey, channel: ChannelId, draft: Option<Draft>) {
        let _ = self.actions.send(Request::Draft {
            server,
            channel,
            draft,
        });
    }

    /// Sends a file the user chose, as its name and its bytes or path, as
    /// a chat message of its own to `channel` on `server`: a picture if the
    /// core can make one of it, a JPEG, PNG, WebP or GIF of at most
    /// `MAX_PIXELS`, else a file. Such an image that makes no picture and
    /// holds metadata, as a larger photo, does not go: its file would tell
    /// where it was taken. The answer comes once the core has made
    /// the picture or named the file by its hash, about 0.1 s for a phone
    /// photo and up to a second for a whole chat file. With `reply` it
    /// replies as `say` does. Never blocks.
    pub fn attach(
        &self,
        server: ServerKey,
        channel: ChannelId,
        name: String,
        source: Source,
        reply: Option<u64>,
    ) -> impl Future<Output = Sent> + Send + use<> {
        let (kept, answer) = oneshot::channel();
        let _ = self.actions.send(Request::Attach {
            server,
            channel,
            name,
            source,
            reply,
            kept,
        });
        async move { answer.await.unwrap_or(Err(NotSent::NotHere)) }
    }

    /// Sends a sticker of the server's set, of 我的表情 or of a message, as a
    /// chat message of its own to `channel` on `server`, where
    /// `Rights::send_stickers` holds. With `reply` it replies as `say` does.
    /// Never blocks.
    pub fn say_sticker(
        &self,
        server: ServerKey,
        channel: ChannelId,
        sticker: Sticker,
        reply: Option<u64>,
    ) -> impl Future<Output = Sent> + Send + use<> {
        let (kept, answer) = oneshot::channel();
        let _ = self.actions.send(Request::SaySticker {
            server,
            channel,
            sticker,
            reply,
            kept,
        });
        async move { answer.await.unwrap_or(Err(NotSent::NotHere)) }
    }

    /// Adds a sticker to 我的表情, for `to` `None`, else to that server's set
    /// as an admin. One the set has already changes nothing. The answer
    /// comes once the set has it or never will: the core makes the sticker
    /// first, which takes several seconds for a long moving image, and a
    /// server's set has it once the server says so. The server's refusal shows
    /// in `Room::notice` too. Never blocks.
    pub fn add_sticker(
        &self,
        to: Option<ServerKey>,
        new: NewSticker,
    ) -> impl Future<Output = Added> + Send + use<> {
        let (added, answer) = oneshot::channel();
        let _ = (self.actions).send(Request::AddSticker { to, new, added });
        async move { answer.await.unwrap_or(Err(NotAdded::Unavailable)) }
    }

    /// Sends a failed message again, in its channel, if the server is
    /// online and still has that channel; one before wire revision 3 only
    /// while the user is there. The core answers once it has read it: `Ok`,
    /// or why the message stays failed, as for a new one. Never blocks.
    pub fn resend(&self, id: i64) -> impl Future<Output = Sent> + Send + use<> {
        let (kept, answer) = oneshot::channel();
        let _ = self.actions.send(Request::Resend { id, kept });
        async move { answer.await.unwrap_or(Err(NotSent::NotHere)) }
    }

    /// Plays cues from where the front end watches the state.
    pub fn chime(&self) -> Chime {
        Chime(self.actions.clone())
    }

    /// This user's key as an identity file, sealed with `passphrase`. The
    /// seal takes one slow key derivation, about 0.1 s on a desktop and a
    /// few times that on a phone, on a blocking thread. Never blocks.
    pub fn export_identity(
        &self,
        passphrase: &str,
    ) -> impl Future<Output = Result<Vec<u8>, IdentityError>> + Send + use<> {
        let (sealed, answer) = oneshot::channel();
        let fits = passphrase_fits(passphrase);
        if fits {
            let passphrase = passphrase_bytes(passphrase);
            let _ = (self.actions).send(Request::ExportIdentity { passphrase, sealed });
        }
        async move {
            match fits {
                true => answer.await.map_err(|_| IdentityError::Stopped),
                false => Err(IdentityError::TooShort),
            }
        }
    }

    /// Opens identity file `file` with `passphrase`, as `export_identity`
    /// seals it, and says whether it is this user already. Nothing changes
    /// until `use_identity`. Never blocks.
    pub fn open_identity(
        &self,
        file: Vec<u8>,
        passphrase: &str,
    ) -> impl Future<Output = Result<Opened, IdentityError>> + Send + use<> {
        let (opened, answer) = oneshot::channel();
        let passphrase = passphrase_bytes(passphrase);
        let _ = (self.actions).send(Request::OpenIdentity {
            file,
            passphrase,
            opened,
        });
        async move { answer.await.unwrap_or(Err(IdentityError::Stopped)) }
    }

    /// Makes this device the user of `opened`: its key replaces the one
    /// on disk, then every server that was not off connects again as that
    /// user. Another device online as them is signed out. The same user
    /// changes nothing. Never blocks.
    pub fn use_identity(
        &self,
        opened: Opened,
    ) -> impl Future<Output = Result<Imported, IdentityError>> + Send + use<> {
        let (done, answer) = oneshot::channel();
        let _ = (self.actions).send(Request::UseIdentity { opened, done });
        async move { answer.await.unwrap_or(Err(IdentityError::Stopped)) }
    }
}

/// Ends every link, each online one after its `Bye`, closes the mic and
/// the sound, and waits for the threads, so the sink is not called after
/// this returns. Actions still queued are kept but not carried out. Servers
/// that do not close a link after its `Bye` delay the return by `BYE_WAIT`,
/// an audio device that hangs by its worker's `EXIT_WAIT`, and a store that
/// another process holds locked by `STORE_SHUTDOWN_WAIT`.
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

/// Writes the batches as they come. While the store is locked or the disk
/// full, they wait in order: the first try again comes after `retry`, and
/// the wait doubles up to `STORE_RETRY_MAX`. Once the core is gone, one last
/// try waits for a lock at most `shutdown_wait`.
fn run_store(
    mut store: Store,
    batches: std::sync::mpsc::Receiver<Vec<Write>>,
    retry: Duration,
    shutdown_wait: Duration,
) {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Instant;

    let _ = store.set_busy_timeout(retry);
    let mut pending: Vec<Vec<Write>> = Vec::new();
    // While batches wait: when the next try is due, and the wait before it.
    let mut held: Option<(Instant, Duration)> = None;
    loop {
        let next = match held {
            None => batches.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some((due, _)) => batches.recv_timeout(due.saturating_duration_since(Instant::now())),
        };
        let last = matches!(next, Err(RecvTimeoutError::Disconnected));
        if let Ok(batch) = next {
            pending.push(batch);
            pending.extend(batches.try_iter());
        }
        if last {
            let _ = store.set_busy_timeout(shutdown_wait);
        } else if held.is_some_and(|(due, _)| Instant::now() < due) {
            continue;
        }
        pending = store.save_or_defer(pending);
        let count: usize = pending.iter().map(Vec::len).sum();
        if last {
            if count > 0 {
                log(format_args!(
                    "howl: {count} changes were not saved before exit: the store is locked or the disk is full"
                ));
            }
            break;
        }
        if count > 0 && held.is_none() {
            log(format_args!("howl: {count} changes wait for the store"));
        }
        held = (count > 0).then(|| {
            let wait = held.map_or(retry, |(_, wait)| (wait * 2).min(STORE_RETRY_MAX));
            (Instant::now() + wait, wait)
        });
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

/// Puts `pair` in place of `me`, on disk first: a key that could not be
/// written is not used, so the next start is the same user. The write is
/// 32 bytes and two syncs on the loop's thread, which only delays a voice
/// that the reconnect ends anyway.
fn use_identity(
    model: &mut Model,
    me: &mut Keypair,
    key: &Path,
    pair: Keypair,
) -> Result<Imported, IdentityError> {
    if pair.public() == me.public() {
        return Ok(Imported::Same);
    }
    replace_keypair(key, &pair).map_err(|_| IdentityError::NotWritten)?;
    model.set_me(UserId(*pair.public()));
    *me = pair;
    Ok(Imported::Replaced)
}

/// The devices and identity the loop runs with.
struct Parts {
    me: Keypair,
    /// Where `me` is kept.
    key: PathBuf,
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
        mut me,
        key,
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
    let mut answers = Answers::default();
    let mut idle = false;
    let mut collect = polls(COLLECT_INTERVAL);
    let mut sending_to = None;
    let mut repeats = Repeats::default();
    // The share goal the video was last told of, and the captures the
    // system ended, each with the goal the device held it for.
    let mut held = None;
    let (stopped_tx, mut stopped_rx) = mpsc::unbounded_channel::<(ShareSource, ShareProblem)>();
    // What the device encodes, while a share waits to learn it.
    let mut learning = false;
    let (learned_tx, mut learned_rx) = mpsc::unbounded_channel();
    loop {
        // What the media captured so far was said to people the user is
        // leaving, so reset the capture boundary before sending to the new
        // audience (dropping queued packets, half frames, gate pre-roll, and
        // encoder/denoiser history), and drop what its link still queues.
        let audience = model.audience();
        if audience != sending_to {
            media.reset_capture();
            if let Some(link) = sending_to.and_then(|(server, _)| links.get(&server)) {
                link.drop_voice();
            }
            sending_to = audience;
            repeats = Repeats::default();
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
        if model.wants_encodes() && !learning {
            learning = true;
            let (video, learned) = (video.clone(), learned_tx.clone());
            // The first may start an encoder of each codec, some 200 ms,
            // which this task would spend from the voice it collects.
            tokio::spawn(async move {
                let encodes = spawn_blocking(move || video.encodes()).await;
                let _ = learned.send(encodes.unwrap_or_default());
            });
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
                    off,
                    channel,
                    recalled,
                } => {
                    let dial = Dial {
                        addr,
                        me: me.clone(),
                        server: server.0,
                        name,
                        avatar,
                        invite,
                        off,
                        channel,
                        recalled,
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
                        let found = survive(probe(&addr)).await;
                        let found = found.unwrap_or(Err(Failure::Unreachable));
                        let _ = probed.send((request, found));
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
                Out::Check(server) => {
                    if let Some(link) = links.get(&server) {
                        link.check();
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
                Out::Hush(speaker) => media.hush(speaker),
                Out::Denoise(on) => media.set_denoise(on),
                Out::Threshold(threshold) => media.set_threshold(threshold),
                Out::Meter(on) => media.set_metering(on),
                Out::Loopback(on) => media.set_loopback(on),
                Out::Bitrate(bitrate) => media.set_bitrate(bitrate),
                Out::Devices(choice) => media.choose(&choice),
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
                Out::Bind(bindings) => {
                    if let Some(listener) = &listener {
                        listener.bind(bindings);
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
        if media.idle() != idle {
            idle = !idle;
            collect = polls(match idle {
                true => IDLE_INTERVAL,
                false => COLLECT_INTERVAL,
            });
        }
        media.events(&mut |event| model.on_audio(event));
        let writes = model.take_writes();
        // The store's thread died: changes no one keeps would go on without
        // a word.
        if !writes.is_empty() && to_store.send(writes).is_err() {
            break;
        }
        let updates = model.updates();
        if !updates.is_empty() {
            sink(updates);
        }
        for (job, added) in model.take_added() {
            answers.added(job, added);
        }
        let deadline = model.deadline();
        tokio::select! {
            // First, so a stop never waits behind a queue.
            biased;
            _ = &mut stop => break,
            request = actions.recv() => match request {
                Some(request) => {
                    let me = (&mut me, key.as_path());
                    take(&mut model, &mut *media, me, request, &mut answers);
                }
                None => break,
            },
            Some(report) = keys.recv() => model.on_key(report),
            Some((job, made)) = made_rx.recv() => {
                if let Some(sent) = model.made(job, made) {
                    answers.sent(job, sent);
                }
            }
            Some(done) = files_done.recv() => model.on_file(done, Instant::now()),
            Some((request, found)) = probed_rx.recv() => model.probed(request, found),
            Some((source, problem)) = stopped_rx.recv() => {
                model.hold_stopped(&source, problem, Instant::now());
            }
            Some(encodes) = learned_rx.recv() => {
                learning = false;
                model.learned_encodes(encodes, Instant::now());
            }
            Some((server, link, from)) = from_links.recv() => match from {
                FromLink::Event(event) => model.on_link(server, link, *event, Instant::now()),
                FromLink::Voice { seq, speaker, frame, packet } => {
                    if let Some(speaker) = model.voice_in(server, link, seq, speaker) {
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
                let uplink = sending_to.and_then(|(server, _)| links.get(&server));
                let lossy = sending_to.is_some_and(|(server, _)| model.lossy(server));
                media.collect(&mut |frame, packet| {
                    if let Some(link) = uplink {
                        link.voice(frame, packet);
                        if let Some((frame, packet)) = repeats.after(lossy, frame, packet) {
                            link.repeat(frame, packet);
                        }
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
    // The user quit, or the store died: each server ends their
    // share for good. A link that cannot say so within `BYE_WAIT` ends as
    // one that dropped.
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
        take(
            &mut model,
            &mut *media,
            (&mut me, &key),
            request,
            &mut answers,
        );
    }
    model.save_drafts();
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

/// On a link that loses voice, each frame goes again with the one after it.
/// A receiver plays the first that comes and drops the other. It waits no
/// longer than for the FEC the next packet carries, but gets the whole
/// frame, and loses it only if both datagrams are lost. In runs of the
/// jitter buffer at 20 % loss, PLCMOS rose from 3.43 to 3.74 and at 30 %
/// from 3.05 to 3.57, there with 20 ms more delay. The server's budget for a session
/// has held twice its voice since the first release.
#[derive(Default)]
struct Repeats {
    last: Option<(u32, Vec<u8>)>,
}

impl Repeats {
    /// What goes again after `frame`: the frame before it, if that went
    /// out and the link is `lossy`.
    fn after(&mut self, lossy: bool, frame: u32, packet: &[u8]) -> Option<(u32, Vec<u8>)> {
        let this = lossy.then(|| (frame, packet.to_vec()));
        std::mem::replace(&mut self.last, this)
            .filter(|(last, _)| lossy && last.wrapping_add(1) == frame)
    }
}

/// The loop's polls of the media, the first at once.
fn polls(every: Duration) -> Interval {
    let mut polls = interval(every);
    // After a stall, a collect or two take every waiting packet, not one
    // collect per missed tick.
    polls.set_missed_tick_behavior(MissedTickBehavior::Skip);
    polls
}

fn take(
    model: &mut Model,
    media: &mut dyn Media,
    (me, key): (&mut Keypair, &Path),
    request: Request,
    answers: &mut Answers,
) {
    match request {
        Request::ExportIdentity { passphrase, sealed } => {
            let me = me.clone();
            spawn_blocking(move || sealed.send(me.export(&passphrase)));
        }
        Request::OpenIdentity {
            file,
            passphrase,
            opened,
        } => {
            let mine = *me.public();
            spawn_blocking(move || {
                let pair = Keypair::import(&file, &passphrase);
                let pair = pair.map_err(IdentityError::from);
                opened.send(pair.map(|pair| Opened {
                    same: *pair.public() == mine,
                    pair,
                }))
            });
        }
        Request::UseIdentity { opened, done } => {
            let _ = done.send(use_identity(model, me, key, opened.pair));
        }
        Request::Cue(cue) => media.cue(cue),
        Request::Act(action) => model.act(action),
        Request::Say {
            server,
            channel,
            text,
            picked,
            reply,
            kept,
        } => {
            let _ = kept.send(model.say(server, channel, &text, picked, reply));
        }
        Request::SaySticker {
            server,
            channel,
            sticker,
            reply,
            kept,
        } => {
            let _ = kept.send(model.say_sticker(server, channel, sticker, reply));
        }
        Request::AddSticker { to, new, added } => {
            answers.added.insert(model.add_sticker(to, new), added);
        }
        Request::Draft {
            server,
            channel,
            draft,
        } => model.set_draft(server, channel, draft, Instant::now()),
        Request::Resend { id, kept } => {
            let _ = kept.send(model.resend(id));
        }
        Request::Attach {
            server,
            channel,
            name,
            source,
            reply,
            kept,
        } => match model.attach(server, channel, name, source, reply) {
            Answer::Now(sent) => {
                let _ = kept.send(sent);
            }
            Answer::Later(job) => {
                answers.sent.insert(job, kept);
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::{Arc, Mutex};

    use tokio::task::yield_now;
    use tokio::time::advance;

    use super::*;

    const ME: UserId = UserId([1; 32]);

    /// Media that notes when the loop collects, idle as a test says.
    #[derive(Clone, Default)]
    struct Polls {
        at: Arc<Mutex<Vec<Instant>>>,
        idle: Arc<AtomicBool>,
    }

    impl Media for Polls {
        fn collect(&mut self, _: &mut dyn FnMut(u32, &[u8])) {
            self.at.lock().unwrap().push(Instant::now());
        }

        fn idle(&self) -> bool {
            self.idle.load(SeqCst)
        }
    }

    /// On a lossy link, each frame goes again after the next one. A frame
    /// that did not go just before, as at the start of a talk, does not,
    /// nor one from before the link turned lossy.
    #[test]
    fn a_lossy_link_gets_each_frame_twice() {
        let mut repeats = Repeats::default();
        let mut after = |lossy, frame: u32| {
            let again = repeats.after(lossy, frame, &frame.to_be_bytes());
            again.map(|(frame, packet)| {
                assert_eq!(packet, frame.to_be_bytes());
                frame
            })
        };
        assert_eq!(after(false, 1), None);
        assert_eq!(after(false, 2), None);
        assert_eq!(after(true, 3), None);
        assert_eq!(after(true, 4), Some(3));
        assert_eq!(after(true, 5), Some(4));
        assert_eq!(after(true, 9), None, "a new talk");
        assert_eq!(after(true, 10), Some(9));
        assert_eq!(after(false, 11), None);
        assert_eq!(after(true, 12), None);
        assert_eq!(after(true, u32::MAX), None);
        assert_eq!(after(true, 0), Some(u32::MAX), "across a wrap");
    }

    type Batches = std::sync::mpsc::Receiver<Vec<Write>>;

    /// Runs the loop on `polls`, until either sender drops; what it gives
    /// the store comes out of the receiver.
    fn run_on(polls: &Polls) -> (mpsc::UnboundedSender<Request>, oneshot::Sender<()>, Batches) {
        let (actions, rx) = mpsc::unbounded_channel();
        let me = Keypair::generate();
        let user = UserId(*me.public());
        let kept = Store::open(":memory:".as_ref(), user)
            .unwrap()
            .load(user)
            .unwrap();
        let model = Model::new(user, kept, Cache::empty("/".into()));
        let (to_store, batches) = std::sync::mpsc::channel();
        let (stop, stopped) = oneshot::channel();
        let parts = Parts {
            me,
            key: PathBuf::from("/nowhere"),
            media: Box::new(polls.clone()),
            video: Arc::new(()),
        };
        tokio::spawn(run(model, parts, rx, stopped, to_store, |_| {}));
        (actions, stop, batches)
    }

    async fn run_for(ms: u32) {
        for _ in 0..ms {
            advance(Duration::from_millis(1)).await;
            for _ in 0..3 {
                yield_now().await;
            }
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
        let every =
            |from: Instant, polls: u32| (0..polls).map(move |k| from + k * COLLECT_INTERVAL);
        let polls = Polls::default();
        let _running = run_on(&polls);
        yield_now().await;
        let start = Instant::now();
        run_for(100).await;
        let on_time: Vec<_> = every(start, 11).collect();
        assert_eq!(*polls.at.lock().unwrap(), on_time);

        advance(12 * COLLECT_INTERVAL).await;
        yield_now().await;
        let late = Instant::now();
        run_for(30).await;
        let after: Vec<_> = on_time.into_iter().chain(every(late, 4)).collect();
        assert_eq!(*polls.at.lock().unwrap(), after);
    }

    /// Without a device there is no voice to carry, so the process mostly
    /// sleeps. The change that ends it brings the full pace at once.
    #[tokio::test(start_paused = true)]
    async fn idle_media_is_polled_4_times_a_second_until_a_device_opens() {
        let polls = Polls::default();
        polls.idle.store(true, SeqCst);
        let (actions, _stop, _batches) = run_on(&polls);
        run_for(1).await;
        polls.at.lock().unwrap().clear();
        run_for(1000).await;
        assert_eq!(polls.at.lock().unwrap().len(), 4);

        polls.at.lock().unwrap().clear();
        polls.idle.store(false, SeqCst);
        let _ = actions.send(Request::Act(Action::Meter(true)));
        run_for(100).await;
        assert_eq!(polls.at.lock().unwrap().len(), 100 / 10);
    }

    /// A client whose store died ends, which its sink's end tells.
    #[tokio::test(start_paused = true)]
    async fn the_loop_ends_once_the_store_died() {
        let polls = Polls::default();
        let (actions, _stop, batches) = run_on(&polls);
        run_for(20).await;
        assert!(!actions.is_closed());
        drop(batches);
        let _ = actions.send(Request::Act(Action::SetMuted(true)));
        run_for(20).await;
        assert!(actions.is_closed());
    }

    #[test]
    fn locked_store_retains_and_retries_pending_settings_while_running() {
        use rusqlite::Connection;

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(STORE_FILE);
        let store = Store::open(&db_path, ME).unwrap();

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
            let kept = Store::open(&db_path, ME).unwrap().load(ME).unwrap();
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
        let store = Store::open(&db_path, ME).unwrap();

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
