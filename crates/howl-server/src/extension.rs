//! One task per extension link. It reads the extension's actions at a
//! session's pace and passes on what the hub tells it. It reads no
//! `ClientMsg`, so no extension can reach a member's or an admin's request.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use howl_proto::{
    CloseReason, ExtAct, ExtEvent, Hash, IDLE_TIMEOUT, Link, LinkError, MOVE_BURST, MOVE_REFILL,
    RATE_BURST, RATE_WINDOW, Token, UserId, Wants, bound_commands, valid_mentions, valid_name,
    valid_say,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout};

use crate::hub::{Act, Ending, ExtLogin, OUTBOX, Outbox, ToHub};
use crate::pace::{Bucket, Window};
use crate::{HandshakePermit, WRITE_TIMEOUT, log};

/// The read and move budgets of each extension, by its key. They outlast
/// its links, so a link that follows or replaces another starts with what
/// the last one left: linking again buys no more than the one read that
/// waits for the login. Only a key the hub let in gets budgets, so they
/// number at most the extensions registered while the server runs.
#[derive(Clone, Default)]
pub struct Paces(Arc<Mutex<HashMap<UserId, Pace>>>);

struct Pace {
    reads: Window,
    /// Each move goes to everyone online, as a member's does.
    moves: Bucket,
}

impl Paces {
    /// Runs `f` on the budgets of `id` and the time now, which is no
    /// earlier than any spend of another link of `id` before.
    fn with<T>(&self, id: UserId, f: impl FnOnce(&mut Pace, Instant) -> T) -> T {
        let mut all = self.0.lock().unwrap();
        let pace = all.entry(id).or_insert_with(|| Pace {
            reads: Window::new(RATE_BURST, RATE_WINDOW),
            moves: Bucket::new(MOVE_REFILL * MOVE_BURST as u32),
        });
        f(pace, Instant::now())
    }
}

/// What `Open::Extension` gives.
pub struct Opened {
    pub name: String,
    pub avatar: Option<Hash>,
    pub link: Option<Token>,
    pub wants: Wants,
}

/// Serves the link of the extension `id` until it ends, and says how, as
/// `conn::serve` does for a session.
pub async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    mut link: Link<S>,
    (id, ip, conn): (UserId, IpAddr, u64),
    opened: Opened,
    hub: mpsc::Sender<ToHub>,
    paces: Paces,
    mut handshake: Option<HandshakePermit>,
) -> Ending {
    let Opened {
        name,
        avatar,
        link: token,
        mut wants,
    } = opened;
    if !valid_name(&name) {
        return closed(&mut link, CloseReason::BadName).await;
    }
    if !valid_name(&wants.version) {
        return closed(&mut link, CloseReason::BadMessage).await;
    }
    // Unlike a bad name, which would pass the bot off as someone, a bad
    // command or about only loses itself: the runner of another build
    // may bound them otherwise.
    bound_commands(&mut wants.about, &mut wants.commands);
    let (tx, mut rx) = mpsc::channel(OUTBOX);
    let (close, mut closing) = oneshot::channel();
    let (saved, unsaved) = oneshot::channel();
    // As a session's: the Welcome waits until the disk keeps the
    // extension.
    let mut unsaved = Some(unsaved);
    let login = ExtLogin {
        id,
        name,
        avatar,
        link: token,
        wants,
        ip,
        conn,
        rev: link.rev(),
        out: Outbox { tx, close },
        saved,
    };
    if hub.send(ToHub::Extension(login)).await.is_err() {
        return Ending::Lost;
    }
    let mut idle = Instant::now() + IDLE_TIMEOUT;
    // Until the hub lets the link in, it reads one action, which waits
    // here, and spends nothing of its key's.
    let mut held: Option<ExtAct> = None;
    loop {
        let mut paused = None;
        if unsaved.is_none() {
            paused = paces.with(id, |p, now| p.reads.wait(1, now));
        }
        if let Some(act) = held.take() {
            let moves = matches!(act, ExtAct::Move { .. });
            let wait = || {
                paces.with(id, |p, now| {
                    let wait = p.moves.wait(MOVE_REFILL, now);
                    if wait.is_none() {
                        p.moves.take(MOVE_REFILL, now);
                    }
                    wait
                })
            };
            if unsaved.is_some() {
                held = Some(act);
            } else if let Some(at) = moves.then(wait).flatten() {
                paused = Some(at);
                held = Some(act);
            } else {
                let act = Act::Ext(act);
                if hub.send(ToHub::Act { id, conn, act }).await.is_err() {
                    break Ending::Lost;
                }
            }
        }
        tokio::select! {
            biased;
            reason = &mut closing => {
                let Ok(reason) = reason else { break Ending::Lost };
                break closed(&mut link, reason).await;
            }
            heard = async { unsaved.as_mut().unwrap().await }, if unsaved.is_some() => {
                if heard.is_err() {
                    break Ending::Lost;
                }
                unsaved = None;
                drop(handshake.take());
            }
            Some(event) = rx.recv(), if unsaved.is_none() => {
                if !matches!(timeout(WRITE_TIMEOUT, link.send(&event)).await, Ok(Ok(()))) {
                    break Ending::Lost;
                }
            }
            act = link.recv::<ExtAct>(), if held.is_none() && paused.is_none() => {
                if unsaved.is_none() {
                    paces.with(id, |p, now| p.reads.spend(1, now));
                }
                idle = Instant::now() + IDLE_TIMEOUT;
                match act {
                    Ok(ExtAct::Say { text, mentions, .. })
                        if !valid_say(&text, false, None, None) || !valid_mentions(&text, &mentions) =>
                    {
                        break closed(&mut link, CloseReason::BadMessage).await;
                    }
                    Ok(act) => held = Some(act),
                    // A later revision's action: it costs a read and nothing
                    // more.
                    Err(LinkError::Unknown(e)) => log(format_args!("dropped an action from {id}: {e}")),
                    Err(LinkError::Decode(_)) => {
                        break closed(&mut link, CloseReason::BadMessage).await;
                    }
                    Err(_) => break Ending::Lost,
                }
            }
            () = sleep_until(paused.unwrap_or(idle)), if paused.is_some() => {}
            () = sleep_until(idle) => break Ending::Lost,
        }
    }
}

/// Tells the extension why its link closes, and ends it.
pub async fn closed<S: AsyncRead + AsyncWrite + Unpin>(
    link: &mut Link<S>,
    reason: CloseReason,
) -> Ending {
    let _ = timeout(WRITE_TIMEOUT, link.send(&ExtEvent::Closed(reason))).await;
    Ending::Closed(reason)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use howl_proto::{ChannelId, Keypair, Scopes};
    use tokio::io::DuplexStream;
    use tokio::time::sleep;

    use super::*;

    /// A link of the extension `me` that `serve` runs with `paces`, which
    /// the test, in the hub's place, lets in at once; the link runs while
    /// its outbox is held.
    async fn let_in(
        me: &Keypair,
        paces: &Paces,
    ) -> (Link<DuplexStream>, mpsc::Receiver<ToHub>, Outbox<ExtEvent>) {
        let (client, server) = tokio::io::duplex(1 << 16);
        let key = Keypair::generate();
        let public = *key.public();
        let accepting = tokio::spawn(async move { howl_proto::accept(server, &key).await });
        let link = howl_proto::connect(client, me, &public).await.unwrap();
        let (served, peer) = accepting.await.unwrap().unwrap();
        let (hub, mut from_link) = mpsc::channel(1);
        let opened = Opened {
            name: "Dice".into(),
            avatar: None,
            link: None,
            wants: Wants {
                api: 1,
                version: "1".into(),
                scopes: Scopes::ALL,
                about: String::new(),
                commands: Vec::new(),
            },
        };
        let at = (UserId(peer), [127, 0, 0, 1].into(), 1);
        tokio::spawn(serve(served, at, opened, hub, paces.clone(), None));
        let Some(ToHub::Extension(login)) = from_link.recv().await else {
            panic!("no login")
        };
        login.saved.send(()).unwrap();
        (link, from_link, login.out)
    }

    /// Sends `n` of `act`, each once the hub got the one before.
    async fn sent(
        link: &mut Link<DuplexStream>,
        hub: &mut mpsc::Receiver<ToHub>,
        n: usize,
        act: ExtAct,
    ) {
        for _ in 0..n {
            link.send(&act).await.unwrap();
            assert!(matches!(hub.recv().await, Some(ToHub::Act { .. })));
        }
    }

    /// A key's reads and moves outlast its link: the next link of the key
    /// waits for what the last one spent. A burst of moves spends a
    /// second's reads too, and two moves are back by the time it reads on.
    #[tokio::test(start_paused = true)]
    async fn a_new_link_of_a_key_starts_with_what_the_last_one_spent() {
        let moving = ExtAct::Move {
            re: 1,
            channel: ChannelId(1),
        };
        for (batches, act, wait) in [
            (&[20][..], ExtAct::Ping, Duration::from_secs(1)),
            (&[20, 2], moving, Duration::from_millis(500)),
        ] {
            let (me, paces) = (Keypair::generate(), Paces::default());
            let (mut first, mut hub, _out) = let_in(&me, &paces).await;
            for &n in batches {
                sleep(RATE_WINDOW).await;
                let start = Instant::now();
                sent(&mut first, &mut hub, n, act.clone()).await;
                assert_eq!(start.elapsed(), Duration::ZERO);
            }
            let (mut second, mut hub, _out) = let_in(&me, &paces).await;
            let start = Instant::now();
            sent(&mut second, &mut hub, 1, act).await;
            assert_eq!(start.elapsed(), wait);
        }
    }
}
