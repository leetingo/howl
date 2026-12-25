//! The plugin API, version 1: how each event from the server reads as a
//! JSON line to the plugin, and how each line from the plugin reads as an
//! action. Facts go by id: a user is 64 hex digits, a channel a number.
//! Both sides ignore a `t` and a field they do not know.

use howl_proto::{
    ChannelId, Chat, Denied, ExtEvent, Mention, Scopes, ServerInfo, User, UserId, hex, invoked,
    parse_key, valid_mentions, valid_say,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The plugin API this runner speaks.
pub const API: u16 = 1;

/// Each scope by its name in `plugin.json` and in events.
pub const SCOPES: [(&str, Scopes); 6] = [
    ("presence", Scopes::PRESENCE),
    ("chat.mentions", Scopes::CHAT_MENTIONS),
    ("chat.read", Scopes::CHAT_READ),
    ("chat.write", Scopes::CHAT_WRITE),
    ("chat.commands", Scopes::CHAT_COMMANDS),
    ("presence.read", Scopes::PRESENCE_READ),
];

pub fn scope(name: &str) -> Option<Scopes> {
    SCOPES.iter().find(|(n, _)| *n == name).map(|(_, s)| *s)
}

pub fn scope_names(scopes: Scopes) -> Vec<&'static str> {
    SCOPES
        .iter()
        .filter(|(_, s)| scopes.contains(*s))
        .map(|(n, _)| *n)
        .collect()
}

/// A line to the plugin. Serialized, `t` comes first, which a person
/// reading `--trace` looks for.
#[derive(Debug, Serialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Event {
    /// The first line each run of the plugin gets, and again after each
    /// reconnect: the whole state it may keep.
    Hello {
        api: u16,
        me: Me,
        scopes: Vec<&'static str>,
        gates: [u8; 0],
        server: Server,
        users: Vec<UserLine>,
    },
    /// `at`, here and in `left`, `moved` and `voice`, is the server's time
    /// of the change in ms; a server of Howl 0.1.6 or older gives none.
    Joined {
        user: UserLine,
        #[serde(skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
    },
    /// `channel` is the one the user left; a server of Howl 0.1.6 or older
    /// gives none.
    Left {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        channel: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
    },
    /// `from` is the channel the user left; a server of Howl 0.1.6 or
    /// older gives none.
    Moved {
        id: String,
        channel: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        from: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
    },
    /// A user joined (`on`) or left the voice of `channel`, which they
    /// stay in. Only with `presence.read`.
    Voice {
        id: String,
        channel: u32,
        on: bool,
        at: u64,
    },
    Renamed {
        id: String,
        name: String,
    },
    Server(Server),
    Chat {
        channel: u32,
        seq: u64,
        at: u64,
        from: FromLine,
        text: String,
        mentions: Vec<MentionLine>,
        mentions_me: bool,
    },
    /// A message that invokes a command of this bot's, in place of its
    /// `Chat`: `args` is the text after `/name`, trimmed.
    Command {
        channel: u32,
        seq: u64,
        at: u64,
        from: FromLine,
        name: String,
        args: String,
    },
    Granted {
        scopes: Vec<&'static str>,
    },
    /// `seq` names the message a `say` stored.
    Done {
        re: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
    },
    Denied {
        re: u64,
        why: String,
    },
}

impl Event {
    pub fn line(&self) -> String {
        serde_json::to_string(self).expect("an event serializes")
    }
}

#[derive(Debug, Serialize)]
pub struct Me {
    id: String,
    name: String,
}

#[derive(Debug, Serialize)]
pub struct UserLine {
    id: String,
    name: String,
    channel: u32,
    bot: bool,
    /// In the voice of `channel`. Only with `presence.read`.
    #[serde(skip_serializing_if = "Option::is_none")]
    voice: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct Server {
    name: Option<String>,
    channels: Vec<ChannelLine>,
}

#[derive(Debug, Serialize)]
pub struct ChannelLine {
    id: u32,
    name: String,
}

#[derive(Debug, Serialize)]
pub struct FromLine {
    id: String,
    name: String,
    bot: bool,
}

#[derive(Debug, Serialize)]
pub struct MentionLine {
    user: String,
    start: u16,
    end: u16,
}

fn id(id: &UserId) -> String {
    hex(&id.0)
}

/// `u` as a bot of `grant` may see it.
fn user(u: &User, grant: Scopes) -> UserLine {
    UserLine {
        id: id(&u.id),
        name: u.name.clone(),
        channel: u.channel.0,
        bot: u.bot,
        voice: grant
            .contains(Scopes::PRESENCE_READ)
            .then_some(!u.state.off),
    }
}

/// A time stamp from a server before wire revision 5 is 0: none.
fn stamp(at: u64) -> Option<u64> {
    (at > 0).then_some(at)
}

fn server(s: &ServerInfo) -> Server {
    let channels = s.channels.iter().map(|c| ChannelLine {
        id: c.id.0,
        name: c.name.clone(),
    });
    Server {
        name: s.name.clone(),
        channels: channels.collect(),
    }
}

/// `asked` is the name the manifest asks for, which the bot has unless
/// `users` shows it by another: a new name waits for an admin.
pub fn hello(me: &UserId, asked: &str, grant: Scopes, s: &ServerInfo, users: &[User]) -> Event {
    let name = (users.iter().find(|u| u.id == *me)).map_or(asked, |u| &u.name);
    Event::Hello {
        api: API,
        me: Me {
            id: id(me),
            name: name.into(),
        },
        scopes: scope_names(grant),
        gates: [],
        server: server(s),
        users: users.iter().map(|u| user(u, grant)).collect(),
    }
}

fn chat(channel: ChannelId, c: &Chat, me: &UserId) -> Event {
    let from = FromLine {
        id: id(&c.from),
        name: c.name.clone(),
        bot: c.bot,
    };
    let mine = c.command.as_ref().filter(|i| i.bot == *me);
    if let Some((name, args)) = mine.and_then(|i| Some((&i.name, invoked(&c.text)?.1))) {
        return Event::Command {
            channel: channel.0,
            seq: c.seq,
            at: c.at,
            from,
            name: name.clone(),
            args: args.into(),
        };
    }
    let mentions = c.mentions.iter().map(|m| MentionLine {
        user: id(&m.user),
        start: m.start,
        end: m.end,
    });
    Event::Chat {
        channel: channel.0,
        seq: c.seq,
        at: c.at,
        from,
        text: c.text.clone(),
        mentions: mentions.collect(),
        mentions_me: c.mentions.iter().any(|m| m.user == *me),
    }
}

/// The line of an event to a bot of `grant`, from no other state of the
/// runner's; `None` for the ones the runner answers itself (`Welcome`,
/// `Online`, `Done`, `Denied`, `Pong`, `Closed`).
pub fn event(event: &ExtEvent, me: &UserId, grant: Scopes) -> Option<Event> {
    Some(match event {
        ExtEvent::Joined(u, at) => Event::Joined {
            user: user(u, grant),
            at: stamp(*at),
        },
        ExtEvent::Left(u, channel, at) => Event::Left {
            id: id(u),
            channel: channel.map(|c| c.0),
            at: stamp(*at),
        },
        ExtEvent::Moved {
            id: u,
            channel,
            from,
            at,
        } => Event::Moved {
            id: id(u),
            channel: channel.0,
            from: from.map(|c| c.0),
            at: stamp(*at),
        },
        // The server sends it only with the scope.
        ExtEvent::Voice {
            id: u,
            channel,
            on,
            at,
        } => Event::Voice {
            id: id(u),
            channel: channel.0,
            on: *on,
            at: *at,
        },
        ExtEvent::Renamed { id: u, name } => Event::Renamed {
            id: id(u),
            name: name.clone(),
        },
        ExtEvent::Server(s) => Event::Server(server(s)),
        ExtEvent::Chat { channel, chat: c } => chat(*channel, c, me),
        ExtEvent::Granted(scopes) => Event::Granted {
            scopes: scope_names(*scopes),
        },
        ExtEvent::Welcome { .. }
        | ExtEvent::Online(_)
        | ExtEvent::Done { .. }
        | ExtEvent::Denied { .. }
        | ExtEvent::Pong
        | ExtEvent::Closed(_) => return None,
    })
}

pub fn done(re: u64, seq: Option<u64>) -> Event {
    Event::Done { re, seq }
}

pub fn denied(re: u64, why: &str) -> Event {
    Event::Denied {
        re,
        why: why.into(),
    }
}

/// `NoScope` reads `no_scope`: the wire name in snake case, so a value a
/// later server adds reads without a change here.
pub fn why(denied: Denied) -> String {
    let mut out = String::new();
    for c in format!("{denied:?}").chars() {
        if c.is_ascii_uppercase() && !out.is_empty() {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// What a plugin asks for. `re`, when given, comes back in the action's
/// `done` or `denied`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Say {
        re: Option<u64>,
        channel: ChannelId,
        text: String,
        mentions: Vec<Mention>,
    },
    Move {
        re: Option<u64>,
        channel: ChannelId,
    },
}

impl Action {
    pub fn re(&self) -> Option<u64> {
        match self {
            Self::Say { re, .. } | Self::Move { re, .. } => *re,
        }
    }
}

/// One line from a plugin, read.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    Act(Action),
    /// A `t` this API does not have.
    Unknown,
    /// Not an action the server would take. The runner answers `re`, when
    /// it can read one, with `denied` and `why` `invalid`, so no line can
    /// make the server close the link.
    Invalid {
        re: Option<u64>,
        why: String,
    },
}

#[derive(Deserialize)]
struct Say {
    re: Option<u64>,
    channel: u32,
    text: String,
    #[serde(default)]
    mentions: Vec<SayMention>,
}

#[derive(Deserialize)]
struct SayMention {
    user: String,
    start: u16,
    end: u16,
}

#[derive(Deserialize)]
struct Move {
    re: Option<u64>,
    channel: u32,
}

pub fn action(line: &str) -> Line {
    let value: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Line::Invalid {
                re: None,
                why: format!("not JSON: {e}"),
            };
        }
    };
    let re = value.get("re").and_then(Value::as_u64);
    let invalid = |why: String| Line::Invalid { re, why };
    let Some(t) = value.get("t").and_then(Value::as_str) else {
        return invalid("no \"t\"".into());
    };
    match t {
        "say" => {
            let say: Say = match serde_json::from_value(value) {
                Ok(s) => s,
                Err(e) => return invalid(format!("say: {e}")),
            };
            let mut mentions = Vec::with_capacity(say.mentions.len());
            for m in say.mentions {
                let Some(user) = parse_key(&m.user) else {
                    return invalid(format!("say: mention of {:?}, not 64 hex digits", m.user));
                };
                mentions.push(Mention {
                    user: UserId(user),
                    start: m.start,
                    end: m.end,
                });
            }
            if !valid_say(&say.text, false, None, None) {
                return invalid(
                    "say: the text is empty, too long, or has control characters".into(),
                );
            }
            if !valid_mentions(&say.text, &mentions) {
                return invalid("say: a mention does not span an @ and a name of the text".into());
            }
            Line::Act(Action::Say {
                re: say.re,
                channel: ChannelId(say.channel),
                text: say.text,
                mentions,
            })
        }
        "move" => match serde_json::from_value::<Move>(value) {
            Ok(m) => Line::Act(Action::Move {
                re: m.re,
                channel: ChannelId(m.channel),
            }),
            Err(e) => invalid(format!("move: {e}")),
        },
        _ => Line::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use howl_proto::{Availability, ChannelInfo, Color, SayId, VoiceId, VoiceState};

    use serde_json::json;

    use super::*;

    /// A time the server stamped.
    const AT: u64 = 1_766_000_000_456;

    #[test]
    fn every_scope_has_a_name() {
        let named = SCOPES.iter().fold(Scopes::NONE, |all, (_, s)| all | *s);
        assert_eq!(named, Scopes::ALL);
    }

    fn value(event: Event) -> Value {
        serde_json::to_value(event).unwrap()
    }

    fn uid(b: u8) -> UserId {
        UserId([b; 32])
    }

    fn a_user(b: u8, name: &str, bot: bool) -> User {
        User {
            id: uid(b),
            name: name.into(),
            voice: VoiceId(0),
            channel: ChannelId(1),
            state: VoiceState::default(),
            avatar: None,
            admin: false,
            color: Color::of(&[b; 32]),
            silenced: false,
            bot,
            availability: Availability::Online,
            note: None,
            playing: None,
        }
    }

    fn info() -> ServerInfo {
        ServerInfo {
            name: Some("自习室".into()),
            icon: None,
            channels: vec![ChannelInfo::new(ChannelId(1), "Lobby")],
            relay_bitrate: 0,
            relay_ceiling: 0,
            open: false,
            max_file: None,
        }
    }

    fn ann_says(text: &str, mentions: Vec<Mention>) -> ExtEvent {
        ExtEvent::Chat {
            channel: ChannelId(1),
            chat: Chat {
                seq: 7,
                from: uid(2),
                say_id: SayId([0; 6]),
                name: "阿青".into(),
                color: Color::of(&[2; 32]),
                at: 1_766_000_000_123,
                text: text.into(),
                mentions,
                image: None,
                file: None,
                bot: false,
                command: None,
                reply: None,
                recalled: None,
                sticker: None,
            },
        }
    }

    /// The bot's own name is the one an admin approved, which `users`
    /// shows, and not the new one its manifest asks for.
    #[test]
    fn hello_holds_the_whole_state() {
        let users = [a_user(1, "骰子", true), a_user(2, "阿青", false)];
        let grant = Scopes::PRESENCE | Scopes::CHAT_WRITE;
        let line = hello(&uid(1), "骰子 2", grant, &info(), &users);
        assert!(line.line().starts_with(r#"{"t":"hello","#));
        assert_eq!(
            value(line),
            json!({
                "t": "hello", "api": 1,
                "me": {"id": "01".repeat(32), "name": "骰子"},
                "scopes": ["presence", "chat.write"], "gates": [],
                "server": {"name": "自习室", "channels": [{"id": 1, "name": "Lobby"}]},
                "users": [
                    {"id": "01".repeat(32), "name": "骰子", "channel": 1, "bot": true},
                    {"id": "02".repeat(32), "name": "阿青", "channel": 1, "bot": false},
                ],
            })
        );
        let hidden = hello(&uid(1), "骰子 2", Scopes::NONE, &info(), &users[1..]);
        assert_eq!(value(hidden)["me"]["name"], "骰子 2");
    }

    #[test]
    fn each_event_reads_as_one_line() {
        let me = uid(1);
        let mention = Mention {
            user: me,
            start: 0,
            end: 7,
        };
        let cases = [
            (
                ann_says("@骰子 来一个", vec![mention]),
                json!({
                    "t": "chat", "channel": 1, "seq": 7, "at": 1_766_000_000_123u64,
                    "from": {"id": "02".repeat(32), "name": "阿青", "bot": false},
                    "text": "@骰子 来一个",
                    "mentions": [{"user": "01".repeat(32), "start": 0, "end": 7}],
                    "mentions_me": true,
                }),
            ),
            (
                ExtEvent::Joined(a_user(2, "阿青", false), AT),
                json!({"t": "joined", "user": {"id": "02".repeat(32), "name": "阿青", "channel": 1, "bot": false}, "at": AT}),
            ),
            (
                ExtEvent::Left(uid(2), Some(ChannelId(1)), AT),
                json!({"t": "left", "id": "02".repeat(32), "channel": 1, "at": AT}),
            ),
            (
                ExtEvent::Moved {
                    id: uid(2),
                    channel: ChannelId(3),
                    from: Some(ChannelId(1)),
                    at: AT,
                },
                json!({"t": "moved", "id": "02".repeat(32), "channel": 3, "from": 1, "at": AT}),
            ),
            // As a server of wire revision 4 or older sends them.
            (
                ExtEvent::Left(uid(2), None, 0),
                json!({"t": "left", "id": "02".repeat(32)}),
            ),
            (
                ExtEvent::Moved {
                    id: uid(2),
                    channel: ChannelId(3),
                    from: None,
                    at: 0,
                },
                json!({"t": "moved", "id": "02".repeat(32), "channel": 3}),
            ),
            (
                ExtEvent::Renamed {
                    id: uid(2),
                    name: "青".into(),
                },
                json!({"t": "renamed", "id": "02".repeat(32), "name": "青"}),
            ),
            (
                ExtEvent::Server(info()),
                json!({"t": "server", "name": "自习室", "channels": [{"id": 1, "name": "Lobby"}]}),
            ),
            (
                ExtEvent::Granted(Scopes::CHAT_MENTIONS | Scopes::CHAT_READ),
                json!({"t": "granted", "scopes": ["chat.mentions", "chat.read"]}),
            ),
        ];
        for (event, line) in cases {
            let read = Scopes::CHAT_READ;
            assert_eq!(super::event(&event, &me, read).map(value), Some(line));
        }
        let other = ann_says("hi", Vec::new());
        assert_eq!(
            value(super::event(&other, &me, Scopes::CHAT_READ).unwrap())["mentions_me"],
            false
        );
        for answered in [
            ExtEvent::Pong,
            ExtEvent::Done { re: 1, seq: None },
            ExtEvent::Online(Vec::new()),
        ] {
            assert!(super::event(&answered, &me, Scopes::ALL).is_none());
        }
    }

    /// With `presence.read`, each user says whether they are in voice, in
    /// `hello` and in `joined`, and `voice` reads with its time.
    #[test]
    fn presence_read_adds_voice() {
        let read = Scopes::PRESENCE | Scopes::PRESENCE_READ;
        let out = VoiceState {
            off: true,
            ..VoiceState::default()
        };
        let users = [User {
            state: out,
            ..a_user(2, "阿青", false)
        }];
        let line = value(hello(&uid(1), "骰子", read, &info(), &users));
        assert_eq!(line["scopes"], json!(["presence", "presence.read"]));
        assert_eq!(line["users"][0]["voice"], json!(false));
        let line = value(hello(&uid(1), "骰子", Scopes::PRESENCE, &info(), &users));
        assert_eq!(line["users"][0].get("voice"), None);
        let joined = ExtEvent::Joined(a_user(2, "阿青", false), AT);
        let line = value(super::event(&joined, &uid(1), read).unwrap());
        assert_eq!(line["user"]["voice"], json!(true));
        let voice = ExtEvent::Voice {
            id: uid(2),
            channel: ChannelId(1),
            on: false,
            at: AT,
        };
        assert_eq!(
            super::event(&voice, &uid(1), read).map(value),
            Some(json!({"t": "voice", "id": "02".repeat(32), "channel": 1, "on": false, "at": AT}))
        );
        assert_eq!(scope("presence.read"), Some(Scopes::PRESENCE_READ));
    }

    /// A message that invokes this bot's command reads as `command`
    /// alone; one that invokes another bot's reads as plain `chat`.
    #[test]
    fn a_command_of_this_bot_reads_as_command() {
        let invoking = |bot: u8| {
            let ExtEvent::Chat { channel, chat } = ann_says("/roll  2d20 ", Vec::new()) else {
                unreachable!()
            };
            let command = Some(howl_proto::Invoke {
                bot: uid(bot),
                name: "roll".into(),
            });
            ExtEvent::Chat {
                channel,
                chat: Chat { command, ..chat },
            }
        };
        let line = super::event(&invoking(1), &uid(1), Scopes::CHAT_COMMANDS).unwrap();
        assert!(line.line().starts_with(r#"{"t":"command","#));
        assert_eq!(
            value(line),
            json!({
                "t": "command", "channel": 1, "seq": 7, "at": 1_766_000_000_123u64,
                "from": {"id": "02".repeat(32), "name": "阿青", "bot": false},
                "name": "roll", "args": "2d20",
            })
        );
        let other = value(super::event(&invoking(3), &uid(1), Scopes::CHAT_COMMANDS).unwrap());
        assert_eq!(
            (other["t"].as_str(), other["text"].as_str()),
            (Some("chat"), Some("/roll  2d20 "))
        );
    }

    #[test]
    fn answers_carry_the_plugins_re() {
        assert_eq!(
            value(done(4, Some(9))),
            json!({"t": "done", "re": 4, "seq": 9})
        );
        assert_eq!(value(done(4, None)), json!({"t": "done", "re": 4}));
        assert_eq!(
            value(denied(5, &why(Denied::NoScope))),
            json!({"t": "denied", "re": 5, "why": "no_scope"})
        );
        assert_eq!(why(Denied::NoChannel), "no_channel");
        assert_eq!(why(Denied::NotAdmin), "not_admin");
    }

    #[test]
    fn each_action_line_reads() {
        let me = "01".repeat(32);
        let say = format!(
            r#"{{"t":"say","re":1,"channel":2,"text":"@阿青 🎲 4","mentions":[{{"user":"{me}","start":0,"end":7}}],"extra":true}}"#
        );
        assert_eq!(
            action(&say),
            Line::Act(Action::Say {
                re: Some(1),
                channel: ChannelId(2),
                text: "@阿青 🎲 4".into(),
                mentions: vec![Mention {
                    user: uid(1),
                    start: 0,
                    end: 7
                }],
            })
        );
        assert_eq!(
            action(r#"{"t":"say","channel":1,"text":"hi"}"#),
            Line::Act(Action::Say {
                re: None,
                channel: ChannelId(1),
                text: "hi".into(),
                mentions: Vec::new(),
            })
        );
        assert_eq!(
            action(r#"{"t":"move","re":3,"channel":4}"#),
            Line::Act(Action::Move {
                re: Some(3),
                channel: ChannelId(4)
            })
        );
    }

    #[test]
    fn an_unknown_t_is_ignored() {
        assert_eq!(action(r#"{"t":"verdict","id":1}"#), Line::Unknown);
    }

    #[test]
    fn a_bad_line_is_skipped_with_its_re() {
        let bad = |line: &str| match action(line) {
            Line::Invalid { re, .. } => re,
            other => panic!("{line}: {other:?}"),
        };
        assert_eq!(bad("{not json"), None);
        assert_eq!(bad("[1]"), None);
        assert_eq!(bad(r#"{"re":1}"#), Some(1));
        assert_eq!(bad(r#"{"t":"say","re":2,"channel":1}"#), Some(2));
        assert_eq!(bad(r#"{"t":"say","re":3,"channel":1,"text":" "}"#), Some(3));
        let long = "a".repeat(howl_proto::MAX_CHAT_CHARS + 1);
        assert_eq!(
            bad(&format!(
                r#"{{"t":"say","re":4,"channel":1,"text":"{long}"}}"#
            )),
            Some(4)
        );
        // A mention that spans no `@`: the server would close the link.
        let off = format!(
            r#"{{"t":"say","re":5,"channel":1,"text":"hi @x","mentions":[{{"user":"{}","start":0,"end":2}}]}}"#,
            "01".repeat(32)
        );
        assert_eq!(bad(&off), Some(5));
        let short = r#"{"t":"say","re":6,"channel":1,"text":"@x","mentions":[{"user":"01","start":0,"end":2}]}"#;
        assert_eq!(bad(short), Some(6));
        assert_eq!(bad(r#"{"t":"move","re":7,"channel":-1}"#), Some(7));
    }
}
