//! Messages and the encrypted link shared by the Howl server and client.

// It panics when the line cannot be written; `log` does not.
#![cfg_attr(not(test), deny(clippy::print_stderr))]

mod blob;
#[cfg(feature = "cli")]
pub mod cli;
mod dial;
mod ext;
mod identity_file;
mod invite;
mod key;
mod lane;
mod lane_keys;
mod link;
mod log;
mod msg;
pub mod probe;
mod rev;
#[cfg(feature = "testing")]
pub mod sample;
pub mod update;
mod voice;
pub mod wire;

// The derive names `::howl_proto::wire`, here as in other crates.
extern crate self as howl_proto;

pub use blob::{
    AVATAR_SIDE, BLOB_LINKS, BLOBS_IN_FLIGHT, BlobRefusal, BlobReply, BlobReq, ChatFile, Format,
    GAME_ICON_SIDE, GAME_WIDE, GET_BURST, GET_BYTES, GET_WINDOW, Hash, Hashing, Image, MAX_FILE,
    MAX_FILE_NAME, MAX_GAME_ICON, MAX_PICTURE, MAX_SIDE, MAX_SMALL, MAX_STICKER,
    MAX_STICKER_DECODED, MAX_STILL, PART, PART_TIME, PUT_BURST, PUT_REFILL, Picture, Purpose,
    SMALL_BLOBS_IN_FLIGHT, STICKER_FRAME, STICKER_SIDE, STICKER_TIME, STILL_SIDE, Sticker,
    THUMB_SIDE, jpeg_dimensions, valid_still, webp_dimensions, webp_still,
};
pub use dial::dial;
pub use ext::{ExtAct, ExtEvent};
pub use identity_file::{OpenError, replace_keypair};
pub use invite::{DEFAULT_PORT, Invite, dial_addr, host_of};
pub use key::{Keypair, PublicKey, ServerKey, fingerprint, hex, load_or_create_keypair, parse_key};
pub use lane::{
    Candidate, Codec, Codecs, DEFAULT_RELAY_BITRATE, Feedback, Fragment, LaneHello, LaneId,
    LaneSetup, MAX_FRAGMENT, MAX_FRAGMENTS, MAX_LAYERS, MAX_NACK, MAX_REPORT, MAX_SOUND,
    NO_PICTURE_REV, Nack, Offer, Packet, RELAY_BITRATES, RELAY_BURST, Reach, Role, Sound, TICK,
    Via, Want, benchmarking_v4, choose, feedback_entry, fragments, global_v6, lane_id, lane_seq,
    nack_entry, private_ip, renumber,
};
pub use lane_keys::{E2E_REV, LaneAsk, LaneEnds, LaneKeys};
pub use link::{Link, LinkError, accept, accept_as, connect, connect_as, server_key};
pub use log::log;
pub use msg::{
    Availability, Ban, BanTarget, COMMANDS_REV, ChannelId, ChannelInfo, ChannelRead, Chat,
    ClientMsg, CloseReason, Color, Command, CommandFault, CommandsFault, Denied, EXCERPT_CHARS,
    EXTENSION_LINK_TIME, EXTENSION_LOGIN_WINDOW, EXTENSION_LOGINS, EXTENSIONS_REV, Excerpt,
    ExtensionInfo, GAME_ART_REV, Game, HISTORY, IDLE_TIMEOUT, INVITE_DAYS, InviteInfo, Invoke,
    KEPT_MENTIONS, KEPT_RECALLS, KEPT_SAYS, MANAGE_BURST, MANAGE_REFILL, MAX_ABOUT_CHARS,
    MAX_ADMIN_INVITES, MAX_ARGS_CHARS, MAX_BANS, MAX_CANDIDATES, MAX_CHANNELS, MAX_CHAT_CHARS,
    MAX_COMMAND_ABOUT_CHARS, MAX_COMMAND_NAME, MAX_COMMANDS, MAX_COMMANDS_BYTES, MAX_EXTENSIONS,
    MAX_GAME_NAME_CHARS, MAX_INVITES, MAX_KEPT_CHANNELS, MAX_MEMBERS, MAX_MENTIONS, MAX_NAME_CHARS,
    MAX_ONLINE, MAX_SHARES, MAX_STICKERS, MAX_WATCHERS, MOVE_BURST, MOVE_REFILL, MemberInfo,
    Mention, Open, PAGE, PAGE_BURST, PAGE_WINDOW, PING_INTERVAL, PLAYING_BURST, PLAYING_REFILL,
    PLAYING_REV, PRESENCE_LINES, PRESENCE_REV, Posted, Presence, Quote, RATE_BURST, RATE_WINDOW,
    RECALL_REV, REDEEMED_REV, RENAME_BURST, RENAME_REFILL, Recall, RecalledBy, SHARE_GRACE,
    STATUS_BURST, STATUS_REFILL, STICKERS_REV, STILL_BURST, STILL_REFILL, STILL_REV, SayId, Scopes,
    ServerInfo, ServerMsg, ShareEnd, ShareId, ShareInfo, ShareKind, ShareRefusal, Spot, Token,
    UNREAD_MENTIONS, UNREAD_PARTS, User, UserId, VoiceState, WATCH_BURST, WATCH_REFILL,
    WELCOME_PARTS, Wants, bound_commands, check_commands, command_char, invoked, now_ms,
    relay_bitrates, safe_file_name, share_fits, valid_chat, valid_chat_within, valid_line,
    valid_mentions, valid_name, valid_say,
};
pub use rev::{Hello, MIN_PEER_REV, OutOfWindow, RELEASES, Release, VERSION, Version, WIRE_REV};
pub use voice::{
    KEEPALIVE_INTERVAL, MAX_DATAGRAM, MAX_VOICE, MIN_VOICE_FRAME, Opener, Sealer, VoiceId,
    VoiceQuality, VoiceSetup, datagram_id, datagram_seq, downlink, parse_downlink, parse_uplink,
    uplink,
};
