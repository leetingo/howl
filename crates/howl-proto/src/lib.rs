//! Messages and the encrypted link shared by the Howl server and client.

mod blob;
#[cfg(feature = "cli")]
pub mod cli;
mod invite;
mod key;
mod lane;
mod link;
mod msg;
pub mod probe;
mod rev;
pub mod update;
mod voice;
pub mod wire;

// The derive names `::howl_proto::wire`, here as in other crates.
extern crate self as howl_proto;

pub use blob::{
    AVATAR_SIDE, BLOB_LINKS, BLOBS_IN_FLIGHT, BlobRefusal, BlobReply, BlobReq, ChatFile, GET_BURST,
    GET_BYTES, GET_WINDOW, Hash, Hashing, MAX_FILE, MAX_FILE_NAME, MAX_PICTURE, MAX_SIDE,
    MAX_SMALL, PART, PART_TIME, PUT_BURST, PUT_REFILL, Picture, Purpose, SMALL_BLOBS_IN_FLIGHT,
    THUMB_SIDE, jpeg_dimensions,
};
pub use invite::{DEFAULT_PORT, Invite, dial_addr, host_of};
pub use key::{Keypair, PublicKey, ServerKey, hex, load_or_create_keypair, parse_key};
pub use lane::{
    Candidate, Codec, Codecs, DEFAULT_RELAY_BITRATE, Feedback, Fragment, LaneId, LaneSetup,
    MAX_FRAGMENT, MAX_FRAGMENTS, MAX_LAYERS, MAX_NACK, MAX_REPORT, MAX_SOUND, Nack, Offer, Packet,
    RELAY_BITRATES, RELAY_BURST, Reach, Role, Sound, TICK, Via, benchmarking_v4, choose,
    feedback_entry, fragments, global_v6, lane_id, lane_seq, nack_entry, private_ip, renumber,
};
pub use link::{Link, LinkError, accept, accept_as, connect, connect_as, server_key};
pub use msg::{
    Ban, BanTarget, ChannelId, ChannelInfo, ChannelRead, Chat, ClientMsg, CloseReason, Color,
    Denied, HISTORY, IDLE_TIMEOUT, INVITE_DAYS, InviteInfo, MANAGE_BURST, MANAGE_WINDOW,
    MAX_ADMIN_INVITES, MAX_BANS, MAX_CANDIDATES, MAX_CHANNELS, MAX_CHAT_CHARS, MAX_INVITES,
    MAX_KEPT_CHANNELS, MAX_MEMBERS, MAX_MENTIONS, MAX_NAME_CHARS, MAX_ONLINE, MAX_SHARES,
    MAX_WATCHERS, MOVE_BURST, MOVE_WINDOW, MemberInfo, Mention, Open, PAGE, PAGE_BURST,
    PAGE_WINDOW, PING_INTERVAL, Posted, RATE_BURST, RATE_WINDOW, RENAME_BURST, RENAME_WINDOW,
    SHARE_GRACE, SayId, ServerInfo, ServerMsg, ShareEnd, ShareId, ShareInfo, ShareKind,
    ShareRefusal, Token, UNREAD_MENTIONS, User, UserId, VoiceState, WATCH_BURST, WATCH_WINDOW,
    WELCOME_PARTS, now_ms, relay_bitrates, share_fits, valid_chat, valid_chat_within,
    valid_mentions, valid_name, valid_say, valid_say_at,
};
pub use rev::{Hello, MIN_PEER_REV, OutOfWindow, RELEASES, Release, VERSION, Version, WIRE_REV};
pub use voice::{
    KEEPALIVE_INTERVAL, MAX_DATAGRAM, MAX_VOICE, MIN_VOICE_FRAME, Opener, Sealer, VoiceId,
    VoiceQuality, VoiceSetup, datagram_id, downlink, parse_downlink, parse_uplink, uplink,
};
