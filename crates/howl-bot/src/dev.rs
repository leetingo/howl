//! `howl-bot dev`: the plugin on a server of its own, in this process, on
//! loopback with a database in memory, with its manifest's scopes
//! granted. A member named `dev` says each line of the input in the first
//! channel, as a command of the bot's when it starts with `/` and one's
//! name, and every other user's message comes out as `name: text`.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use howl_proto::{
    ClientMsg, Invoke, Keypair, Link, LinkError, Mention, Open, PING_INTERVAL, PublicKey, SayId,
    ServerKey, ServerMsg, Token, User, UserId, invoked, valid_say,
};
use howl_server::Server;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep_until};

use crate::manifest;
use crate::runner::{self, Options};
use crate::state::State;

const MEMBER: &str = "dev";

/// Runs the plugin in `dir` until `input` ends.
pub async fn dev(
    dir: PathBuf,
    trace: bool,
    input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> Result<(), String> {
    let manifest = manifest::read(&dir)?;
    let state_dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let state = State::open(state_dir.path()).map_err(|e| e.to_string())?;
    let bot = state.key().map_err(|e| e.to_string())?;
    let mut server = Server::bind(
        "127.0.0.1:0",
        Keypair::generate(),
        vec!["Lobby".into()],
        Path::new(":memory:"),
    )
    .await
    .map_err(|e| format!("cannot start the server: {e}"))?;
    server.set_open(true).map_err(|e| e.to_string())?;
    server
        .grant_extension(*bot.public(), &manifest.name, manifest.scopes)
        .map_err(|e| e.to_string())?;
    let addr = server.local_addr().map_err(|e| e.to_string())?;
    let key = server.public_key();
    state
        .set_server(&addr.to_string(), ServerKey(key))
        .map_err(|e| e.to_string())?;
    let (_stop, stopped) = oneshot::channel::<()>();
    let serving = tokio::spawn(server.run(async {
        let _ = stopped.await;
    }));
    // The member joins first, so it sees the bot join.
    let mut member = Member::join(&addr.to_string(), &key, MEMBER, None)
        .await
        .map_err(|e| format!("the dev member could not join: {e}"))?;
    let mut names: HashMap<UserId, String> = member
        .users
        .iter()
        .map(|u| (u.id, u.name.clone()))
        .collect();
    let options = Options {
        plugin: dir,
        state: state_dir.path().to_owned(),
        link: None,
        trace,
    };
    let mut runner = tokio::spawn(runner::run(options));
    eprintln!(
        "howl-bot dev: type a line to say it; @{} mentions the bot{}",
        manifest.name,
        match manifest.commands.first() {
            Some(c) => format!(", /{} invokes its command", c.name),
            None => String::new(),
        }
    );
    let bot = UserId(*bot.public());
    let mut lines = BufReader::new(input).lines();
    let mut ping = Instant::now() + PING_INTERVAL;
    let ended = loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    let text = line.trim();
                    if !valid_say(text, false, None, None) {
                        continue;
                    }
                    let mentions = mentions(text, bot, &manifest.name);
                    let declared = |name: &str| manifest.commands.iter().any(|c| c.name == name);
                    let command = invoked(text).filter(|(name, _)| declared(name));
                    let command = command.map(|(name, _)| Invoke {
                        bot,
                        name: name.into(),
                    });
                    if let Err(e) = member.say(text, mentions, command).await {
                        break Err(format!("the dev member's link failed: {e}"));
                    }
                }
                Ok(None) => break Ok(()),
                Err(e) => break Err(e.to_string()),
            },
            msg = member.recv() => match msg {
                Ok(msg) if !matches!(msg, ServerMsg::Closed(_)) => {
                    let Some(shown) = show(&msg, member.id, &mut names) else {
                        continue;
                    };
                    if output.write_all(shown.as_bytes()).await.is_err() {
                        break Ok(());
                    }
                    let _ = output.flush().await;
                }
                Ok(ServerMsg::Closed(reason)) => {
                    break Err(format!("the server closed the dev member's link: {reason:?}"));
                }
                Ok(_) | Err(LinkError::Unknown(_)) => {}
                Err(e) => break Err(format!("the dev member's link failed: {e}")),
            },
            ran = &mut runner => break match ran {
                Ok(Err(why)) => Err(why),
                Err(e) => Err(format!("the runner failed: {e}")),
            },
            () = sleep_until(ping) => {
                ping = Instant::now() + PING_INTERVAL;
                if let Err(e) = member.send(&ClientMsg::Ping).await {
                    break Err(format!("the dev member's link failed: {e}"));
                }
            }
        }
    };
    runner.abort();
    serving.abort();
    ended
}

/// The line of `msg` the dev member shows, which `me` did not cause:
/// `name: text` for a chat message, `* name joined` and `* name left`.
fn show(msg: &ServerMsg, me: UserId, names: &mut HashMap<UserId, String>) -> Option<String> {
    Some(match msg {
        ServerMsg::Chat { chat, .. } if chat.from != me => {
            format!("{}: {}\n", chat.name, chat.text)
        }
        ServerMsg::Joined(u) if u.id != me => {
            names.insert(u.id, u.name.clone());
            format!("* {} joined\n", u.name)
        }
        ServerMsg::Left(id) => format!("* {} left\n", names.remove(id)?),
        ServerMsg::Renamed { id, name } => {
            names.insert(*id, name.clone());
            return None;
        }
        _ => return None,
    })
}

/// Each `@name` of the bot in `text`.
fn mentions(text: &str, bot: UserId, name: &str) -> Vec<Mention> {
    let at = format!("@{name}");
    text.match_indices(&at)
        .take(howl_proto::MAX_MENTIONS)
        .map(|(start, _)| Mention {
            user: bot,
            start: start as u16,
            end: (start + at.len()) as u16,
        })
        .collect()
}

/// A member's session that says chat messages and reads what the server
/// sends: the dev mode's user, and the tests'.
pub struct Member {
    pub id: UserId,
    /// Online as the session began.
    pub users: Vec<User>,
    link: Link<TcpStream>,
}

impl Member {
    /// Joins the server at `addr` with a new key as `name`, with `invite`
    /// unless the server is open.
    pub async fn join(
        addr: &str,
        key: &PublicKey,
        name: &str,
        invite: Option<Token>,
    ) -> io::Result<Self> {
        let me = Keypair::generate();
        let stream = TcpStream::connect(addr).await?;
        let mut link = howl_proto::connect(stream, &me, key)
            .await
            .map_err(io::Error::other)?;
        let open = Open::Session {
            name: name.into(),
            avatar: None,
            invite,
            off: false,
            channel: None,
            recalled: 0,
        };
        link.send(&open).await.map_err(io::Error::other)?;
        loop {
            match link.recv().await.map_err(io::Error::other)? {
                ServerMsg::Welcome { users, .. } => {
                    return Ok(Self {
                        id: UserId(*me.public()),
                        users,
                        link,
                    });
                }
                ServerMsg::Closed(reason) => {
                    return Err(io::Error::other(format!("closed: {reason:?}")));
                }
                _ => {}
            }
        }
    }

    pub async fn send(&mut self, msg: &ClientMsg) -> Result<(), LinkError> {
        self.link.send(msg).await
    }

    /// Says `text` in this member's channel, which may invoke `command`.
    pub async fn say(
        &mut self,
        text: &str,
        mentions: Vec<Mention>,
        command: Option<Invoke>,
    ) -> Result<(), LinkError> {
        let say = ClientMsg::Say {
            say_id: SayId::generate(),
            text: text.into(),
            mentions,
            image: None,
            file: None,
            channel: None,
            command,
            reply: None,
            sticker: None,
        };
        self.link.send(&say).await
    }

    /// Cancel-safe, as `Link::recv`.
    pub async fn recv(&mut self) -> Result<ServerMsg, LinkError> {
        self.link.recv().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_at_name_of_the_bot_is_a_mention() {
        let bot = UserId([1; 32]);
        let found = mentions("@骰子 来 @骰子", bot, "骰子");
        assert_eq!(
            found,
            [
                Mention {
                    user: bot,
                    start: 0,
                    end: 7
                },
                Mention {
                    user: bot,
                    start: 12,
                    end: 19
                },
            ]
        );
        assert!(howl_proto::valid_mentions("@骰子 来 @骰子", &found));
        assert!(mentions("骰子", bot, "骰子").is_empty());
    }
}
