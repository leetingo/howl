//! The core's state for unit tests: each builder fills what a test does
//! not name with a plain value, so a test spells out only what it is
//! about.

use howl_client::{
    Availability, Channel, ChannelId, Color, Delivery, ExtensionInfo, Hash, Img, ImgState, Member,
    Message, MessageImage, Room, Scopes, Server, ServerKey, Settings, ShareId, ShareKind,
    ShareQuality, Sharing, ShownSticker, Status, Sticker, Threshold, Transmit, UserId,
    VoiceQuality, Volume,
};

use crate::drafts::Place;
use crate::live::{Live, Shell};
use crate::scene;

/// An app that adds nothing to what `Live` keeps.
#[derive(Clone, Copy)]
pub struct Bare(pub Live);

impl Shell for Bare {
    fn live(self) -> Live {
        self.0
    }
    fn copied(self, _: ServerKey) {}
    fn pressed(self, _: &Place) {}
    fn opened(self, _: String) {}
    fn chat_shown(self) -> Option<ServerKey> {
        None
    }
    fn shows_time(self) -> bool {
        false
    }
}

/// This user.
pub const ME: UserId = UserId([1; 32]);

/// The color the server gave person `n`.
pub fn color(n: u8) -> Color {
    Color::new(n % Color::COUNT).unwrap()
}

/// Person `n`, named `m{n}`, in the channel of id `channel`.
/// The screen share of member `n` in `channel`, its id `n`.
pub fn sharing(n: u8, channel: u32) -> Sharing {
    Sharing {
        id: ShareId(n.into()),
        channel: ChannelId(channel),
        kind: ShareKind::Screen,
        started_ms: 1_765_000_000_000,
        paused: false,
        full: false,
    }
}

pub fn member(n: u8, channel: u32) -> Member {
    Member {
        silenced: false,
        id: UserId([n; 32]),
        name: format!("m{n}"),
        suffix: None,
        channel: ChannelId(channel),
        muted: false,
        deafened: false,
        speaking: false,
        sharing: None,
        volume: Volume::default(),
        admin: false,
        bot: false,
        color: color(n),
        avatar: None,
        in_voice: true,
        availability: Availability::Online,
        note: None,
        playing: None,
        still: None,
    }
}

/// Person `n`'s place taken by a bot, named `b{n}`.
pub fn bot(n: u8, channel: u32) -> Member {
    Member {
        name: format!("b{n}"),
        bot: true,
        in_voice: false,
        ..member(n, channel)
    }
}

/// Bot `n`'s extension, named `b{n}`, online, which hears its commands
/// and declares none.
pub fn extension(n: u8) -> ExtensionInfo {
    ExtensionInfo {
        id: UserId([n; 32]),
        name: format!("b{n}"),
        avatar: None,
        version: "1".into(),
        wants: Scopes::ALL,
        grant: Scopes::CHAT_COMMANDS,
        decided: Scopes::ALL,
        enabled: true,
        online: true,
        by: None,
        at: 0,
        new_name: None,
        about: String::new(),
        commands: Vec::new(),
    }
}

/// Channels in this order. 大厅 and 游戏 keep ids 1 and 2 wherever they
/// are; any other takes 3 and up by its place.
pub fn channels(names: &[&str]) -> Vec<Channel> {
    (names.iter().zip(3..))
        .map(|(name, other)| Channel {
            id: ChannelId(match *name {
                "大厅" => 1,
                "游戏" => 2,
                _ => other,
            }),
            name: (*name).into(),
            icon: None,
            quality: VoiceQuality::Standard,
            unread: false,
        })
        .collect()
}

/// A room of 大厅 and 游戏 that this user sees.
pub fn room(members: Vec<Member>) -> Room {
    Room {
        version: howl_client::VERSION,
        extensions: true,
        presence_lines: true,
        replies: true,
        me: ME,
        link: Default::default(),
        online_ms: None,
        icon: None,
        channels: channels(&["大厅", "游戏"]),
        mentions: Vec::new(),
        started: Vec::new(),
        relay_bitrate: howl_client::DEFAULT_RELAY_BITRATE,
        relay_ceiling: *howl_client::RELAY_BITRATES.end(),
        open: false,
        members,
        going: None,
        viewing: None,
        presence: true,
        rights: howl_client::Rights {
            create_channel: true,
            delete_channel: true,
            drop_admin: true,
            send_stickers: true,
            manage_stickers: true,
        },
        notice: None,
        share: None,
        shares_known: true,
        watch: None,
        watching: None,
        watchers: Vec::new(),
        previewing: false,
        watch_layers: Default::default(),
        playback: Default::default(),
        reach: 0,
        share_problem: None,
    }
}

/// 杭州, at `key`, with this user in its voice as `room` has them, or
/// with none, in it.
pub fn server(key: ServerKey, status: Status, room: Option<Room>) -> Server {
    let me = room.as_ref().and_then(scene::me);
    Server {
        voice: me.is_none_or(|m| m.in_voice),
        key,
        addr: "h:1".into(),
        label: "杭州".into(),
        name: None,
        status,
        room,
        avatar: None,
        color: None,
    }
}

/// This user leaves the voice of `server`.
pub fn leave_voice(server: &mut Server) {
    server.voice = false;
    let room = server.room.as_mut();
    if let Some(me) = room.and_then(|r| r.members.iter_mut().find(|m| m.id == r.me)) {
        me.in_voice = false;
    }
}

/// This user's, named `m1`: sound on, voice activity, cues and notes on.
pub fn settings() -> Settings {
    Settings {
        me: ME,
        name: "m1".into(),
        muted: false,
        sound_off: false,
        active: None,
        talking_to: None,
        input_device: None,
        output_device: None,
        denoise: true,
        echo_cancel: true,
        avatar: None,
        transmit: Transmit::Voice,
        threshold: Threshold::Auto,
        keys: Default::default(),
        cues: true,
        notify: true,
        availability: Availability::Online,
        note: None,
        share_game: false,
        share_quality: ShareQuality::default(),
        share_fps: Default::default(),
        share_bitrate: Default::default(),
        share_volume: Volume::default(),
        share_sound: true,
        preview: false,
    }
}

/// Message `id`, by person `author`, sent, from history, and empty.
pub fn message(id: i64, author: u8) -> Message {
    Message {
        id,
        seq: Some(id as u64),
        author: UserId([author; 32]),
        name: format!("m{author}"),
        color: color(author),
        suffix: None,
        at_ms: 0,
        text: String::new(),
        mentions: Vec::new(),
        mentions_me: false,
        image: None,
        file: None,
        delivery: Delivery::Sent,
        bot: false,
        command: None,
        reply: None,
        recalled: None,
        may_recall: None,
        live: false,
        sticker: None,
    }
}

/// A message's picture whose files are on their way.
pub fn picture() -> MessageImage {
    let img = |b| Img {
        hash: Hash([b; 32]),
        state: ImgState::Loading,
    };
    MessageImage {
        thumb: img(1),
        full: img(2),
        width: 2048,
        height: 1365,
    }
}

/// A sticker whose file is on its way, its hash of its sides.
pub fn sticker(width: u16, height: u16) -> ShownSticker {
    ShownSticker {
        sticker: Sticker {
            hash: Hash([width.max(height) as u8; 32]),
            width,
            height,
        },
        state: ImgState::Loading,
    }
}

/// A WebP of one pixel that turns from red to blue and back.
pub const MOVING_WEBP: &[u8] = b"RIFF\x84\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0\0\0\0\0\0\0\
    ANIM\x06\0\0\0\xff\xff\xff\xff\0\0\
    ANMF(\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0d\0\0\x02\
    VP8L\x0f\0\0\0/\0\0\0\0\x07\x10\xfd\x8f\xfe\x07\x22\xa2\xff\x01\0\
    ANMF(\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0d\0\0\0\
    VP8L\x0f\0\0\0/\0\0\0\0\x07\x10\xd1\xff\xfe\x07\x22\xa2\xff\x01\0";
