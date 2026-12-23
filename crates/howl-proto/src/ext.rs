//! The extension link: what the server tells an extension, and what the
//! extension asks of it. Its own pair of enums, as the blob link has, so
//! the client's messages never change with the extension API, and each
//! event maps to one scope.

use crate::msg::{
    ChannelId, Chat, CloseReason, Denied, Mention, SayId, Scopes, ServerInfo, User, UserId,
    split_users,
};
use crate::wire::{self, Wire};

/// From the server to an extension. Each event but the baseline ones
/// (`Welcome`, `Online`, `Joined`, `Left`, `Moved`, `Renamed`, `Server`,
/// `Pong`) comes only with a scope of its grant. `Joined`, `Left`,
/// `Moved` and `Voice` follow the presence lines of the chat. From
/// revision 5, a user whose link ends without a `Bye`, as it drops, goes
/// silent, or the server closes it as too slow or for a bad message,
/// stays online to extensions for the server's grace of 30 s, in
/// `Welcome` too, and makes no `Left` and `Joined` when they log in again
/// within it; `Left` comes once it passes. A `Bye`, or the server's
/// refusal, as a kick, a removal, a ban or a disabled extension, makes
/// `Left` at once. An extension's link has no `Bye`, so its end always
/// waits for the grace. A server before revision 5 has no grace. From
/// revision 5 each holds when it happened (`at`, in milliseconds since
/// the Unix epoch by the server's clock), and `Left` and `Moved` the
/// channel the user left.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
#[expect(
    clippy::large_enum_variant,
    reason = "each lives as long as its way through a link's queue, and a box costs every reader"
)]
pub enum ExtEvent {
    /// The answer to `Open::Extension`: the extension's own id, its scopes
    /// for this link, the server, and the users online that fit, which
    /// include the extension only while it has `PRESENCE`. `more` `Online`
    /// messages follow at once with the users it cannot hold. A user's
    /// `state` here and in `Joined` is theirs only with `PRESENCE_READ`:
    /// else, and for every bot, which holds no voice, it is out of voice,
    /// neither muted nor deafened. From `PRESENCE_REV` on, a `Welcome` and
    /// its `Online` also follow each `Granted`, with what the new scopes
    /// show.
    #[wire(since = 3)]
    Welcome {
        me: UserId,
        grant: Scopes,
        server: ServerInfo,
        users: Vec<User>,
        more: u16,
    },
    #[wire(since = 3)]
    Online(Vec<User>),
    /// The user and `at`.
    #[wire(since = 3)]
    Joined(User, #[wire(since = 5)] u64),
    /// The user, the channel they left, and `at`.
    #[wire(since = 3)]
    Left(
        UserId,
        #[wire(since = 5)] Option<ChannelId>,
        #[wire(since = 5)] u64,
    ),
    #[wire(since = 3)]
    Moved {
        id: UserId,
        channel: ChannelId,
        #[wire(since = 5)]
        from: Option<ChannelId>,
        #[wire(since = 5)]
        at: u64,
    },
    #[wire(since = 3)]
    Renamed { id: UserId, name: String },
    #[wire(since = 3)]
    Server(ServerInfo),
    /// A chat message with `CHAT_READ`, or with `CHAT_MENTIONS` one whose
    /// mentions name this extension. With `CHAT_COMMANDS`, one that
    /// invokes a command of this extension, whatever its other scopes:
    /// its `command` is set then, and only then, so the extension hears it
    /// once, as its command. Never one an extension said.
    #[wire(since = 3)]
    Chat { channel: ChannelId, chat: Chat },
    /// The action `re` is done. `seq` names the message a `Say` stored,
    /// which comes once the database keeps it; `None` for a `Move`, and
    /// for a `Say` the server could not queue as its database is behind,
    /// or whose message the database refused, which the extension may say
    /// again with the same `say_id`.
    #[wire(since = 3)]
    Done { re: u32, seq: Option<u64> },
    /// The action `re` is refused and changes nothing.
    #[wire(since = 3)]
    Denied { re: u32, why: Denied },
    /// The scopes of this link from now, as an admin changed the grant.
    #[wire(since = 3)]
    Granted(Scopes),
    #[wire(since = 3)]
    Pong,
    /// The last message before the server closes the link.
    #[wire(since = 3)]
    Closed(CloseReason),
    /// With `PRESENCE_READ`: the user joined the voice of `channel`, or
    /// left it and stays online there.
    #[wire(since = 5)]
    Voice {
        id: UserId,
        channel: ChannelId,
        on: bool,
        at: u64,
    },
}

/// From an extension to the server. Each action names the scope it needs,
/// and gets `Done` or `Denied` with its `re`, but `Ping`.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub enum ExtAct {
    /// The server answers each one with `Pong`.
    #[wire(since = 3)]
    Ping,
    /// A chat message to any channel, with `CHAT_WRITE`: as a member's
    /// `Say` without a picture or a file, and `valid_say` and
    /// `valid_mentions` must hold, or the server closes the link with
    /// `BadMessage`. A `say_id` of one of this extension's last
    /// `KEPT_SAYS` messages since the server started gets that message's
    /// `Done` again. One of a message that still waits for the database
    /// makes no new one: its `Done` goes to this `re` in place of the
    /// earlier one's, once the database keeps it.
    #[wire(since = 3)]
    Say {
        re: u32,
        channel: ChannelId,
        say_id: SayId,
        text: String,
        mentions: Vec<Mention>,
    },
    /// Moves to another channel, with `PRESENCE`.
    #[wire(since = 3)]
    Move { re: u32, channel: ChannelId },
}

impl ExtEvent {
    /// The `Welcome` of `users`, and the `Online` messages after it, each
    /// within one message at `rev`, as `ServerMsg::welcome` splits them.
    pub fn welcome(
        me: UserId,
        grant: Scopes,
        server: ServerInfo,
        users: Vec<User>,
        rev: u16,
    ) -> Vec<ExtEvent> {
        let empty = ExtEvent::Welcome {
            me,
            grant,
            server: server.clone(),
            users: Vec::new(),
            more: 0,
        };
        let size = |m: &ExtEvent| wire::to_vec(m, rev).map_or(usize::MAX, |b| b.len());
        let empty = [size(&empty), size(&ExtEvent::Online(Vec::new()))];
        let mut lists = split_users(users, empty, rev).into_iter();
        let mut out = vec![ExtEvent::Welcome {
            me,
            grant,
            server,
            users: lists.next().unwrap(),
            more: lists.len() as u16,
        }];
        out.extend(lists.map(ExtEvent::Online));
        out
    }
}
