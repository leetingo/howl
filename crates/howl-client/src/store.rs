//! What the client keeps between runs, in one SQLite file in the config
//! directory. The core reads it once at the start and then only writes, on
//! a thread of their own, so a slow or locked disk never holds the voice.
//! Images and files are files beside it, which the store names by hash.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use howl_audio::trigger::{Button, Key, Trigger};
use howl_proto::{ChannelId, ChatFile, Mention, Picture, SayId};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::chat::Line;
use crate::view::{
    Color, Delivery, Hash, LEVEL_FLOOR, MAX_DB, MIN_DB, ServerKey, ShareBitrate, ShareFps,
    ShareQuality, Threshold, Token, Transmit, UserId, Volume,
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
const VERSION: i32 = 2;
/// The oldest schema `Store::open` brings up to `VERSION`.
const OLDEST: i32 = 1;
/// The newest message this user has read in each channel of each server.
const READ: &str = "CREATE TABLE read (
    server BLOB NOT NULL,
    channel INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY (server, channel)
) STRICT, WITHOUT ROWID;";

/// `MIGRATIONS[i]` brings schema `OLDEST + i` to the next. A migrated
/// store's columns match a new one's, defaults included.
const MIGRATIONS: [&str; (VERSION - OLDEST) as usize] =
    ["ALTER TABLE setting ADD COLUMN echo_cancel INTEGER NOT NULL DEFAULT 1;"];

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
    /// The core keeps the server connected, so it connects again at the
    /// next start.
    pub connect: bool,
    /// Brought to each login until one that carried it lets the user in,
    /// or the server makes this user an admin.
    pub invite: Option<Token>,
    /// This server's own avatar for the user.
    pub avatar: Option<Hash>,
    /// The user's color there, as the server gave it at the last join.
    pub color: Option<Color>,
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
        }
    }
}

pub struct Store {
    db: Connection,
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
    /// Always one `Trigger::bindable` takes.
    pub talk_key: Option<Trigger>,
    pub cues: bool,
    pub notify: bool,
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
/// switch on, and a share at 1080p.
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
            talk_key: None,
            cues: true,
            notify: true,
            share_quality: ShareQuality::default(),
            share_fps: ShareFps::default(),
            share_bitrate: ShareBitrate::default(),
            share_volume: Volume::default(),
            share_sound: true,
        }
    }
}

/// Everything `Store::load` reads back.
pub struct Kept {
    pub servers: Vec<Saved>,
    pub prefs: Prefs,
    pub volumes: Vec<(UserId, Volume)>,
    /// Each server's lines by channel, oldest first.
    pub lines: Vec<(ServerKey, ChannelId, Line)>,
    /// Above every id ever given to a line.
    pub next_line: i64,
    /// The newest message read in each channel of each server.
    pub reads: Vec<(ServerKey, ChannelId, u64)>,
}

/// One change to what is kept.
#[derive(Debug)]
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
    /// This user read the channel up to the message `seq`.
    Read {
        server: ServerKey,
        channel: ChannelId,
        seq: u64,
    },
}

impl Store {
    /// Opens the file, or memory for `:memory:`, and creates the schema in
    /// an empty one. A store from `OLDEST` on moves up to this schema and
    /// keeps what it holds. Any other file is refused and left as it was.
    pub fn open(path: &Path) -> io::Result<Self> {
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
            let steps = MIGRATIONS[(version - OLDEST) as usize..].concat();
            db.execute_batch(&format!(
                "BEGIN; {steps} PRAGMA user_version = {VERSION}; COMMIT;"
            ))
            .map_err(io::Error::other)?;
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
                     echo_cancel INTEGER NOT NULL DEFAULT 1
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
                     say_id BLOB NOT NULL
                 ) STRICT;
                 {READ}
                 PRAGMA user_version = {VERSION};
                 COMMIT;"
            ))
            .map_err(io::Error::other)?;
        }
        Ok(Self { db })
    }

    pub fn load(&self) -> rusqlite::Result<Kept> {
        let mut servers = self.db.prepare(
            "SELECT key, addr, label, name, connect, invite, avatar, color FROM server ORDER BY id",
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
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let prefs = self
            .db
            .query_row(
                "SELECT name, mic, active, input_device, output_device, denoise, avatar,
                        transmit, talk_key, cues, notify, share_quality, share_db,
                        share_muted, share_sound, threshold, share_fps, share_bitrate,
                        echo_cancel
                 FROM setting",
                [],
                |row| {
                    // An empty id is the system default, as `SetInputDevice` takes it.
                    let device = |i| {
                        row.get::<_, Option<String>>(i)
                            .map(|uid| uid.filter(|u| !u.is_empty()))
                    };
                    let on = |i| row.get::<_, i64>(i).map(|v| v != 0);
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
                        talk_key: row.get::<_, Option<i64>>(8)?.and_then(talk_key_from),
                        cues: on(9)?,
                        notify: on(10)?,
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
            "SELECT {columns}, mentions, say_id FROM message ORDER BY server, channel, at, id"
        );
        let lines = (self.db.prepare(&sql)?)
            .query_map([], |row| {
                Ok((ServerKey(row.get(0)?), ChannelId(row.get(1)?), line(row)?))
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
        let reads = (self.db.prepare("SELECT server, channel, seq FROM read")?)
            .query_map([], |row| {
                let seq = row.get::<_, i64>(2)? as u64;
                Ok((ServerKey(row.get(0)?), ChannelId(row.get(1)?), seq))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Kept {
            servers,
            prefs,
            volumes,
            lines,
            next_line: next_line.unwrap_or(0) + 1,
            reads,
        })
    }

    /// Writes the steps that wait in one transaction, as a commit costs far
    /// more than a row. Should that fail, each step goes in one of its own,
    /// so a step that fails loses no other. A transient lock error keeps that
    /// step and those after it in order for a later try.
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
                    eprintln!("howl: {} changes were not saved: {e}", step.len());
                }
            }
        }
        Vec::new()
    }

    pub(crate) fn set_busy_timeout(
        &mut self,
        timeout: std::time::Duration,
    ) -> rusqlite::Result<()> {
        self.db.busy_timeout(timeout)
    }

    /// Writes all of `batch` or none of it.
    pub fn write<'a>(
        &mut self,
        batch: impl IntoIterator<Item = &'a Write>,
    ) -> rusqlite::Result<()> {
        let tx = self.db.transaction()?;
        for write in batch {
            match write {
                Write::Server(s) => tx.execute(
                    "INSERT INTO server (key, addr, label, name, connect, invite, avatar, color)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT (key) DO UPDATE SET addr = ?2, label = ?3, name = ?4,
                         connect = ?5, invite = ?6, avatar = ?7, color = ?8",
                    params![
                        s.key.0,
                        s.addr,
                        s.title.as_deref().unwrap_or_default(),
                        s.name,
                        s.connect,
                        s.invite.map(|t| t.0),
                        s.avatar.map(|h| h.0),
                        s.color.map(Color::index)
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
                          echo_cancel)
                     VALUES (0, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                         ?15, ?16, ?17, ?18, ?19)",
                    params![
                        p.name,
                        mic_to(p.mic),
                        p.active.map(|k| k.0),
                        p.input_device,
                        p.output_device,
                        i64::from(p.denoise),
                        p.avatar.map(|h| h.0),
                        transmit_to(p.transmit),
                        p.talk_key.map(talk_key_to),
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
                         file, file_name, file_size, color, mentions, say_id)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                         ?14, ?15, ?16, ?17, ?18, ?19)",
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
                        line.image.map(|p| p.width),
                        line.image.map(|p| p.height),
                        line.file.as_ref().map(|f| f.hash.0),
                        line.file.as_ref().map(|f| &f.name),
                        line.file.as_ref().map(|f| f.size),
                        line.color.index(),
                        mentions_to(&line.mentions),
                        line.say_id.0
                    ],
                )?,
                Write::RemoveLine(id) => tx.execute("DELETE FROM message WHERE id = ?1", [id])?,
                Write::Read {
                    server,
                    channel,
                    seq,
                } => tx.execute(
                    "INSERT OR REPLACE INTO read (server, channel, seq) VALUES (?1, ?2, ?3)",
                    params![server.0, channel.0, *seq as i64],
                )?,
            };
        }
        tx.commit()
    }
}

fn clear_server(tx: &rusqlite::Transaction, key: ServerKey) -> rusqlite::Result<()> {
    for table in ["read", "message"] {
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

fn talk_key_to(key: Trigger) -> i64 {
    match key {
        Trigger::Key(key) => i64::from(key.usage()),
        Trigger::Button(button) => BUTTON + i64::from(button.number()),
    }
}

/// A stored key no binding could make, such as from a newer client or a
/// hand edit, is no binding.
fn talk_key_from(code: i64) -> Option<Trigger> {
    let key = match code.checked_sub(BUTTON) {
        Some(number) if number >= 0 => {
            Trigger::Button(Button::from_number(u8::try_from(number).ok()?)?)
        }
        _ => Trigger::Key(Key::from_usage(u16::try_from(code).ok()?)?),
    };
    key.bindable().then_some(key)
}

/// A line from columns 2 to 18, as `Store::load` selects them.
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
        delivery,
        live: false,
    })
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

fn is_transient(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(e, _)
            if matches!(
                e.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
        }
    }

    /// What is written reads back after a restart: a named server with
    /// its invite, avatar and this user's color there, an unnamed one,
    /// every setting, and a line with its picture and its author's color.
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
            talk_key: Some(Trigger::Button(Button::Back)),
            cues: false,
            notify: false,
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
            live: false,
        };
        let filed = Line {
            id: 2,
            mentions: Vec::new(),
            image: None,
            file: Some(ChatFile {
                hash: Hash([3; 32]),
                name: "报告.pdf".into(),
                size: 12_345,
            }),
            ..line.clone()
        };
        let writes = [
            Write::Server(server.clone()),
            Write::Server(saved(2)),
            Write::Settings(prefs.clone()),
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
        Store::open(&path).unwrap().write(&writes).unwrap();
        let kept = Store::open(&path).unwrap().load().unwrap();
        let lobby = |line| (server.key, ChannelId(1), line);
        assert_eq!(kept.lines, [lobby(line), lobby(filed)]);
        assert_eq!(kept.servers, [server, saved(2)]);
        assert_eq!(kept.prefs, prefs);
        assert_eq!(kept.next_line, 3);
    }

    /// A schema 1 store, from before echo cancellation was a setting,
    /// keeps its servers and settings, turns echo cancellation on, and
    /// ends with a new store's columns.
    #[test]
    fn a_schema_1_store_keeps_its_data_and_cancels_echo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        let prefs = Prefs {
            name: "Ann".into(),
            denoise: false,
            echo_cancel: false,
            ..Prefs::default()
        };
        let writes = [Write::Server(saved(1)), Write::Settings(prefs.clone())];
        Store::open(&path).unwrap().write(&writes).unwrap();
        let columns = |db: &Connection| -> Vec<(String, String, bool, Option<String>)> {
            let mut info = db
                .prepare("SELECT * FROM pragma_table_info('setting')")
                .unwrap();
            let rows = info.query_map([], |row| {
                Ok((row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
            });
            rows.unwrap().map(Result::unwrap).collect()
        };
        let new = columns(&Connection::open(&path).unwrap());
        let file = Connection::open(&path).unwrap();
        file.execute_batch("ALTER TABLE setting DROP COLUMN echo_cancel; PRAGMA user_version = 1;")
            .unwrap();
        drop(file);

        let kept = Store::open(&path).unwrap().load().unwrap();
        assert_eq!(kept.servers, [saved(1)]);
        let on = Prefs {
            echo_cancel: true,
            ..prefs
        };
        assert_eq!(kept.prefs, on);
        let file = Connection::open(&path).unwrap();
        let version: i32 = file
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, VERSION);
        assert_eq!(columns(&file), new);
    }

    /// A threshold out of range, such as from a hand edit, loads within it.
    #[test]
    fn a_threshold_out_of_range_loads_within_it() {
        let mut store = Store::open(":memory:".as_ref()).unwrap();
        store.write(&[Write::Settings(Prefs::default())]).unwrap();
        let load = |db: Option<i64>| {
            let set = "UPDATE setting SET threshold = ?1";
            store.db.execute(set, [db]).unwrap();
            store.load().unwrap().prefs.threshold
        };
        assert_eq!(load(None), Threshold::Auto);
        assert_eq!(load(Some(-30)), Threshold::Level(-30));
        assert_eq!(load(Some(-1000)), Threshold::Level(LEVEL_FLOOR));
        assert_eq!(load(Some(12)), Threshold::Level(0));
    }

    /// A share quality no choice has loads as the default.
    #[test]
    fn a_share_quality_no_choice_has_loads_as_the_default() {
        let mut store = Store::open(":memory:".as_ref()).unwrap();
        store.write(&[Write::Settings(Prefs::default())]).unwrap();
        let load = |lines: i64| {
            let set = "UPDATE setting SET share_quality = ?1";
            store.db.execute(set, [lines]).unwrap();
            store.load().unwrap().prefs.share_quality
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
        let mut store = Store::open(":memory:".as_ref()).unwrap();
        store.write(&[Write::Settings(Prefs::default())]).unwrap();
        let load = |fps: i64, mbps: i64| {
            let set = "UPDATE setting SET share_fps = ?1, share_bitrate = ?2";
            store.db.execute(set, [fps, mbps]).unwrap();
            let prefs = store.load().unwrap().prefs;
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
            let e = Store::open(&path).err().unwrap();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData);
            assert!(e.to_string().contains(&path.display().to_string()), "{e}");
            assert_eq!(NewerStore::of(&e).is_some(), other > VERSION, "{e}");
            assert_eq!(schema(&file), (other, "note".into()), "left as it was");
        }
    }

    /// One step's changes land together or not at all: a server is never
    /// gone while its chat stays.
    #[test]
    fn a_batch_that_fails_changes_nothing() {
        let mut store = Store::open(":memory:".as_ref()).unwrap();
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
            live: false,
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
        let kept = store.load().unwrap();
        assert_eq!((kept.servers.len(), kept.lines.len()), (1, 1));
    }

    /// Steps written together that fail cost only the step that fails.
    #[test]
    fn a_step_that_fails_loses_no_other() {
        let mut store = Store::open(":memory:".as_ref()).unwrap();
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
        let kept = store.load().unwrap();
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
        let mut store = Store::open(":memory:".as_ref()).unwrap();
        let empty = Write::Settings(Prefs {
            name: "Ann".into(),
            input_device: Some(String::new()),
            output_device: Some(String::new()),
            ..Prefs::default()
        });
        store.write(&[empty]).unwrap();
        let kept = store.load().unwrap();
        assert_eq!(
            (kept.prefs.input_device, kept.prefs.output_device),
            (None, None)
        );
    }

    /// A volume set back to the default is no longer kept.
    #[test]
    fn a_volume_back_at_the_default_is_forgotten() {
        let mut store = Store::open(":memory:".as_ref()).unwrap();
        let user = UserId([2; 32]);
        let loud = Volume {
            db: 6,
            muted: false,
        };
        store.write(&[Write::Volume(user, Some(loud))]).unwrap();
        store.write(&[Write::Volume(user, None)]).unwrap();
        assert!(store.load().unwrap().volumes.is_empty());
    }

    #[test]
    fn a_volume_out_of_range_loads_clamped() {
        let store = Store::open(":memory:".as_ref()).unwrap();
        for (user, db) in [(1u8, 100), (2, -1000)] {
            let row = params![[user; 32], db, false];
            (store.db)
                .execute("INSERT INTO volume VALUES (?1, ?2, ?3)", row)
                .unwrap();
        }
        let mut dbs: Vec<_> = store
            .load()
            .unwrap()
            .volumes
            .iter()
            .map(|v| v.1.db)
            .collect();
        dbs.sort();
        assert_eq!(dbs, [MIN_DB, MAX_DB]);
    }

    /// A stored talk key no binding could make loads as none.
    #[test]
    fn a_talk_key_no_binding_could_make_loads_as_none() {
        let mut store = Store::open(":memory:".as_ref()).unwrap();
        store.write(&[Write::Settings(Prefs::default())]).unwrap();
        let load = |code: i64| {
            let set = "UPDATE setting SET talk_key = ?1";
            store.db.execute(set, [code]).unwrap();
            store.load().unwrap().prefs.talk_key
        };
        assert_eq!(load(0x68), Key::from_usage(0x68).map(Trigger::Key));
        assert_eq!(load(0x105), Some(Trigger::Button(Button::Forward)));
        for bad in [0x29, 0x48, 0x03, 0xE8, 0x101, 0x106, -1, i64::MAX] {
            assert_eq!(load(bad), None, "{bad:#x}");
        }
    }

    #[test]
    fn transient_lock_defers_remaining_steps_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("howl.db");
        let mut store = Store::open(&db_path).unwrap();
        store.set_busy_timeout(std::time::Duration::ZERO).unwrap();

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
        let kept = store.load().unwrap();
        assert_eq!(kept.prefs.name, "Bob");
        assert_eq!(kept.prefs.mic, Mic::Muted);
    }
}
