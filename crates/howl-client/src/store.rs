//! What the client keeps between runs, in one SQLite file in the config
//! directory. The core reads it once at the start and then only writes, on
//! a thread of their own, so a slow or locked disk never holds the voice.
//! Images and files are files beside it, which the store names by hash.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use howl_audio::trigger::{Bindings, Button, Hotkey, Key, Trigger};
use howl_proto::{
    ChannelId, ChatFile, Excerpt, Invoke, Mention, Picture, Presence, Quote, RecalledBy, SayId,
    Spot, Sticker,
};
use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::{Batch, Connection, OptionalExtension, Row, params};

use crate::chat::Line;
use crate::view::{
    Availability, Color, Delivery, Draft, Hash, LEVEL_FLOOR, MAX_DB, MIN_DB, ServerKey,
    ShareBitrate, ShareFps, ShareQuality, Threshold, Token, Transmit, UserId, Volume,
};

pub const STORE_FILE: &str = "howl.db";

/// A later build wrote the store: this one reads none of it and leaves it
/// as it is, so that build still reads it. Only an update gets past it.
#[derive(Debug)]
pub struct NewerStore {
    pub path: PathBuf,
    pub schema: i32,
}

impl NewerStore {
    /// The `NewerStore` that `e` carries, if it does.
    pub fn of(e: &io::Error) -> Option<&NewerStore> {
        e.get_ref()?.downcast_ref()
    }
}

impl fmt::Display for NewerStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} has schema {}, from a later Howl; this one reads up to schema {VERSION}",
            self.path.display(),
            self.schema
        )
    }
}

impl std::error::Error for NewerStore {}
/// The schema, in `PRAGMA user_version`, which SQLite keeps signed.
const VERSION: i32 = 8;
/// The oldest schema `Store::open` brings up to `VERSION`.
const OLDEST: i32 = 1;
/// How long the copy a migration made stays: the way back to the build
/// before, which holds what was recalled since.
const COPY_KEPT: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// The newest message each identity of this device has read in each
/// channel of each server. An import changes the identity, and a mark
/// of another identity is never this one's.
const READ: &str = "CREATE TABLE read (
    user BLOB NOT NULL,
    server BLOB NOT NULL,
    channel INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY (user, server, channel)
) STRICT, WITHOUT ROWID;";

/// Each server's presence lines, as `Chats` holds them: one per seq of a
/// server, the spots NULL for offline.
const PRESENCE: &str = "CREATE TABLE presence (
    server BLOB NOT NULL,
    seq INTEGER NOT NULL,
    channel INTEGER NOT NULL,
    user BLOB NOT NULL,
    name TEXT NOT NULL,
    color INTEGER NOT NULL,
    at INTEGER NOT NULL,
    from_channel INTEGER,
    from_voice INTEGER,
    to_channel INTEGER,
    to_voice INTEGER,
    PRIMARY KEY (server, seq),
    CHECK ((from_channel IS NULL) = (from_voice IS NULL)),
    CHECK ((to_channel IS NULL) = (to_voice IS NULL))
) STRICT, WITHOUT ROWID;";

/// What names each file of the cache, as `NamedBy` tells: the messages, the
/// servers that showed it as an avatar or icon or have it in their set of
/// stickers, and 我的表情.
const BLOBS: &str = "CREATE TABLE blob_message (
    blob BLOB NOT NULL,
    server BLOB NOT NULL,
    channel INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY (blob, server, seq)
) STRICT, WITHOUT ROWID;
CREATE TABLE blob_face (
    blob BLOB NOT NULL,
    server BLOB NOT NULL,
    PRIMARY KEY (blob, server)
) STRICT, WITHOUT ROWID;
CREATE TABLE blob_set (
    blob BLOB NOT NULL,
    server BLOB NOT NULL,
    PRIMARY KEY (blob, server)
) STRICT, WITHOUT ROWID;
CREATE TABLE blob_mine (
    blob BLOB PRIMARY KEY,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    nth INTEGER NOT NULL
) STRICT, WITHOUT ROWID;";

/// What the user typed in each channel and has not sent. The reply columns
/// are as those of `message`.
const DRAFT: &str = "CREATE TABLE draft (
    server BLOB NOT NULL,
    channel INTEGER NOT NULL,
    text TEXT NOT NULL,
    command_bot BLOB,
    command_name TEXT,
    reply INTEGER,
    reply_from BLOB,
    reply_name TEXT,
    reply_color INTEGER,
    reply_text TEXT,
    reply_picture INTEGER,
    reply_file TEXT,
    reply_sticker INTEGER,
    PRIMARY KEY (server, channel)
) STRICT, WITHOUT ROWID;";

/// `MIGRATIONS[i]` brings schema `OLDEST + i` to the next, in batches of
/// statements. A migrated store's columns match a new one's, defaults
/// included. `?1` in a statement is the identity that opens the store:
/// read marks named no identity before schema 3, and a build without
/// import used one.
const MIGRATIONS: [&[&str]; (VERSION - OLDEST) as usize] = [
    &["ALTER TABLE setting ADD COLUMN echo_cancel INTEGER NOT NULL DEFAULT 1;"],
    &[
        "ALTER TABLE setting ADD COLUMN availability INTEGER NOT NULL DEFAULT 0;
         ALTER TABLE setting ADD COLUMN note TEXT;
         ALTER TABLE setting ADD COLUMN mute_key INTEGER;
         ALTER TABLE setting ADD COLUMN deafen_key INTEGER;
         ALTER TABLE server ADD COLUMN voice INTEGER NOT NULL DEFAULT 1;
         ALTER TABLE message ADD COLUMN bot INTEGER NOT NULL DEFAULT 0;
         ALTER TABLE read RENAME TO read_2;",
        READ,
        "INSERT INTO read SELECT ?1, server, channel, seq FROM read_2;
         DROP TABLE read_2;",
    ],
    &["ALTER TABLE message ADD COLUMN command_bot BLOB;
       ALTER TABLE message ADD COLUMN command_name TEXT;"],
    // A build before schema 5 kept no presence line, also from a server
    // that had them, so its messages may hold presence lines between them
    // that no tail or page would find. The server's lines go, to come
    // back with the presence lines among them; this user's lines it has
    // not taken, and the read marks, stay.
    &[PRESENCE, "DELETE FROM message WHERE seq IS NOT NULL;"],
    &["ALTER TABLE setting ADD COLUMN share_game INTEGER NOT NULL DEFAULT 0;"],
    // A build before schema 7 heard of no recall and of no reply, so its
    // lines may hold what was recalled, lack a recalled message, or lack a
    // quote. The server's lines go, to come back as they are now; this
    // user's lines it has not taken, and the read marks, stay. The files
    // that the lines name stay known by them, for the recalls to come.
    &[
        BLOBS,
        "INSERT OR IGNORE INTO blob_message
             SELECT blob, server, channel, seq FROM (
                 SELECT image AS blob, server, channel, seq FROM message
                 UNION ALL SELECT thumb, server, channel, seq FROM message
                 UNION ALL SELECT file, server, channel, seq FROM message
             ) WHERE blob IS NOT NULL AND seq IS NOT NULL;",
        "ALTER TABLE server ADD COLUMN recalled INTEGER NOT NULL DEFAULT 0;
       ALTER TABLE message ADD COLUMN reply INTEGER;
       ALTER TABLE message ADD COLUMN reply_from BLOB;
       ALTER TABLE message ADD COLUMN reply_name TEXT;
       ALTER TABLE message ADD COLUMN reply_color INTEGER;
       ALTER TABLE message ADD COLUMN reply_text TEXT;
       ALTER TABLE message ADD COLUMN reply_picture INTEGER;
       ALTER TABLE message ADD COLUMN reply_file TEXT;
       ALTER TABLE message ADD COLUMN recalled INTEGER;
       ALTER TABLE message ADD COLUMN sticker BLOB;
       ALTER TABLE message ADD COLUMN reply_sticker INTEGER;
       DELETE FROM message WHERE seq IS NOT NULL;
       DELETE FROM presence;",
    ],
    &[DRAFT],
];

/// The microphone and the sound as one state, so sound off without mute
/// cannot be stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mic {
    On,
    Muted,
    SoundOff { was_muted: bool },
}

impl Mic {
    pub fn muted(self) -> bool {
        self != Mic::On
    }

    pub fn sound_off(self) -> bool {
        matches!(self, Mic::SoundOff { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub key: ServerKey,
    pub addr: String,
    /// The name the server gave itself, as it last told it.
    pub title: Option<String>,
    pub name: Option<String>,
    /// The server connects at the next start: the core keeps it connected,
    /// or it refused for its version or this build's.
    pub connect: bool,
    /// Brought to each login until one that carried it lets the user in,
    /// or the server makes this user an admin.
    pub invite: Option<Token>,
    /// This server's own avatar for the user.
    pub avatar: Option<Hash>,
    /// The user's color there, as the server gave it at the last join.
    pub color: Option<Color>,
    /// Whether the user is in the server's voice. Once they leave it, a
    /// start and a reconnect keep them out, until they join it again or
    /// connect again by hand.
    pub voice: bool,
    /// The server's number of the newest recall that the lines kept have
    /// lost their text to; 0 for none.
    pub recalled: u64,
}

impl Saved {
    /// A server just added: its key and address, and nothing yet learned.
    pub fn new(key: ServerKey, addr: String) -> Self {
        Saved {
            key,
            addr,
            title: None,
            name: None,
            connect: false,
            invite: None,
            avatar: None,
            color: None,
            voice: true,
            recalled: 0,
        }
    }
}

pub struct Store {
    db: Connection,
    path: PathBuf,
}

/// The user's settings as kept: one row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefs {
    pub name: String,
    pub mic: Mic,
    /// The server the user chose for the mic.
    pub active: Option<ServerKey>,
    /// Chosen input device UID; `None` follows the system default.
    pub input_device: Option<String>,
    /// Chosen output device UID; `None` follows the system default.
    pub output_device: Option<String>,
    /// Whether RNNoise removes background noise from the microphone.
    pub denoise: bool,
    /// Whether the speaker's echo is removed from the microphone.
    pub echo_cancel: bool,
    /// The avatar for every server without one of its own.
    pub avatar: Option<Hash>,
    pub transmit: Transmit,
    /// Per device, as every setting is: a microphone's level differs.
    pub threshold: Threshold,
    pub keys: Bindings,
    pub cues: bool,
    pub notify: bool,
    /// Per device: each device of this user's sends its own.
    pub availability: Availability,
    /// Holds `valid_name`.
    pub note: Option<String>,
    /// Whether everyone sees which game this device runs.
    pub share_game: bool,
    /// The largest picture this user's shares send.
    pub share_quality: ShareQuality,
    pub share_fps: ShareFps,
    pub share_bitrate: ShareBitrate,
    /// How loud a watched share's sound plays.
    pub share_volume: Volume,
    /// Whether this user's share carries its sound.
    pub share_sound: bool,
}

/// A new user's settings: unnamed, the mic on, the voice gate, every
/// switch on but the one that shows the game played, and a share at 1080p.
impl Default for Prefs {
    fn default() -> Self {
        Self {
            name: String::new(),
            mic: Mic::On,
            active: None,
            input_device: None,
            output_device: None,
            denoise: true,
            echo_cancel: true,
            avatar: None,
            transmit: Transmit::Voice,
            threshold: Threshold::Auto,
            keys: Bindings::default(),
            cues: true,
            notify: true,
            availability: Availability::Online,
            note: None,
            share_game: false,
            share_quality: ShareQuality::default(),
            share_fps: ShareFps::default(),
            share_bitrate: ShareBitrate::default(),
            share_volume: Volume::default(),
            share_sound: true,
        }
    }
}

/// What names a blob, and so keeps its file in the cache. This user's own
/// avatars and the lines a server has not numbered name blobs too, by their
/// own rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NamedBy {
    /// The message `seq`, which no recall was heard of. Its line may be
    /// long gone from this device.
    Message {
        server: ServerKey,
        channel: ChannelId,
        seq: u64,
    },
    /// An avatar or icon there, now or before: a start cannot tell which,
    /// as no store keeps a server's members.
    Face(ServerKey),
    /// The server's set of stickers, as it last told it.
    Set(ServerKey),
    /// 我的表情, this device's own set, which these rows are: a sticker of
    /// these sides, newer than those of a lower `nth`.
    Mine { width: u16, height: u16, nth: u64 },
}

/// Everything `Store::load` reads back.
pub struct Kept {
    pub servers: Vec<Saved>,
    pub prefs: Prefs,
    pub volumes: Vec<(UserId, Volume)>,
    /// Each server's lines by channel, oldest first.
    pub lines: Vec<(ServerKey, ChannelId, Line)>,
    /// Each server's presence lines by channel, oldest first.
    pub events: Vec<(ServerKey, ChannelId, Presence)>,
    /// Above every id ever given to a line.
    pub next_line: i64,
    /// The newest message the identity that loads read in each channel
    /// of each server.
    pub reads: Vec<(ServerKey, ChannelId, u64)>,
    /// What names the files of the cache.
    pub named: Vec<(Hash, NamedBy)>,
    pub drafts: Vec<(ServerKey, ChannelId, Draft)>,
}

/// One change to what is kept.
#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "nearly all of them are chat lines, and each goes to the disk at once"
)]
pub enum Write {
    /// Adds the server at the end, or updates it in place.
    Server(Saved),
    /// The server and its chat.
    RemoveServer(ServerKey),
    /// The server's row under another key, which keeps its place in the
    /// list, and its chat gone. A `Server` of the new key follows.
    Rekey {
        old: ServerKey,
        new: ServerKey,
    },
    Settings(Prefs),
    /// `None` is the default volume, which is not kept.
    Volume(UserId, Option<Volume>),
    /// Adds the line or updates the one with its id.
    Line {
        server: ServerKey,
        channel: ChannelId,
        line: Line,
    },
    RemoveLine(i64),
    /// Adds the presence line, or updates the one of its seq.
    Presence {
        server: ServerKey,
        channel: ChannelId,
        presence: Presence,
    },
    RemovePresence {
        server: ServerKey,
        seq: u64,
    },
    /// The identity `user` read the channel up to the message `seq`.
    Read {
        user: UserId,
        server: ServerKey,
        channel: ChannelId,
        seq: u64,
    },
    /// The draft in the channel, `None` for none any more.
    Draft {
        server: ServerKey,
        channel: ChannelId,
        draft: Option<Draft>,
    },
    Named(Hash, NamedBy),
    Unnamed(Hash, NamedBy),
    /// The blob's file is gone, and all that named it.
    ForgetBlob(Hash),
}

impl Store {
    /// Opens the file, or memory for `:memory:`, and creates the schema in
    /// an empty one. A store from `OLDEST` on moves up to this schema as
    /// `MIGRATIONS` says, after a copy as `copy_before_migration` says; its
    /// read marks become `me`'s. A copy older than `COPY_KEPT` goes. Any
    /// other file is refused and left as it was.
    pub fn open(path: &Path, me: UserId) -> io::Result<Self> {
        let db = Connection::open(path).map_err(io::Error::other)?;
        let version: i32 = db
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(io::Error::other)?;
        let objects: i64 = db
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .map_err(io::Error::other)?;
        let create = match version {
            0 if objects == 0 => true,
            OLDEST..=VERSION => false,
            newer if newer > VERSION => {
                let newer = NewerStore {
                    path: path.to_owned(),
                    schema: newer,
                };
                return Err(io::Error::new(io::ErrorKind::InvalidData, newer));
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{} has schema {version}, and this client reads only schema {VERSION}",
                        path.display()
                    ),
                ));
            }
        };
        // WAL lets a commit skip most syncs.
        db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(io::Error::other)?;
        if !create && version < VERSION {
            copy_before_migration(&db, path, version)?;
            migrate(&db, version, me).map_err(io::Error::other)?;
        }
        if create {
            db.execute_batch(&format!(
                "BEGIN;
                 CREATE TABLE server (
                     id INTEGER PRIMARY KEY,
                     key BLOB NOT NULL UNIQUE,
                     addr TEXT NOT NULL,
                     -- `Saved::title`, empty for none: a server's name is
                     -- never empty.
                     label TEXT NOT NULL,
                     name TEXT,
                     connect INTEGER NOT NULL,
                     invite BLOB,
                     avatar BLOB,
                     color INTEGER,
                     voice INTEGER NOT NULL DEFAULT 1,
                     -- `Saved::recalled`.
                     recalled INTEGER NOT NULL DEFAULT 0
                 ) STRICT;
                 CREATE TABLE setting (
                     id INTEGER PRIMARY KEY CHECK (id = 0),
                     name TEXT NOT NULL,
                     mic INTEGER NOT NULL,
                     active BLOB,
                     input_device TEXT,
                     output_device TEXT,
                     denoise INTEGER NOT NULL,
                     avatar BLOB,
                     transmit INTEGER NOT NULL,
                     talk_key INTEGER,
                     cues INTEGER NOT NULL,
                     notify INTEGER NOT NULL,
                     -- The lines of the largest picture, 0 for the source's own size.
                     share_quality INTEGER NOT NULL DEFAULT 1080,
                     share_db INTEGER NOT NULL DEFAULT 0,
                     share_muted INTEGER NOT NULL DEFAULT 0,
                     share_sound INTEGER NOT NULL DEFAULT 1,
                     -- The dBFS of `Threshold::Level`, NULL for `Threshold::Auto`.
                     threshold INTEGER,
                     -- Pictures a second.
                     share_fps INTEGER NOT NULL DEFAULT 60,
                     -- Mbit/s, 0 for what the size and frame rate are given.
                     share_bitrate INTEGER NOT NULL DEFAULT 0,
                     echo_cancel INTEGER NOT NULL DEFAULT 1,
                     availability INTEGER NOT NULL DEFAULT 0,
                     note TEXT,
                     mute_key INTEGER,
                     deafen_key INTEGER,
                     share_game INTEGER NOT NULL DEFAULT 0
                 ) STRICT;
                 CREATE TABLE volume (
                     user BLOB PRIMARY KEY,
                     db INTEGER NOT NULL,
                     muted INTEGER NOT NULL
                 ) STRICT;
                 -- The table of chat lines. AUTOINCREMENT, so an id is never
                 -- given twice, even after the newest line went.
                 CREATE TABLE message (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     seq INTEGER,
                     server BLOB NOT NULL,
                     channel INTEGER NOT NULL,
                     author BLOB NOT NULL,
                     name TEXT NOT NULL,
                     at INTEGER NOT NULL,
                     text TEXT NOT NULL,
                     delivery INTEGER NOT NULL,
                     image BLOB,
                     thumb BLOB,
                     width INTEGER,
                     height INTEGER,
                     file BLOB,
                     file_name TEXT,
                     file_size INTEGER,
                     color INTEGER NOT NULL DEFAULT 0,
                     mentions BLOB,
                     say_id BLOB NOT NULL,
                     bot INTEGER NOT NULL DEFAULT 0,
                     -- Both NULL for a line that invokes no command.
                     command_bot BLOB,
                     command_name TEXT,
                     -- The seq of the message it replies to, NULL for a line
                     -- that is no reply, and what is shown of that message,
                     -- NULL once it is recalled.
                     reply INTEGER,
                     reply_from BLOB,
                     reply_name TEXT,
                     reply_color INTEGER,
                     reply_text TEXT,
                     reply_picture INTEGER,
                     reply_file TEXT,
                     -- 0 recalled by its author, 1 by an admin, NULL for
                     -- not recalled.
                     recalled INTEGER,
                     -- `width` and `height` are its sides: a message has no
                     -- picture beside it.
                     sticker BLOB,
                     reply_sticker INTEGER
                 ) STRICT;
                 {READ}
                 {PRESENCE}
                 {BLOBS}
                 {DRAFT}
                 PRAGMA user_version = {VERSION};
                 COMMIT;"
            ))
            .map_err(io::Error::other)?;
        }
        drop_copies(path, |copy| {
            let made = std::fs::metadata(copy).and_then(|m| m.modified());
            made.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > COPY_KEPT))
        });
        Ok(Self {
            db,
            path: path.to_owned(),
        })
    }

    /// What the store holds, with the read marks of `me` only.
    pub fn load(&self, me: UserId) -> rusqlite::Result<Kept> {
        let mut servers = self.db.prepare(
            "SELECT key, addr, label, name, connect, invite, avatar, color, voice, recalled
             FROM server
             ORDER BY id",
        )?;
        let servers = servers
            .query_map([], |row| {
                Ok(Saved {
                    key: ServerKey(row.get(0)?),
                    addr: row.get(1)?,
                    title: Some(row.get::<_, String>(2)?).filter(|t| !t.is_empty()),
                    name: row.get(3)?,
                    connect: row.get(4)?,
                    invite: row.get::<_, Option<[u8; 16]>>(5)?.map(Token),
                    avatar: row.get::<_, Option<[u8; 32]>>(6)?.map(Hash),
                    color: row.get::<_, Option<u8>>(7)?.and_then(Color::new),
                    voice: row.get(8)?,
                    recalled: row.get::<_, i64>(9)? as u64,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let prefs = self
            .db
            .query_row(
                "SELECT name, mic, active, input_device, output_device, denoise, avatar,
                        transmit, talk_key, cues, notify, share_quality, share_db,
                        share_muted, share_sound, threshold, share_fps, share_bitrate,
                        echo_cancel, availability, note, mute_key, deafen_key, share_game
                 FROM setting",
                [],
                |row| {
                    // An empty id is the system default, as `SetInputDevice` takes it.
                    let device = |i| {
                        row.get::<_, Option<String>>(i)
                            .map(|uid| uid.filter(|u| !u.is_empty()))
                    };
                    let on = |i| row.get::<_, i64>(i).map(|v| v != 0);
                    let mut keys = Bindings::default();
                    for (hotkey, i) in [(Hotkey::Talk, 8), (Hotkey::Mute, 21), (Hotkey::Deafen, 22)]
                    {
                        keys.set(hotkey, row.get::<_, Option<i64>>(i)?.and_then(key_from));
                    }
                    Ok(Prefs {
                        name: row.get(0)?,
                        mic: mic_from(row.get(1)?),
                        active: row.get::<_, Option<[u8; 32]>>(2)?.map(ServerKey),
                        input_device: device(3)?,
                        output_device: device(4)?,
                        denoise: on(5)?,
                        echo_cancel: on(18)?,
                        avatar: row.get::<_, Option<[u8; 32]>>(6)?.map(Hash),
                        transmit: transmit_from(row.get(7)?),
                        threshold: threshold_from(row.get(15)?),
                        keys,
                        cues: on(9)?,
                        notify: on(10)?,
                        availability: availability_from(row.get(19)?),
                        // A note a hand edit broke would close the link.
                        note: row
                            .get::<_, Option<String>>(20)?
                            .filter(|n| howl_proto::valid_name(n)),
                        share_game: on(23)?,
                        share_quality: quality_from(row.get(11)?),
                        share_volume: Volume {
                            db: clamp_db(row.get(12)?),
                            muted: on(13)?,
                        },
                        share_sound: on(14)?,
                        share_fps: fps_from(row.get(16)?),
                        share_bitrate: bitrate_from(row.get(17)?),
                    })
                },
            )
            .optional()?
            .unwrap_or_default();
        let mut volumes = self.db.prepare("SELECT user, db, muted FROM volume")?;
        let volumes = volumes
            .query_map([], |row| {
                Ok((
                    UserId(row.get(0)?),
                    Volume {
                        db: clamp_db(row.get(1)?),
                        muted: row.get(2)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let columns = "server, channel, id, author, name, at, text, delivery, seq, image, thumb,
             width, height, file, file_name, file_size, color";
        let sql = format!(
            "SELECT {columns}, mentions, say_id, bot, command_bot, command_name, reply, reply_from,
                 reply_name, reply_color, reply_text, reply_picture, reply_file, recalled, sticker,
                 reply_sticker
             FROM message
             ORDER BY server, channel, at, id"
        );
        let lines = (self.db.prepare(&sql)?)
            .query_map([], |row| {
                Ok((ServerKey(row.get(0)?), ChannelId(row.get(1)?), line(row)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let events = (self.db.prepare(
            "SELECT server, channel, seq, user, name, color, at, from_channel, from_voice,
                 to_channel, to_voice
             FROM presence ORDER BY server, channel, seq",
        )?)
        .query_map([], |row| {
            let spot = |i: usize| -> rusqlite::Result<Option<Spot>> {
                let channel = row.get::<_, Option<u32>>(i)?;
                let voice = row.get::<_, Option<bool>>(i + 1)?;
                Ok(channel.zip(voice).map(|(channel, voice)| Spot {
                    channel: ChannelId(channel),
                    voice,
                }))
            };
            let presence = Presence {
                seq: row.get::<_, i64>(2)? as u64,
                user: UserId(row.get(3)?),
                name: row.get(4)?,
                color: Color::new(row.get(5)?).unwrap_or_default(),
                at: row.get::<_, i64>(6)? as u64,
                from: spot(7)?,
                to: spot(9)?,
            };
            Ok((ServerKey(row.get(0)?), ChannelId(row.get(1)?), presence))
        })?
        .collect::<rusqlite::Result<_>>()?;
        let next_line = self
            .db
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'message'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        let reads = (self
            .db
            .prepare("SELECT server, channel, seq FROM read WHERE user = ?1")?)
        .query_map([me.0], |row| {
            let seq = row.get::<_, i64>(2)? as u64;
            Ok((ServerKey(row.get(0)?), ChannelId(row.get(1)?), seq))
        })?
        .collect::<rusqlite::Result<_>>()?;
        let mut named = (self.db)
            .prepare("SELECT blob, server, channel, seq FROM blob_message")?
            .query_map([], |row| {
                let by = NamedBy::Message {
                    server: ServerKey(row.get(1)?),
                    channel: ChannelId(row.get(2)?),
                    seq: row.get::<_, i64>(3)? as u64,
                };
                Ok((Hash(row.get(0)?), by))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut servers_names = (self.db).prepare(
            "SELECT blob, server, 0 FROM blob_face
             UNION ALL SELECT blob, server, 1 FROM blob_set",
        )?;
        for name in servers_names.query_map([], |row| {
            let server = ServerKey(row.get(1)?);
            let by = match row.get(2)? {
                false => NamedBy::Face(server),
                true => NamedBy::Set(server),
            };
            Ok((Hash(row.get(0)?), by))
        })? {
            named.push(name?);
        }
        let mut mine = (self.db).prepare("SELECT blob, width, height, nth FROM blob_mine")?;
        for name in mine.query_map([], |row| {
            let by = NamedBy::Mine {
                width: row.get(1)?,
                height: row.get(2)?,
                nth: row.get::<_, i64>(3)? as u64,
            };
            Ok((Hash(row.get(0)?), by))
        })? {
            named.push(name?);
        }
        let drafts = (self.db.prepare(
            "SELECT server, channel, text, command_bot, command_name, reply, reply_from,
                 reply_name, reply_color, reply_text, reply_picture, reply_file, reply_sticker
             FROM draft",
        )?)
        .query_map([], |row| {
            let draft = Draft {
                text: row.get(2)?,
                command: command(row, 3)?,
                reply: reply(row, 5, 12)?,
            };
            Ok((ServerKey(row.get(0)?), ChannelId(row.get(1)?), draft))
        })?
        .collect::<rusqlite::Result<_>>()?;
        Ok(Kept {
            servers,
            prefs,
            volumes,
            lines,
            events,
            next_line: next_line.unwrap_or(0) + 1,
            reads,
            named,
            drafts,
        })
    }

    /// Writes the steps that wait in one transaction, as a commit costs far
    /// more than a row. Should that fail, each step goes in one of its own,
    /// so a step that fails loses no other. While the store is locked or the
    /// disk full, that step and those after it are returned in order for a
    /// later try: a later step may build on it, as a server's `recalled`
    /// does on the lines blanked.
    pub fn save_or_defer(&mut self, steps: Vec<Vec<Write>>) -> Vec<Vec<Write>> {
        if steps.len() > 1 {
            match self.write(steps.iter().flatten()) {
                Ok(()) => return Vec::new(),
                Err(e) if is_transient(&e) => return steps,
                Err(_) => {}
            }
        }
        let mut iter = steps.into_iter();
        while let Some(step) = iter.next() {
            match self.write(&step) {
                Ok(()) => {}
                Err(e) if is_transient(&e) => {
                    let mut deferred = vec![step];
                    deferred.extend(iter);
                    return deferred;
                }
                Err(e) => {
                    howl_proto::log(format_args!(
                        "howl: {} changes were not saved: {e}",
                        step.len()
                    ));
                }
            }
        }
        Vec::new()
    }

    pub(crate) fn set_busy_timeout(&mut self, timeout: Duration) -> rusqlite::Result<()> {
        self.db.busy_timeout(timeout)
    }

    /// Writes all of `batch` or none of it. With a server's chat go the
    /// copies older schemas left, which hold it too.
    pub fn write<'a>(
        &mut self,
        batch: impl IntoIterator<Item = &'a Write>,
    ) -> rusqlite::Result<()> {
        let tx = self.db.transaction()?;
        let mut forgets = false;
        for write in batch {
            forgets |= matches!(write, Write::RemoveServer(_) | Write::Rekey { .. });
            match write {
                Write::Server(s) => tx.execute(
                    "INSERT INTO server (key, addr, label, name, connect, invite, avatar, color, voice,
                         recalled)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                     ON CONFLICT (key) DO UPDATE SET addr = ?2, label = ?3, name = ?4,
                         connect = ?5, invite = ?6, avatar = ?7, color = ?8, voice = ?9,
                         recalled = ?10",
                    params![
                        s.key.0,
                        s.addr,
                        s.title.as_deref().unwrap_or_default(),
                        s.name,
                        s.connect,
                        s.invite.map(|t| t.0),
                        s.avatar.map(|h| h.0),
                        s.color.map(Color::index),
                        s.voice,
                        s.recalled as i64
                    ],
                )?,
                Write::RemoveServer(key) => {
                    clear_server(&tx, *key)?;
                    tx.execute("DELETE FROM server WHERE key = ?1", [key.0])?
                }
                Write::Rekey { old, new } => {
                    clear_server(&tx, *old)?;
                    tx.execute("UPDATE server SET key = ?2 WHERE key = ?1", [old.0, new.0])?
                }
                Write::Settings(p) => tx.execute(
                    "INSERT OR REPLACE INTO setting
                         (id, name, mic, active, input_device, output_device, denoise, avatar,
                          transmit, talk_key, cues, notify, share_quality, share_db,
                          share_muted, share_sound, threshold, share_fps, share_bitrate,
                          echo_cancel, availability, note, mute_key, deafen_key, share_game)
                     VALUES (0, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                         ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24)",
                    params![
                        p.name,
                        mic_to(p.mic),
                        p.active.map(|k| k.0),
                        p.input_device,
                        p.output_device,
                        i64::from(p.denoise),
                        p.avatar.map(|h| h.0),
                        transmit_to(p.transmit),
                        p.keys.get(Hotkey::Talk).map(key_to),
                        i64::from(p.cues),
                        i64::from(p.notify),
                        quality_to(p.share_quality),
                        p.share_volume.db,
                        i64::from(p.share_volume.muted),
                        i64::from(p.share_sound),
                        threshold_to(p.threshold),
                        i64::from(p.share_fps.fps()),
                        i64::from(p.share_bitrate.mbps().unwrap_or(0)),
                        i64::from(p.echo_cancel),
                        availability_to(p.availability),
                        p.note,
                        p.keys.get(Hotkey::Mute).map(key_to),
                        p.keys.get(Hotkey::Deafen).map(key_to),
                        i64::from(p.share_game),
                    ],
                )?,
                Write::Volume(user, Some(Volume { db, muted })) => tx.execute(
                    "INSERT OR REPLACE INTO volume (user, db, muted) VALUES (?1, ?2, ?3)",
                    params![user.0, db, muted],
                )?,
                Write::Volume(user, None) => {
                    tx.execute("DELETE FROM volume WHERE user = ?1", [user.0])?
                }
                Write::Line {
                    server,
                    channel,
                    line,
                } => tx.execute(
                    "INSERT OR REPLACE INTO message (id, server, channel, author, name, at,
                         text, delivery, seq, image, thumb, width, height,
                         file, file_name, file_size, color, mentions, say_id, bot, command_bot,
                         command_name, reply, reply_from, reply_name, reply_color, reply_text,
                         reply_picture, reply_file, recalled, sticker, reply_sticker)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                         ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27,
                         ?28, ?29, ?30, ?31, ?32)",
                    params![
                        line.id,
                        server.0,
                        channel.0,
                        line.author.0,
                        line.name,
                        line.at as i64,
                        line.text,
                        delivery_to(line.delivery),
                        line.seq.map(|s| s as i64),
                        line.image.map(|p| p.full.0),
                        line.image.map(|p| p.thumb.0),
                        sides(line).map(|(width, _)| width),
                        sides(line).map(|(_, height)| height),
                        line.file.as_ref().map(|f| f.hash.0),
                        line.file.as_ref().map(|f| &f.name),
                        line.file.as_ref().map(|f| f.size),
                        line.color.index(),
                        mentions_to(&line.mentions),
                        line.say_id.0,
                        line.bot,
                        line.command.as_ref().map(|c| c.bot.0),
                        line.command.as_ref().map(|c| &c.name),
                        line.reply.as_ref().map(|q| q.seq as i64),
                        quoted(line).map(|s| s.from.0),
                        quoted(line).map(|s| &s.name),
                        quoted(line).map(|s| s.color.index()),
                        quoted(line).map(|s| &s.text),
                        quoted(line).map(|s| s.picture),
                        quoted(line).and_then(|s| s.file.as_ref()),
                        line.recalled.map(recalled_to),
                        line.sticker.map(|s| s.hash.0),
                        quoted(line).map(|s| s.sticker)
                    ],
                )?,
                Write::RemoveLine(id) => tx.execute("DELETE FROM message WHERE id = ?1", [id])?,
                Write::Presence {
                    server,
                    channel,
                    presence: p,
                } => tx.execute(
                    "INSERT OR REPLACE INTO presence (server, seq, channel, user, name, color,
                         at, from_channel, from_voice, to_channel, to_voice)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        server.0,
                        p.seq as i64,
                        channel.0,
                        p.user.0,
                        p.name,
                        p.color.index(),
                        p.at as i64,
                        p.from.map(|s| s.channel.0),
                        p.from.map(|s| s.voice),
                        p.to.map(|s| s.channel.0),
                        p.to.map(|s| s.voice),
                    ],
                )?,
                Write::RemovePresence { server, seq } => tx.execute(
                    "DELETE FROM presence WHERE server = ?1 AND seq = ?2",
                    params![server.0, *seq as i64],
                )?,
                Write::Read {
                    user,
                    server,
                    channel,
                    seq,
                } => tx.execute(
                    "INSERT OR REPLACE INTO read (user, server, channel, seq)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![user.0, server.0, channel.0, *seq as i64],
                )?,
                Write::Draft {
                    server,
                    channel,
                    draft: Some(draft),
                } => {
                    let said = draft.reply.as_ref().and_then(|q| q.said.as_ref());
                    tx.execute(
                        "INSERT OR REPLACE INTO draft (server, channel, text, command_bot,
                             command_name, reply, reply_from, reply_name, reply_color,
                             reply_text, reply_picture, reply_file, reply_sticker)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                        params![
                            server.0,
                            channel.0,
                            draft.text,
                            draft.command.as_ref().map(|c| c.bot.0),
                            draft.command.as_ref().map(|c| &c.name),
                            draft.reply.as_ref().map(|q| q.seq as i64),
                            said.map(|s| s.from.0),
                            said.map(|s| &s.name),
                            said.map(|s| s.color.index()),
                            said.map(|s| &s.text),
                            said.map(|s| s.picture),
                            said.and_then(|s| s.file.as_ref()),
                            said.map(|s| s.sticker),
                        ],
                    )?
                }
                Write::Draft {
                    server,
                    channel,
                    draft: None,
                } => tx.execute(
                    "DELETE FROM draft WHERE server = ?1 AND channel = ?2",
                    params![server.0, channel.0],
                )?,
                Write::Named(
                    blob,
                    NamedBy::Message {
                        server,
                        channel,
                        seq,
                    },
                ) => tx.execute(
                    "INSERT OR REPLACE INTO blob_message (blob, server, channel, seq)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![blob.0, server.0, channel.0, *seq as i64],
                )?,
                Write::Named(blob, NamedBy::Face(server)) => tx.execute(
                    "INSERT OR REPLACE INTO blob_face (blob, server) VALUES (?1, ?2)",
                    [blob.0, server.0],
                )?,
                Write::Named(blob, NamedBy::Set(server)) => tx.execute(
                    "INSERT OR REPLACE INTO blob_set (blob, server) VALUES (?1, ?2)",
                    [blob.0, server.0],
                )?,
                Write::Named(blob, NamedBy::Mine { width, height, nth }) => tx.execute(
                    "INSERT OR REPLACE INTO blob_mine (blob, width, height, nth)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![blob.0, width, height, *nth as i64],
                )?,
                Write::Unnamed(blob, NamedBy::Message { server, seq, .. }) => tx.execute(
                    "DELETE FROM blob_message WHERE blob = ?1 AND server = ?2 AND seq = ?3",
                    params![blob.0, server.0, *seq as i64],
                )?,
                Write::Unnamed(blob, NamedBy::Face(server)) => tx.execute(
                    "DELETE FROM blob_face WHERE blob = ?1 AND server = ?2",
                    [blob.0, server.0],
                )?,
                Write::Unnamed(blob, NamedBy::Set(server)) => tx.execute(
                    "DELETE FROM blob_set WHERE blob = ?1 AND server = ?2",
                    [blob.0, server.0],
                )?,
                Write::Unnamed(blob, NamedBy::Mine { .. }) => {
                    tx.execute("DELETE FROM blob_mine WHERE blob = ?1", [blob.0])?
                }
                Write::ForgetBlob(blob) => {
                    for table in ["blob_message", "blob_face", "blob_set", "blob_mine"] {
                        let sql = format!("DELETE FROM {table} WHERE blob = ?1");
                        tx.execute(&sql, [blob.0])?;
                    }
                    0
                }
            };
        }
        tx.commit()?;
        if forgets {
            drop_copies(&self.path, |_| true);
        }
        Ok(())
    }
}

/// What is shown of the message a line replies to.
fn quoted(line: &Line) -> Option<&Excerpt> {
    line.reply.as_ref()?.said.as_ref()
}

/// The sides of the picture or the sticker a line holds.
fn sides(line: &Line) -> Option<(u16, u16)> {
    let picture = line.image.map(|p| (p.width, p.height));
    picture.or(line.sticker.map(|s| (s.width, s.height)))
}

fn clear_server(tx: &rusqlite::Transaction, key: ServerKey) -> rusqlite::Result<()> {
    let tables = [
        "read",
        "message",
        "presence",
        "blob_message",
        "blob_face",
        "blob_set",
        "draft",
    ];
    for table in tables {
        tx.execute(&format!("DELETE FROM {table} WHERE server = ?1"), [key.0])?;
    }
    Ok(())
}

macro_rules! code_enum {
    ($to:ident, $from:ident, $ty:ty, $($code:literal => $val:expr),+ => $fallback:expr) => {
        fn $to(v: $ty) -> u8 {
            [$(($code, $val),)+]
                .into_iter()
                .find(|(_, x)| *x == v)
                .map_or(0, |(c, _)| c)
        }
        fn $from(code: u8) -> $ty {
            [$(($code, $val),)+]
                .into_iter()
                .find(|(c, _)| *c == code)
                .map_or($fallback, |(_, x)| x)
        }
    };
}

code_enum!(
    mic_to, mic_from, Mic,
    0 => Mic::On,
    1 => Mic::Muted,
    2 => Mic::SoundOff { was_muted: false },
    3 => Mic::SoundOff { was_muted: true }
    => Mic::SoundOff { was_muted: true }
);

code_enum!(
    availability_to, availability_from, Availability,
    0 => Availability::Online,
    1 => Availability::Away,
    2 => Availability::Busy
    => Availability::Online
);

code_enum!(
    recalled_to, recalled_from, RecalledBy,
    0 => RecalledBy::Author,
    1 => RecalledBy::Admin
    => RecalledBy::Author
);

code_enum!(
    transmit_to, transmit_from, Transmit,
    0 => Transmit::Voice,
    1 => Transmit::Key
    => Transmit::Voice
);

fn find_by<T: Copy + Default>(all: &[T], target: i64, key: impl Fn(T) -> i64) -> T {
    all.iter()
        .copied()
        .find(|v| key(*v) == target)
        .unwrap_or_default()
}

fn threshold_to(threshold: Threshold) -> Option<i8> {
    match threshold {
        Threshold::Auto => None,
        Threshold::Level(db) => Some(db),
    }
}

/// A level out of range, such as from a hand edit, moves within it.
fn threshold_from(db: Option<i64>) -> Threshold {
    db.map_or(Threshold::Auto, |db| {
        Threshold::Level(db.clamp(LEVEL_FLOOR.into(), 0) as i8)
    })
}

fn clamp_db(db: i64) -> i8 {
    db.clamp(MIN_DB.into(), MAX_DB.into()) as i8
}

fn quality_to(quality: ShareQuality) -> i64 {
    quality.largest().map_or(0, |(_, lines)| lines.into())
}

/// A height no choice has, such as from a newer client, is the default.
fn quality_from(lines: i64) -> ShareQuality {
    find_by(&ShareQuality::ALL, lines, quality_to)
}

/// A frame rate no choice has, such as from a newer client, is the
/// default.
fn fps_from(fps: i64) -> ShareFps {
    find_by(&ShareFps::ALL, fps, |f| i64::from(f.fps()))
}

/// As `fps_from`.
fn bitrate_from(mbps: i64) -> ShareBitrate {
    find_by(&ShareBitrate::ALL, mbps, |b| {
        i64::from(b.mbps().unwrap_or(0))
    })
}

/// A button goes above every key's usage.
const BUTTON: i64 = 0x100;

fn key_to(key: Trigger) -> i64 {
    match key {
        Trigger::Key(key) => i64::from(key.usage()),
        Trigger::Button(button) => BUTTON + i64::from(button.number()),
    }
}

/// A stored key no binding could make, such as from a newer client or a
/// hand edit, is no binding: `Bindings::set` refuses it.
fn key_from(code: i64) -> Option<Trigger> {
    Some(match code.checked_sub(BUTTON) {
        Some(number) if number >= 0 => {
            Trigger::Button(Button::from_number(u8::try_from(number).ok()?)?)
        }
        _ => Trigger::Key(Key::from_usage(u16::try_from(code).ok()?)?),
    })
}

/// Brings the store from schema `version` to `VERSION` in one
/// transaction, `?1` of each statement bound to `me`.
fn migrate(db: &Connection, version: i32, me: UserId) -> rusqlite::Result<()> {
    let tx = db.unchecked_transaction()?;
    for batch in MIGRATIONS[(version - OLDEST) as usize..]
        .iter()
        .copied()
        .flatten()
    {
        let mut statements = Batch::new(&tx, batch);
        while let Some(mut statement) = statements.next()? {
            match statement.parameter_count() {
                0 => statement.execute([])?,
                _ => statement.execute([me.0])?,
            };
        }
    }
    tx.pragma_update(None, "user_version", VERSION)?;
    tx.commit()
}

/// Where the copy of the store at `path` of schema `version` goes. Its name
/// says which build reads it.
fn copy_of(path: &Path, version: i32) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".schema-{version}.bak"));
    path.with_file_name(name)
}

fn drop_copies(path: &Path, which: impl Fn(&Path) -> bool) {
    let copies = (OLDEST..VERSION).map(|version| copy_of(path, version));
    for copy in copies.filter(|copy| which(copy)) {
        if let Err(e) = std::fs::remove_file(&copy)
            && e.kind() != io::ErrorKind::NotFound
        {
            howl_proto::log(format_args!("howl: cannot delete {}: {e}", copy.display()));
        }
    }
}

/// Copies the store at `path`, of schema `version`, to `copy_of` it, in
/// place of an older copy of that schema. A migration may lose what a later
/// release finds it needed, and a build that reads only the old schema
/// refuses the new one; the copy keeps the old data for `COPY_KEPT`. A copy
/// that fails refuses the migration.
fn copy_before_migration(db: &Connection, path: &Path, version: i32) -> io::Result<()> {
    let to = copy_of(path, version);
    let dir = to.parent().filter(|d| !d.as_os_str().is_empty());
    let part = tempfile::Builder::new()
        .prefix("howl-store-")
        .suffix(".partial")
        .tempfile_in(dir.unwrap_or(Path::new(".")))?
        .into_temp_path();
    let target = part.to_str().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "the store's path is not UTF-8")
    })?;
    db.execute("VACUUM INTO ?1", [target])
        .map_err(|e| io::Error::other(format!("cannot copy {}: {e}", path.display())))?;
    part.persist(&to)
        .map_err(|e| io::Error::other(format!("cannot write {}: {}", to.display(), e.error)))
}

/// A line from columns 2 to 31, as `Store::load` selects them.
fn line(row: &Row) -> rusqlite::Result<Line> {
    // A line still sending when the client stopped shows failed. A later
    // `History` or `Page` that holds the server's copy turns it sent, by
    // its `say_id`.
    let delivery = match delivery_from(row.get(7)?) {
        Delivery::Sending => Delivery::Failed,
        kept => kept,
    };
    Ok(Line {
        id: row.get(2)?,
        seq: row.get::<_, Option<i64>>(8)?.map(|s| s as u64),
        say_id: SayId(row.get(18)?),
        author: UserId(row.get(3)?),
        name: row.get(4)?,
        color: Color::new(row.get(16)?).unwrap_or_default(),
        at: row.get::<_, i64>(5)? as u64,
        text: row.get(6)?,
        mentions: mentions_from(row.get(17)?),
        image: picture(row)?,
        file: file(row)?,
        sticker: sticker(row)?,
        delivery,
        bot: row.get(19)?,
        command: command(row, 20)?,
        reply: reply(row, 22, 31)?,
        recalled: row.get::<_, Option<u8>>(29)?.map(recalled_from),
        live: false,
    })
}

/// The bot command of a line or a draft, from columns `at` and the next.
fn command(row: &Row, at: usize) -> rusqlite::Result<Option<Invoke>> {
    Ok(match (row.get(at)?, row.get(at + 1)?) {
        (Some(bot), Some(name)) => Some(Invoke {
            bot: UserId(bot),
            name,
        }),
        _ => None,
    })
}

/// The message a line or a draft replies to, from the seven columns `at`
/// on, `reply` to `reply_file`, and the column `sticker`.
fn reply(row: &Row, at: usize, sticker: usize) -> rusqlite::Result<Option<Quote>> {
    let Some(seq) = row.get::<_, Option<i64>>(at)? else {
        return Ok(None);
    };
    let said = match (row.get(at + 1)?, row.get(at + 2)?, row.get(at + 4)?) {
        (Some(from), Some(name), Some(text)) => Some(Excerpt {
            from: UserId(from),
            name,
            color: (row.get::<_, Option<u8>>(at + 3)?.and_then(Color::new)).unwrap_or_default(),
            text,
            picture: row.get::<_, Option<bool>>(at + 5)?.unwrap_or_default(),
            file: row.get(at + 6)?,
            sticker: row.get::<_, Option<bool>>(sticker)?.unwrap_or_default(),
        }),
        _ => None,
    };
    Ok(Some(Quote {
        seq: seq as u64,
        said,
    }))
}

/// A message's picture, from columns 9 to 12.
fn picture(row: &Row) -> rusqlite::Result<Option<Picture>> {
    let full = row.get::<_, Option<[u8; 32]>>(9)?;
    let thumb = row.get::<_, Option<[u8; 32]>>(10)?;
    let sides = (
        row.get::<_, Option<u16>>(11)?,
        row.get::<_, Option<u16>>(12)?,
    );
    Ok(match (full, thumb, sides) {
        (Some(full), Some(thumb), (Some(width), Some(height))) => Some(Picture {
            full: Hash(full),
            thumb: Hash(thumb),
            width,
            height,
        }),
        _ => None,
    })
}

/// A message's sticker, from column 30 and its sides in 11 and 12.
fn sticker(row: &Row) -> rusqlite::Result<Option<Sticker>> {
    let hash = row.get::<_, Option<[u8; 32]>>(30)?;
    let sides = (
        row.get::<_, Option<u16>>(11)?,
        row.get::<_, Option<u16>>(12)?,
    );
    Ok(match (hash, sides) {
        (Some(hash), (Some(width), Some(height))) => Some(Sticker {
            hash: Hash(hash),
            width,
            height,
        }),
        _ => None,
    })
}

/// A message's file, from columns 13 to 15.
fn file(row: &Row) -> rusqlite::Result<Option<ChatFile>> {
    let hash = row.get::<_, Option<[u8; 32]>>(13)?;
    let name = row.get::<_, Option<String>>(14)?;
    let size = row.get::<_, Option<u32>>(15)?;
    Ok(match (hash, name, size) {
        (Some(hash), Some(name), Some(size)) => Some(ChatFile {
            hash: Hash(hash),
            name,
            size,
        }),
        _ => None,
    })
}

/// Each mention as 36 bytes: the user's 32, then its start and end, each
/// two bytes little-endian. `None` for none.
fn mentions_to(mentions: &[Mention]) -> Option<Vec<u8>> {
    let bytes = mentions.iter().flat_map(|m| {
        let ends = [m.start.to_le_bytes(), m.end.to_le_bytes()];
        m.user.0.into_iter().chain(ends.into_iter().flatten())
    });
    (!mentions.is_empty()).then(|| bytes.collect())
}

/// What `mentions_to` wrote; bytes that hold no whole mention are none.
fn mentions_from(bytes: Option<Vec<u8>>) -> Vec<Mention> {
    let bytes = bytes.unwrap_or_default();
    (bytes.as_chunks::<36>().0.iter())
        .map(|m| Mention {
            user: UserId(m[..32].try_into().unwrap()),
            start: u16::from_le_bytes([m[32], m[33]]),
            end: u16::from_le_bytes([m[34], m[35]]),
        })
        .collect()
}

code_enum!(
    delivery_to, delivery_from, Delivery,
    0 => Delivery::Sent,
    1 => Delivery::Sending,
    2 => Delivery::Failed
    => Delivery::Failed
);

/// Whether the same step may be saved later. A failed read or write of the
/// disk is not one of these: a damaged page fails each try, and would hold
/// back every later step.
fn is_transient(err: &rusqlite::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked, DiskFull};
    matches!(
        err.sqlite_error_code(),
        Some(DatabaseBusy | DatabaseLocked | DiskFull)
    )
}

/// Takes out of the store at `path` what schema 7 added and all since, for
/// a test that opens an older one.
#[cfg(test)]
pub(crate) fn before_schema_7(path: &Path) {
    before_schema_8(path);
    let file = Connection::open(path).unwrap();
    for (table, column) in [
        ("server", "recalled"),
        ("message", "reply"),
        ("message", "reply_from"),
        ("message", "reply_name"),
        ("message", "reply_color"),
        ("message", "reply_text"),
        ("message", "reply_picture"),
        ("message", "reply_file"),
        ("message", "recalled"),
        ("message", "sticker"),
        ("message", "reply_sticker"),
    ] {
        let sql = format!("ALTER TABLE {table} DROP COLUMN {column}");
        file.execute_batch(&sql).unwrap();
    }
    for table in ["blob_message", "blob_face", "blob_set", "blob_mine"] {
        file.execute_batch(&format!("DROP TABLE {table}")).unwrap();
    }
}

/// As `before_schema_7`, what schema 8 added.
#[cfg(test)]
fn before_schema_8(path: &Path) {
    let file = Connection::open(path).unwrap();
    file.execute_batch("DROP TABLE draft").unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: UserId = UserId([1; 32]);

    /// The read table before schema 3, which named no identity, with one
    /// mark: Lobby of server 1 read up to 7.
    const READ_2: &str = "DROP TABLE read;
         CREATE TABLE read (
             server BLOB NOT NULL,
             channel INTEGER NOT NULL,
             seq INTEGER NOT NULL,
             PRIMARY KEY (server, channel)
         ) STRICT, WITHOUT ROWID;
         INSERT INTO read VALUES (zeroblob(32), 1, 7);";

    /// Each column of `table`: its name, type, NOT NULL and default.
    fn columns(db: &Connection, table: &str) -> Vec<(String, String, bool, Option<String>)> {
        let mut info = db.prepare("SELECT * FROM pragma_table_info(?1)").unwrap();
        let rows = info.query_map([table], |row| {
            Ok((row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        });
        rows.unwrap().map(Result::unwrap).collect()
    }

    fn saved(key: u8) -> Saved {
        Saved {
            key: ServerKey([key; 32]),
            addr: "a:1".into(),
            title: None,
            name: None,
            connect: false,
            invite: None,
            avatar: None,
            color: None,
            voice: true,
            recalled: 0,
        }
    }

    /// What is written reads back after a restart: a named server with
    /// its invite, avatar and this user's color there, an unnamed one,
    /// every setting, and a line with its picture and its author's color, a
    /// reply, a recalled one and a sticker that replies to one.
    #[test]
    fn what_is_written_reads_back_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let server = Saved {
            title: Some("西湖".into()),
            name: Some("杭州".into()),
            connect: true,
            invite: Some(Token([3; 16])),
            avatar: Some(Hash([4; 32])),
            color: Color::new(9),
            voice: false,
            recalled: 1_766_325_480_001,
            ..saved(1)
        };
        let prefs = Prefs {
            name: "Ann".into(),
            mic: Mic::SoundOff { was_muted: true },
            active: Some(server.key),
            input_device: Some("mic-usb".into()),
            output_device: Some("spk-dac".into()),
            denoise: false,
            echo_cancel: false,
            avatar: Some(Hash([5; 32])),
            transmit: Transmit::Key,
            threshold: Threshold::Level(-42),
            keys: {
                let mut keys = Bindings::default();
                keys.set(Hotkey::Talk, Some(Trigger::Button(Button::Back)));
                keys.set(Hotkey::Mute, Key::from_usage(0x68).map(Trigger::Key));
                keys.set(Hotkey::Deafen, Key::from_usage(0xE6).map(Trigger::Key));
                keys
            },
            cues: false,
            notify: false,
            availability: Availability::Busy,
            note: Some("写代码".into()),
            share_game: true,
            share_quality: ShareQuality::Original,
            share_fps: ShareFps::F120,
            share_bitrate: ShareBitrate::M16,
            share_volume: Volume {
                db: -9,
                muted: true,
            },
            share_sound: false,
        };
        let picture = Picture {
            full: Hash([1; 32]),
            thumb: Hash([2; 32]),
            width: 2048,
            height: 1536,
        };
        let line = Line {
            id: 1,
            seq: Some(7),
            say_id: SayId([7; 6]),
            author: UserId([2; 32]),
            name: "Bob".into(),
            color: Color::new(4).unwrap(),
            at: 1,
            text: "hi @Ann @林".into(),
            mentions: vec![
                Mention {
                    user: UserId([5; 32]),
                    start: 3,
                    end: 7,
                },
                Mention {
                    user: UserId([6; 32]),
                    start: 8,
                    end: 12,
                },
            ],
            image: Some(picture),
            file: None,
            delivery: Delivery::Sent,
            bot: false,
            command: None,
            reply: None,
            recalled: None,
            live: false,
            sticker: None,
        };
        let filed = Line {
            id: 2,
            mentions: Vec::new(),
            bot: true,
            image: None,
            file: Some(ChatFile {
                hash: Hash([3; 32]),
                name: "报告.pdf".into(),
                size: 12_345,
            }),
            ..line.clone()
        };
        let invoking = Line {
            id: 3,
            text: "/roll 2d20".into(),
            mentions: Vec::new(),
            image: None,
            command: Some(Invoke {
                bot: UserId([9; 32]),
                name: "roll".into(),
            }),
            at: 2,
            ..line.clone()
        };
        let replying = |id, said| Line {
            id,
            mentions: Vec::new(),
            image: None,
            reply: Some(Quote { seq: 7, said }),
            at: 3,
            ..line.clone()
        };
        let quoted = replying(
            4,
            Some(Excerpt {
                from: UserId([2; 32]),
                name: "Bob".into(),
                color: Color::new(4).unwrap(),
                text: String::new(),
                picture: true,
                sticker: false,
                file: Some("报告.pdf".into()),
            }),
        );
        let lost = replying(5, None);
        let mut recalled = Line {
            id: 6,
            at: 4,
            ..line.clone()
        };
        recalled.recall(RecalledBy::Admin);
        let sticking = Line {
            sticker: Some(Sticker {
                hash: Hash([8; 32]),
                width: 320,
                height: 180,
            }),
            text: String::new(),
            at: 5,
            ..replying(
                7,
                Some(Excerpt {
                    sticker: true,
                    picture: false,
                    file: None,
                    ..quoted.reply.clone().unwrap().said.unwrap()
                }),
            )
        };
        let rest = [&quoted, &lost, &recalled, &sticking].map(|l| Write::Line {
            server: server.key,
            channel: ChannelId(1),
            line: l.clone(),
        });
        let writes = [
            Write::Server(server.clone()),
            Write::Server(saved(2)),
            Write::Settings(prefs.clone()),
            Write::Line {
                server: server.key,
                channel: ChannelId(1),
                line: invoking.clone(),
            },
            Write::Line {
                server: server.key,
                channel: ChannelId(1),
                line: line.clone(),
            },
            Write::Line {
                server: server.key,
                channel: ChannelId(1),
                line: filed.clone(),
            },
        ];
        let mut store = Store::open(&path, ME).unwrap();
        store.write(writes.iter().chain(&rest)).unwrap();
        drop(store);
        let kept = Store::open(&path, ME).unwrap().load(ME).unwrap();
        let lobby = |line| (server.key, ChannelId(1), line);
        let lines = [line, filed, invoking, quoted, lost, recalled, sticking];
        assert_eq!(kept.lines, lines.map(lobby));
        assert_eq!(kept.servers, [server, saved(2)]);
        assert_eq!(kept.prefs, prefs);
        assert_eq!(kept.next_line, 8);
    }

    /// A schema 1 store, from before echo cancellation, availability,
    /// leaving voice, the mute and deafen keys, read marks by identity and
    /// the bot mark, keeps its servers, settings and the lines the server
    /// has not taken, turns echo
    /// cancellation on, shows this user online with no note and in each
    /// server's voice, marks no line a bot's, and ends with a new store's
    /// columns.
    #[test]
    fn a_schema_1_store_keeps_its_data_and_cancels_echo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let prefs = Prefs {
            name: "Ann".into(),
            denoise: false,
            echo_cancel: false,
            availability: Availability::Busy,
            note: Some("忙".into()),
            ..Prefs::default()
        };
        // A line the server has not taken: schema 5 drops the server's.
        let line = Line {
            id: 1,
            seq: None,
            say_id: SayId([7; 6]),
            author: ME,
            name: "Ann".into(),
            color: Color::new(4).unwrap(),
            at: 1,
            text: "hi".into(),
            mentions: Vec::new(),
            image: None,
            file: None,
            delivery: Delivery::Failed,
            bot: false,
            command: None,
            reply: None,
            recalled: None,
            live: false,
            sticker: None,
        };
        let out = Saved {
            voice: false,
            ..saved(1)
        };
        let writes = [
            Write::Server(out),
            Write::Settings(prefs.clone()),
            Write::Line {
                server: saved(1).key,
                channel: ChannelId(1),
                line: line.clone(),
            },
        ];
        Store::open(&path, ME).unwrap().write(&writes).unwrap();
        let tables =
            |db: &Connection| ["server", "setting", "message", "read"].map(|t| columns(db, t));
        let new = tables(&Connection::open(&path).unwrap());
        before_schema_7(&path);
        let file = Connection::open(&path).unwrap();
        file.execute_batch(&format!(
            "ALTER TABLE setting DROP COLUMN echo_cancel;
             ALTER TABLE setting DROP COLUMN availability;
             ALTER TABLE setting DROP COLUMN note;
             ALTER TABLE setting DROP COLUMN mute_key;
             ALTER TABLE setting DROP COLUMN deafen_key;
             ALTER TABLE setting DROP COLUMN share_game;
             ALTER TABLE server DROP COLUMN voice;
             ALTER TABLE message DROP COLUMN bot;
             ALTER TABLE message DROP COLUMN command_bot;
             ALTER TABLE message DROP COLUMN command_name;
             {READ_2}
             DROP TABLE presence;
             PRAGMA user_version = 1;"
        ))
        .unwrap();
        drop(file);

        let kept = Store::open(&path, ME).unwrap().load(ME).unwrap();
        assert_eq!(kept.servers, [saved(1)]);
        assert_eq!(kept.lines, [(saved(1).key, ChannelId(1), line)]);
        let on = Prefs {
            echo_cancel: true,
            availability: Availability::Online,
            note: None,
            ..prefs
        };
        assert_eq!(kept.prefs, on);
        let file = Connection::open(&path).unwrap();
        let version: i32 = file
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, VERSION);
        assert_eq!(tables(&file), new);
    }

    /// A schema 2 store, from before the mute and deafen keys, availability,
    /// leaving voice and the bot mark, keeps its talk key and binds neither, shows this
    /// user online and in each server's voice; its read marks become those
    /// of the identity that opens it. A copy of it as it was stays beside it
    /// under a name that says its schema; a store already up to date
    /// makes none.
    #[test]
    fn a_schema_2_store_keeps_its_talk_key_and_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let mut keys = Bindings::default();
        keys.set(Hotkey::Talk, Some(Trigger::Button(Button::Back)));
        let prefs = Prefs {
            name: "Ann".into(),
            keys,
            ..Prefs::default()
        };
        let out = Saved {
            voice: false,
            ..saved(1)
        };
        let busy = Prefs {
            availability: Availability::Busy,
            ..prefs.clone()
        };
        let writes = [Write::Server(out), Write::Settings(busy)];
        Store::open(&path, ME).unwrap().write(&writes).unwrap();
        before_schema_7(&path);
        let file = Connection::open(&path).unwrap();
        file.execute_batch(&format!(
            "ALTER TABLE setting DROP COLUMN availability;
             ALTER TABLE setting DROP COLUMN note;
             ALTER TABLE setting DROP COLUMN mute_key;
             ALTER TABLE setting DROP COLUMN deafen_key;
             ALTER TABLE setting DROP COLUMN share_game;
             ALTER TABLE server DROP COLUMN voice;
             ALTER TABLE message DROP COLUMN bot;
             ALTER TABLE message DROP COLUMN command_bot;
             ALTER TABLE message DROP COLUMN command_name;
             {READ_2}
             DROP TABLE presence;
             PRAGMA user_version = 2;"
        ))
        .unwrap();
        drop(file);

        let store = Store::open(&path, ME).unwrap();
        let kept = store.load(ME).unwrap();
        assert_eq!((kept.servers, kept.prefs), (vec![saved(1)], prefs));
        let lobby = (ServerKey([0; 32]), ChannelId(1), 7);
        assert_eq!(kept.reads, [lobby]);
        assert_eq!(store.load(UserId([2; 32])).unwrap().reads, []);
        drop(store);
        let copy = dir.path().join(format!("{STORE_FILE}.schema-2.bak"));
        let copy = Connection::open(copy).unwrap();
        let version: i32 = copy
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        let talk_key: i64 =
            (copy.query_row("SELECT talk_key FROM setting", [], |r| r.get(0))).unwrap();
        assert_eq!((version, talk_key), (2, BUTTON + 4));
        drop(copy);
        let files = || std::fs::read_dir(dir.path()).unwrap().count();
        let before = files();
        drop(Store::open(&path, ME).unwrap());
        assert_eq!(files(), before, "an up-to-date store makes no copy");
    }

    /// The schema 2 tables exactly as Howl 0.1.4 creates them, with one row
    /// in each: server 1 under the key of zeros, the talk key on the back
    /// button, a volume, a line, and Lobby read up to 7.
    const SCHEMA_2: &str = "BEGIN;
         CREATE TABLE server (
             id INTEGER PRIMARY KEY,
             key BLOB NOT NULL UNIQUE,
             addr TEXT NOT NULL,
             label TEXT NOT NULL,
             name TEXT,
             connect INTEGER NOT NULL,
             invite BLOB,
             avatar BLOB,
             color INTEGER
         ) STRICT;
         CREATE TABLE setting (
             id INTEGER PRIMARY KEY CHECK (id = 0),
             name TEXT NOT NULL,
             mic INTEGER NOT NULL,
             active BLOB,
             input_device TEXT,
             output_device TEXT,
             denoise INTEGER NOT NULL,
             avatar BLOB,
             transmit INTEGER NOT NULL,
             talk_key INTEGER,
             cues INTEGER NOT NULL,
             notify INTEGER NOT NULL,
             share_quality INTEGER NOT NULL DEFAULT 1080,
             share_db INTEGER NOT NULL DEFAULT 0,
             share_muted INTEGER NOT NULL DEFAULT 0,
             share_sound INTEGER NOT NULL DEFAULT 1,
             threshold INTEGER,
             share_fps INTEGER NOT NULL DEFAULT 60,
             share_bitrate INTEGER NOT NULL DEFAULT 0,
             echo_cancel INTEGER NOT NULL DEFAULT 1
         ) STRICT;
         CREATE TABLE volume (
             user BLOB PRIMARY KEY,
             db INTEGER NOT NULL,
             muted INTEGER NOT NULL
         ) STRICT;
         CREATE TABLE message (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             seq INTEGER,
             server BLOB NOT NULL,
             channel INTEGER NOT NULL,
             author BLOB NOT NULL,
             name TEXT NOT NULL,
             at INTEGER NOT NULL,
             text TEXT NOT NULL,
             delivery INTEGER NOT NULL,
             image BLOB,
             thumb BLOB,
             width INTEGER,
             height INTEGER,
             file BLOB,
             file_name TEXT,
             file_size INTEGER,
             color INTEGER NOT NULL DEFAULT 0,
             mentions BLOB,
             say_id BLOB NOT NULL
         ) STRICT;
         CREATE TABLE read (
             server BLOB NOT NULL,
             channel INTEGER NOT NULL,
             seq INTEGER NOT NULL,
             PRIMARY KEY (server, channel)
         ) STRICT, WITHOUT ROWID;
         INSERT INTO server VALUES (1, zeroblob(32), 'a:1', '', NULL, 1, NULL, NULL, NULL);
         INSERT INTO setting (id, name, mic, denoise, transmit, talk_key, cues, notify)
             VALUES (0, 'Ann', 0, 1, 0, 260, 1, 1);
         INSERT INTO volume VALUES (zeroblob(32), -6, 0);
         INSERT INTO message (seq, server, channel, author, name, at, text, delivery, say_id)
             VALUES (NULL, zeroblob(32), 1, zeroblob(32), 'Ann', 1, 'hi', 2, zeroblob(6));
         INSERT INTO read VALUES (zeroblob(32), 1, 7);
         PRAGMA user_version = 2;
         COMMIT;";

    /// A store that Howl 0.1.4 wrote moves up to date in one step with
    /// one copy: every table ends as a new store's, each row stays, the
    /// user is online and in the server's voice with only the talk key
    /// bound, the line is no bot's and invokes no command, and the read
    /// mark becomes the opening identity's.
    #[test]
    fn a_store_from_0_1_4_moves_up_with_one_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        Connection::open(&path)
            .unwrap()
            .execute_batch(SCHEMA_2)
            .unwrap();

        let store = Store::open(&path, ME).unwrap();
        let kept = store.load(ME).unwrap();
        let tables = ["server", "setting", "volume", "message", "read", "presence"];
        let fresh = Store::open(":memory:".as_ref(), ME).unwrap();
        for table in tables {
            assert_eq!(
                columns(&store.db, table),
                columns(&fresh.db, table),
                "{table}"
            );
        }
        let server = Saved {
            connect: true,
            ..Saved::new(ServerKey([0; 32]), "a:1".into())
        };
        assert_eq!(kept.servers, [server]);
        let mut keys = Bindings::default();
        keys.set(Hotkey::Talk, key_from(BUTTON + 4));
        let prefs = Prefs {
            name: "Ann".into(),
            keys,
            ..Prefs::default()
        };
        assert_eq!(kept.prefs, prefs);
        assert_eq!(kept.volumes.len(), 1);
        assert_eq!(kept.lines.len(), 1);
        assert!(
            !kept.lines[0].2.bot,
            "a line from before the bot mark is no bot's"
        );
        assert_eq!(kept.lines[0].2.command, None);
        assert_eq!(kept.reads, [(ServerKey([0; 32]), ChannelId(1), 7)]);
        assert_eq!(store.load(UserId([2; 32])).unwrap().reads, []);
        let version: i32 = (store.db)
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, VERSION);
        drop(store);

        let copies: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".bak"))
            .collect();
        assert_eq!(copies, [format!("{STORE_FILE}.schema-2.bak")]);
    }

    /// A schema 3 store, as Howl 0.1.5 left it, keeps this user's lines
    /// the server has not taken, each of no command, and a copy of itself;
    /// it ends with a new store's columns.
    #[test]
    fn a_schema_3_store_keeps_its_lines_of_no_command() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let line = Line {
            id: 1,
            seq: None,
            say_id: SayId([7; 6]),
            author: ME,
            name: "Ann".into(),
            color: Color::new(4).unwrap(),
            at: 1,
            text: "/roll".into(),
            mentions: Vec::new(),
            image: None,
            file: None,
            delivery: Delivery::Failed,
            bot: false,
            command: None,
            reply: None,
            recalled: None,
            live: false,
            sticker: None,
        };
        let write = Write::Line {
            server: saved(1).key,
            channel: ChannelId(1),
            line: line.clone(),
        };
        let writes = [Write::Server(saved(1)), write];
        Store::open(&path, ME).unwrap().write(&writes).unwrap();
        let new = columns(&Connection::open(&path).unwrap(), "message");
        before_schema_7(&path);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "ALTER TABLE setting DROP COLUMN share_game;
                 ALTER TABLE message DROP COLUMN command_bot;
                 ALTER TABLE message DROP COLUMN command_name;
                 DROP TABLE presence;
                 PRAGMA user_version = 3;",
            )
            .unwrap();

        let store = Store::open(&path, ME).unwrap();
        let kept = store.load(ME).unwrap();
        assert_eq!(kept.lines, [(saved(1).key, ChannelId(1), line)]);
        assert_eq!(columns(&store.db, "message"), new);
        drop(store);
        let copy = dir.path().join(format!("{STORE_FILE}.schema-3.bak"));
        assert!(copy.exists());
    }

    /// A presence line reads back as written, offline as no spot; a later
    /// write of its seq replaces it, and it goes alone or with its server.
    #[test]
    fn presence_lines_read_back_and_go_with_their_server() {
        let mut store = Store::open(":memory:".as_ref(), ME).unwrap();
        let line = |seq, to| Presence {
            seq,
            user: UserId([2; 32]),
            name: "阿青".into(),
            color: Color::new(3).unwrap(),
            at: 1_700_000_000_000 + seq,
            from: Some(Spot {
                channel: ChannelId(1),
                voice: false,
            }),
            to,
        };
        let side = Some(Spot {
            channel: ChannelId(2),
            voice: true,
        });
        let write = |server: u8, channel, presence| Write::Presence {
            server: saved(server).key,
            channel: ChannelId(channel),
            presence,
        };
        let writes = [
            Write::Server(saved(1)),
            Write::Server(saved(2)),
            write(1, 1, line(5, None)),
            write(1, 2, line(6, side)),
            write(1, 2, line(6, side)),
            write(2, 1, line(5, side)),
            write(1, 1, line(7, None)),
        ];
        store.write(&writes).unwrap();
        let kept = |store: &Store| -> Vec<_> {
            (store.load(ME).unwrap().events.into_iter())
                .map(|(s, c, e)| (s.0[0], c.0, e))
                .collect()
        };
        assert_eq!(
            kept(&store),
            [
                (1, 1, line(5, None)),
                (1, 1, line(7, None)),
                (1, 2, line(6, side)),
                (2, 1, line(5, side)),
            ]
        );
        let gone = Write::RemovePresence {
            server: saved(1).key,
            seq: 7,
        };
        store
            .write(&[gone, Write::RemoveServer(saved(2).key)])
            .unwrap();
        assert_eq!(kept(&store), [(1, 1, line(5, None)), (1, 2, line(6, side))]);
    }

    /// A schema 4 store, as Howl 0.1.6 left it, keeps a copy of itself and
    /// ends as a new store with no presence line. It drops the server's
    /// lines, which may miss presence lines between them, and keeps this
    /// user's lines the server has not taken and the read marks: a server
    /// upgraded before this client brings the lines back whole.
    #[test]
    fn a_schema_4_store_drops_the_servers_lines_and_gets_presence_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let line = Line {
            id: 1,
            seq: Some(7),
            say_id: SayId([7; 6]),
            author: UserId([2; 32]),
            name: "Bob".into(),
            color: Color::new(4).unwrap(),
            at: 1,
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
        };
        let failed = Line {
            id: 2,
            seq: None,
            say_id: SayId([8; 6]),
            author: ME,
            delivery: Delivery::Failed,
            ..line.clone()
        };
        let write = |line: &Line| Write::Line {
            server: saved(1).key,
            channel: ChannelId(1),
            line: line.clone(),
        };
        let read = Write::Read {
            user: ME,
            server: saved(1).key,
            channel: ChannelId(1),
            seq: 7,
        };
        let writes = [Write::Server(saved(1)), write(&line), write(&failed), read];
        Store::open(&path, ME).unwrap().write(&writes).unwrap();
        let new = columns(&Connection::open(&path).unwrap(), "presence");
        before_schema_7(&path);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "ALTER TABLE setting DROP COLUMN share_game;
                 DROP TABLE presence;
                 PRAGMA user_version = 4;",
            )
            .unwrap();

        let store = Store::open(&path, ME).unwrap();
        let kept = store.load(ME).unwrap();
        assert_eq!(kept.lines, [(saved(1).key, ChannelId(1), failed)]);
        assert_eq!(kept.reads, [(saved(1).key, ChannelId(1), 7)]);
        assert!(kept.events.is_empty());
        assert_eq!(columns(&store.db, "presence"), new);
        drop(store);
        let copy = dir.path().join(format!("{STORE_FILE}.schema-4.bak"));
        assert!(copy.exists());
    }

    /// A schema 5 store, from before the game played, keeps its settings
    /// and shows no one the game.
    #[test]
    fn a_schema_5_store_shares_no_game() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let shared = Prefs {
            name: "Ann".into(),
            cues: false,
            share_game: true,
            ..Prefs::default()
        };
        let writes = [Write::Settings(shared.clone())];
        Store::open(&path, ME).unwrap().write(&writes).unwrap();
        let new = columns(&Connection::open(&path).unwrap(), "setting");
        before_schema_7(&path);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "ALTER TABLE setting DROP COLUMN share_game;
                 PRAGMA user_version = 5;",
            )
            .unwrap();

        let store = Store::open(&path, ME).unwrap();
        let kept = Prefs {
            share_game: false,
            ..shared
        };
        assert_eq!(store.load(ME).unwrap().prefs, kept);
        assert_eq!(columns(&store.db, "setting"), new);
        assert!(!Prefs::default().share_game, "a new user's too");
    }

    /// A schema 6 store, from before replies and recalls, keeps a copy of
    /// itself, this user's lines the server has not taken and the read
    /// marks. The server's lines go: one of them may be recalled by now.
    #[test]
    fn a_schema_6_store_drops_the_servers_lines_and_knows_no_recall() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let failed = Line {
            id: 2,
            seq: None,
            say_id: SayId([8; 6]),
            author: ME,
            name: "Ann".into(),
            color: Color::new(4).unwrap(),
            at: 1,
            text: "hi".into(),
            mentions: Vec::new(),
            image: None,
            file: None,
            delivery: Delivery::Failed,
            bot: false,
            command: None,
            reply: None,
            recalled: None,
            live: false,
            sticker: None,
        };
        let sent = Line {
            id: 1,
            seq: Some(7),
            delivery: Delivery::Sent,
            ..failed.clone()
        };
        let (server, channel) = (saved(1).key, ChannelId(1));
        let write = |line: &Line| Write::Line {
            server,
            channel,
            line: line.clone(),
        };
        let presence = Presence {
            seq: 8,
            user: ME,
            name: "Ann".into(),
            color: Color::default(),
            at: 1,
            from: None,
            to: None,
        };
        let writes = [
            Write::Server(saved(1)),
            write(&sent),
            write(&failed),
            Write::Presence {
                server,
                channel,
                presence,
            },
            Write::Read {
                user: ME,
                server,
                channel,
                seq: 7,
            },
        ];
        Store::open(&path, ME).unwrap().write(&writes).unwrap();
        before_schema_7(&path);
        let file = Connection::open(&path).unwrap();
        file.pragma_update(None, "user_version", 6).unwrap();
        drop(file);

        let store = Store::open(&path, ME).unwrap();
        let kept = store.load(ME).unwrap();
        assert_eq!(kept.servers, [saved(1)]);
        assert_eq!(kept.lines, [(server, channel, failed)]);
        assert_eq!(kept.reads, [(server, channel, 7)]);
        assert!(kept.events.is_empty(), "a gap would show in no tail");
        let fresh = Store::open(":memory:".as_ref(), ME).unwrap();
        for table in [
            "server",
            "message",
            "blob_message",
            "blob_face",
            "blob_set",
            "blob_mine",
        ] {
            assert_eq!(columns(&store.db, table), columns(&fresh.db, table));
        }
        let copy = dir.path().join(format!("{STORE_FILE}.schema-6.bak"));
        assert!(copy.exists());
    }

    /// A schema 7 store, from before drafts were kept, loses nothing and
    /// takes drafts.
    #[test]
    fn a_schema_7_store_keeps_its_data_and_takes_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let (server, channel) = (saved(1).key, ChannelId(1));
        let line = Line {
            id: 1,
            seq: Some(7),
            say_id: SayId([8; 6]),
            author: ME,
            name: "Ann".into(),
            color: Color::new(4).unwrap(),
            at: 1,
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
        };
        let prefs = Prefs {
            name: "Ann".into(),
            ..Prefs::default()
        };
        let writes = [
            Write::Server(saved(1)),
            Write::Settings(prefs.clone()),
            Write::Line {
                server,
                channel,
                line: line.clone(),
            },
            Write::Read {
                user: ME,
                server,
                channel,
                seq: 7,
            },
        ];
        Store::open(&path, ME).unwrap().write(&writes).unwrap();
        before_schema_8(&path);
        let file = Connection::open(&path).unwrap();
        file.pragma_update(None, "user_version", 7).unwrap();
        drop(file);

        let mut store = Store::open(&path, ME).unwrap();
        let kept = store.load(ME).unwrap();
        assert_eq!(kept.servers, [saved(1)]);
        assert_eq!(kept.prefs, prefs);
        assert_eq!(kept.lines, [(server, channel, line)]);
        assert_eq!(kept.reads, [(server, channel, 7)]);
        assert_eq!(kept.drafts, []);
        let fresh = Store::open(":memory:".as_ref(), ME).unwrap();
        assert_eq!(columns(&store.db, "draft"), columns(&fresh.db, "draft"));
        let draft = Draft {
            text: "later".into(),
            command: None,
            reply: None,
        };
        let write = Write::Draft {
            server,
            channel,
            draft: Some(draft.clone()),
        };
        store.write(&[write]).unwrap();
        assert_eq!(store.load(ME).unwrap().drafts, [(server, channel, draft)]);
        let copy = dir.path().join(format!("{STORE_FILE}.schema-7.bak"));
        assert!(copy.exists());
    }

    /// Each draft reads back whole, a later one of its channel takes its
    /// place, and it goes alone or with its server.
    #[test]
    fn drafts_read_back_and_go_with_their_server() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let mut store = Store::open(&path, ME).unwrap();
        let write = |server: u8, channel, draft: Option<&Draft>| Write::Draft {
            server: ServerKey([server; 32]),
            channel: ChannelId(channel),
            draft: draft.cloned(),
        };
        let text = Draft {
            text: " 第一行\n第二行 ".into(),
            command: None,
            reply: None,
        };
        let whole = Draft {
            text: "/roll 2d20".into(),
            command: Some(Invoke {
                bot: UserId([9; 32]),
                name: "roll".into(),
            }),
            reply: Some(Quote {
                seq: 7,
                said: Some(Excerpt {
                    from: UserId([2; 32]),
                    name: "Bob".into(),
                    color: Color::new(4).unwrap(),
                    text: "骰子".into(),
                    picture: true,
                    sticker: true,
                    file: Some("报告.pdf".into()),
                }),
            }),
        };
        let reply = Draft {
            text: String::new(),
            command: None,
            ..whole.clone()
        };
        let writes = [
            Write::Server(saved(1)),
            Write::Server(saved(2)),
            write(1, 1, Some(&text)),
            write(1, 1, Some(&whole)),
            write(1, 2, Some(&reply)),
            write(2, 1, Some(&text)),
        ];
        store.write(&writes).unwrap();
        drop(store);
        let mut store = Store::open(&path, ME).unwrap();
        let drafts = |store: &Store| store.load(ME).unwrap().drafts;
        let (one, two) = (ServerKey([1; 32]), ServerKey([2; 32]));
        assert_eq!(
            drafts(&store),
            [
                (one, ChannelId(1), whole),
                (one, ChannelId(2), reply.clone()),
                (two, ChannelId(1), text.clone())
            ]
        );
        store.write(&[write(1, 1, None)]).unwrap();
        assert_eq!(
            drafts(&store),
            [
                (one, ChannelId(2), reply),
                (two, ChannelId(1), text.clone())
            ]
        );
        store.write(&[Write::RemoveServer(one)]).unwrap();
        assert_eq!(drafts(&store), [(two, ChannelId(1), text)]);
    }

    /// A read mark is its identity's: another identity loads none of it,
    /// so an import never shows or sends the old identity's marks.
    #[test]
    fn a_read_mark_of_another_identity_does_not_load() {
        let other = UserId([2; 32]);
        let mut store = Store::open(":memory:".as_ref(), ME).unwrap();
        let read = |user, seq| Write::Read {
            user,
            server: ServerKey([1; 32]),
            channel: ChannelId(1),
            seq,
        };
        store.write(&[read(ME, 100), read(other, 20)]).unwrap();
        let reads = |user| store.load(user).unwrap().reads;
        assert_eq!(reads(other), [(ServerKey([1; 32]), ChannelId(1), 20)]);
        assert_eq!(reads(ME), [(ServerKey([1; 32]), ChannelId(1), 100)]);
    }

    /// A threshold out of range, such as from a hand edit, loads within it.
    #[test]
    fn a_threshold_out_of_range_loads_within_it() {
        let mut store = Store::open(":memory:".as_ref(), ME).unwrap();
        store.write(&[Write::Settings(Prefs::default())]).unwrap();
        let load = |db: Option<i64>| {
            let set = "UPDATE setting SET threshold = ?1";
            store.db.execute(set, [db]).unwrap();
            store.load(ME).unwrap().prefs.threshold
        };
        assert_eq!(load(None), Threshold::Auto);
        assert_eq!(load(Some(-30)), Threshold::Level(-30));
        assert_eq!(load(Some(-1000)), Threshold::Level(LEVEL_FLOOR));
        assert_eq!(load(Some(12)), Threshold::Level(0));
    }

    /// A share quality no choice has loads as the default.
    #[test]
    fn a_share_quality_no_choice_has_loads_as_the_default() {
        let mut store = Store::open(":memory:".as_ref(), ME).unwrap();
        store.write(&[Write::Settings(Prefs::default())]).unwrap();
        let load = |lines: i64| {
            let set = "UPDATE setting SET share_quality = ?1";
            store.db.execute(set, [lines]).unwrap();
            store.load(ME).unwrap().prefs.share_quality
        };
        assert_eq!(load(0), ShareQuality::Original);
        assert_eq!(load(720), ShareQuality::P720);
        for bad in [1, 480, 4320, -1] {
            assert_eq!(load(bad), ShareQuality::P1080, "{bad}");
        }
    }

    /// So are a frame rate and a bitrate no choice has.
    #[test]
    fn a_share_frame_rate_or_bitrate_no_choice_has_loads_as_the_default() {
        let mut store = Store::open(":memory:".as_ref(), ME).unwrap();
        store.write(&[Write::Settings(Prefs::default())]).unwrap();
        let load = |fps: i64, mbps: i64| {
            let set = "UPDATE setting SET share_fps = ?1, share_bitrate = ?2";
            store.db.execute(set, [fps, mbps]).unwrap();
            let prefs = store.load(ME).unwrap().prefs;
            (prefs.share_fps, prefs.share_bitrate)
        };
        assert_eq!(load(30, 4), (ShareFps::F30, ShareBitrate::M4));
        assert_eq!(load(15, 0), (ShareFps::F15, ShareBitrate::Auto));
        for (fps, mbps) in [(0, 1), (90, 100), (-1, -1)] {
            assert_eq!(load(fps, mbps), (ShareFps::F60, ShareBitrate::Auto));
        }
    }

    /// Any other file is refused by its name and left as it was: tables
    /// with no version are another program's, a negative version is no
    /// store's, and a higher one is a later client's.
    #[test]
    fn a_file_of_another_schema_is_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let file = Connection::open(&path).unwrap();
        file.execute_batch("CREATE TABLE note (text TEXT)").unwrap();
        let schema = |file: &Connection| -> (i32, String) {
            let version = file.pragma_query_value(None, "user_version", |row| row.get(0));
            let sql = "SELECT group_concat(name) FROM sqlite_schema";
            let names = file.query_row(sql, [], |row| row.get(0));
            (version.unwrap(), names.unwrap())
        };
        for other in [0, -1, VERSION + 1] {
            file.pragma_update(None, "user_version", other).unwrap();
            let e = Store::open(&path, ME).err().unwrap();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData);
            assert!(e.to_string().contains(&path.display().to_string()), "{e}");
            assert_eq!(NewerStore::of(&e).is_some(), other > VERSION, "{e}");
            assert_eq!(schema(&file), (other, "note".into()), "left as it was");
        }
    }

    /// The copy a migration made holds a server's chat and what was recalled
    /// since: it goes with the server, with its chat as the server is
    /// trusted again, and on its own after `COPY_KEPT`.
    #[test]
    fn a_copy_goes_with_a_servers_chat_and_in_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let copy = |days: u64| {
            let bak = dir.path().join(format!("{STORE_FILE}.schema-6.bak"));
            let file = std::fs::File::create(&bak).unwrap();
            let age = Duration::from_secs(days * 24 * 60 * 60);
            file.set_modified(std::time::SystemTime::now() - age)
                .unwrap();
            bak
        };
        let bak = copy(13);
        let mut store = Store::open(&path, ME).unwrap();
        assert!(bak.exists());
        let (a, b) = (ServerKey([1; 32]), ServerKey([2; 32]));
        store.write(&[Write::Server(saved(1))]).unwrap();
        assert!(bak.exists(), "nothing went");
        store.write(&[Write::Rekey { old: a, new: b }]).unwrap();
        assert!(!bak.exists());
        copy(0);
        store.write(&[Write::RemoveServer(b)]).unwrap();
        assert!(!bak.exists());
        drop(store);
        copy(15);
        drop(Store::open(&path, ME).unwrap());
        assert!(!bak.exists());
    }

    /// One step's changes land together or not at all: a server is never
    /// gone while its chat stays.
    #[test]
    fn a_batch_that_fails_changes_nothing() {
        let mut store = Store::open(":memory:".as_ref(), ME).unwrap();
        let line = Line {
            id: 1,
            seq: Some(1),
            say_id: SayId([1; 6]),
            author: UserId([2; 32]),
            name: "Bob".into(),
            color: Color::new(4).unwrap(),
            at: 1,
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
        };
        let server = ServerKey([1; 32]);
        let channel = ChannelId(1);
        let add = [
            Write::Server(saved(1)),
            Write::Line {
                server,
                channel,
                line,
            },
        ];
        store.write(&add).unwrap();
        store
            .db
            .execute_batch(
                "CREATE TRIGGER keep BEFORE DELETE ON message
                 BEGIN SELECT RAISE(ABORT, 'kept'); END;",
            )
            .unwrap();
        let batch = [Write::Server(saved(2)), Write::RemoveServer(server)];
        assert!(store.write(&batch).is_err());
        let kept = store.load(ME).unwrap();
        assert_eq!((kept.servers.len(), kept.lines.len()), (1, 1));
    }

    /// Steps written together that fail cost only the step that fails.
    #[test]
    fn a_step_that_fails_loses_no_other() {
        let mut store = Store::open(":memory:".as_ref(), ME).unwrap();
        (store.db)
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON volume
                 BEGIN SELECT RAISE(ABORT, 'no volume'); END;",
            )
            .unwrap();
        let settings = |name: &str| {
            Write::Settings(Prefs {
                name: name.into(),
                mic: Mic::Muted,
                ..Prefs::default()
            })
        };
        let volume = Volume {
            db: 6,
            muted: false,
        };
        let deferred = store.save_or_defer(vec![
            vec![settings("Ann")],
            vec![Write::Volume(UserId([2; 32]), Some(volume))],
            vec![Write::Server(saved(1)), settings("Bob")],
        ]);
        assert!(deferred.is_empty());
        let kept = store.load(ME).unwrap();
        assert_eq!(
            (kept.prefs.name.as_str(), kept.prefs.mic),
            ("Bob", Mic::Muted)
        );
        assert_eq!((kept.servers.len(), kept.volumes.len()), (1, 0));
    }

    /// A device id stored empty loads as the system default, as the action
    /// that sets it takes it.
    #[test]
    fn an_empty_device_id_loads_as_the_system_default() {
        let mut store = Store::open(":memory:".as_ref(), ME).unwrap();
        let empty = Write::Settings(Prefs {
            name: "Ann".into(),
            input_device: Some(String::new()),
            output_device: Some(String::new()),
            ..Prefs::default()
        });
        store.write(&[empty]).unwrap();
        let kept = store.load(ME).unwrap();
        assert_eq!(
            (kept.prefs.input_device, kept.prefs.output_device),
            (None, None)
        );
    }

    /// A volume set back to the default is no longer kept.
    #[test]
    fn a_volume_back_at_the_default_is_forgotten() {
        let mut store = Store::open(":memory:".as_ref(), ME).unwrap();
        let user = UserId([2; 32]);
        let loud = Volume {
            db: 6,
            muted: false,
        };
        store.write(&[Write::Volume(user, Some(loud))]).unwrap();
        store.write(&[Write::Volume(user, None)]).unwrap();
        assert!(store.load(ME).unwrap().volumes.is_empty());
    }

    #[test]
    fn a_volume_out_of_range_loads_clamped() {
        let store = Store::open(":memory:".as_ref(), ME).unwrap();
        for (user, db) in [(1u8, 100), (2, -1000)] {
            let row = params![[user; 32], db, false];
            (store.db)
                .execute("INSERT INTO volume VALUES (?1, ?2, ?3)", row)
                .unwrap();
        }
        let mut dbs: Vec<_> = store
            .load(ME)
            .unwrap()
            .volumes
            .iter()
            .map(|v| v.1.db)
            .collect();
        dbs.sort();
        assert_eq!(dbs, [MIN_DB, MAX_DB]);
    }

    /// A stored key no binding could make loads as none, and a key that
    /// a hand edit stored twice binds one hotkey, the last.
    #[test]
    fn a_key_no_binding_could_make_loads_as_none() {
        let mut store = Store::open(":memory:".as_ref(), ME).unwrap();
        store.write(&[Write::Settings(Prefs::default())]).unwrap();
        let columns = [
            (Hotkey::Talk, "talk_key"),
            (Hotkey::Mute, "mute_key"),
            (Hotkey::Deafen, "deafen_key"),
        ];
        for (hotkey, column) in columns {
            let load = |code: i64| {
                let set = format!("UPDATE setting SET {column} = ?1");
                store.db.execute(&set, [code]).unwrap();
                store.load(ME).unwrap().prefs.keys.get(hotkey)
            };
            assert_eq!(load(0x68), Key::from_usage(0x68).map(Trigger::Key));
            assert_eq!(load(0x105), Some(Trigger::Button(Button::Forward)));
            for bad in [0x29, 0x48, 0x03, 0xE8, 0x101, 0x106, -1, i64::MAX] {
                assert_eq!(load(bad), None, "{column} {bad:#x}");
            }
        }
        let twice = "UPDATE setting SET talk_key = 0x68, mute_key = 0x68, deafen_key = NULL";
        store.db.execute(twice, []).unwrap();
        let keys = store.load(ME).unwrap().prefs.keys;
        assert_eq!(
            keys.hotkey(Trigger::Key(Key::from_usage(0x68).unwrap())),
            Some(Hotkey::Mute)
        );
        assert_eq!(keys.get(Hotkey::Talk), None);
    }

    /// Nothing of what came while the disk was full is lost once it has
    /// room: a recall takes the text it recalled, and the number that tells
    /// the server so never goes to the disk without it.
    #[test]
    fn a_full_disk_holds_the_steps_until_it_has_room() {
        let mut store = Store::open(":memory:".as_ref(), ME).unwrap();
        let server = ServerKey([1; 32]);
        let line = |id: i64, text: String, recalled| Write::Line {
            server,
            channel: ChannelId(1),
            line: Line {
                id,
                seq: Some(id as u64),
                say_id: SayId([id as u8; 6]),
                author: UserId([2; 32]),
                name: "Bob".into(),
                color: Color::default(),
                at: id as u64,
                text,
                mentions: Vec::new(),
                image: None,
                file: None,
                delivery: Delivery::Sent,
                bot: false,
                command: None,
                reply: None,
                recalled,
                live: false,
                sticker: None,
            },
        };
        let at = |recalled, connect| {
            Write::Server(Saved {
                recalled,
                connect,
                ..saved(1)
            })
        };
        store
            .write(&[at(0, false), line(1, "secret".into(), None)])
            .unwrap();
        let limit = |store: &Store, pages: i64| {
            let set = format!("PRAGMA max_page_count = {pages}");
            (store.db)
                .query_row(&set, [], |row| row.get::<_, i64>(0))
                .unwrap()
        };
        let full = limit(&store, 1);
        let recall = vec![
            line(2, "x".repeat(20_000), None),
            line(1, String::new(), Some(RecalledBy::Author)),
            at(7, false),
        ];
        let held = store.save_or_defer(vec![recall]);
        assert_eq!(held.len(), 1);
        let steps = held.into_iter().chain([vec![at(7, true)]]).collect();
        let held = store.save_or_defer(steps);
        assert_eq!(held.len(), 2);

        limit(&store, full + 100);
        assert!(store.save_or_defer(held).is_empty());
        let kept = store.load(ME).unwrap();
        assert_eq!(kept.servers.len(), 1);
        assert_eq!(
            (kept.servers[0].recalled, kept.servers[0].connect),
            (7, true)
        );
        let texts: Vec<_> = kept.lines.iter().map(|(_, _, l)| l.text.len()).collect();
        assert_eq!(texts, [0, 20_000]);
    }

    #[test]
    fn transient_lock_defers_remaining_steps_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("howl.db");
        let mut store = Store::open(&db_path, ME).unwrap();
        store.set_busy_timeout(Duration::ZERO).unwrap();

        let lock = Connection::open(&db_path).unwrap();
        lock.execute_batch("BEGIN EXCLUSIVE").unwrap();

        let settings = |name: &str| {
            Write::Settings(Prefs {
                name: name.into(),
                mic: Mic::Muted,
                ..Prefs::default()
            })
        };
        let deferred = store.save_or_defer(vec![vec![settings("Ann")], vec![settings("Bob")]]);
        assert_eq!(deferred.len(), 2);

        lock.execute_batch("ROLLBACK").unwrap();
        assert!(store.save_or_defer(deferred).is_empty());
        let kept = store.load(ME).unwrap();
        assert_eq!(kept.prefs.name, "Bob");
        assert_eq!(kept.prefs.mic, Mic::Muted);
    }
}
