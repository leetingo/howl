//! When the server ends a link or a session, seen from the network.

use std::time::Duration;

use crate::common::{Session, Voice, corked, handshake, held, id, open, start};
use howl_proto::{
    ChannelId, ClientMsg, CloseReason, IDLE_TIMEOUT, Keypair, LinkError, PING_INTERVAL, SayId,
    ServerMsg, VoiceState,
};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::advance;

/// The server's login timeout, which it does not export.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(5);
/// Tokio's timers count whole milliseconds.
const TICK: Duration = Duration::from_millis(1);

#[tokio::test(start_paused = true)]
async fn a_login_must_finish_within_the_login_timeout() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut mute = TcpStream::connect(addr).await.unwrap();
        let quiet = TcpStream::connect(addr).await.unwrap();
        // The server accepts in order, so once this handshake is done its
        // timers for `mute` and `quiet` run too.
        let mut late = handshake(addr, &key, &Keypair::generate()).await;

        advance(LOGIN_TIMEOUT - TICK).await;
        // One deadline covers the handshake and the Open, so a handshake
        // this late leaves no time for the Open.
        let mut quiet = howl_proto::connect(quiet, &Keypair::generate(), &key)
            .await
            .unwrap();
        let name = "Late".to_owned();
        late.send(&open(&name, Some(admin))).await.unwrap();
        assert!(matches!(late.recv().await, Ok(ServerMsg::Welcome { .. })));

        advance(TICK).await;
        assert!(matches!(
            quiet.recv::<ServerMsg>().await,
            Err(LinkError::Closed)
        ));
        assert_eq!(mute.read(&mut [0; 1]).await.unwrap(), 0);
    })
    .await;
}

/// With howl-client's test that a session pings on its own, this shows that
/// a session left alone stays online.
#[tokio::test(start_paused = true)]
async fn a_user_stays_online_while_it_pings_and_is_dropped_after_the_idle_timeout() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        for _ in 0..3 * IDLE_TIMEOUT.as_secs() / PING_INTERVAL.as_secs() {
            advance(PING_INTERVAL).await;
            ann.send(ClientMsg::Ping).await;
            assert_eq!(ann.next().await, ServerMsg::Pong);
        }
        // Off the protocol's intervals, so a deadline that adds them up misses.
        advance(Duration::from_secs(7)).await;
        let bob_inv = ann.invite(false).await;

        advance(IDLE_TIMEOUT - TICK).await;
        let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
        let online: Vec<_> = bob.users.iter().map(|u| u.id).collect();
        assert_eq!(online, [ann.id, bob.id]);

        advance(TICK).await;
        assert_eq!(bob.next().await, ServerMsg::Left(ann.id));
        while ann.link.recv::<ServerMsg>().await.is_ok() {}
    })
    .await;
}

/// Any message keeps a link alive, not only a ping.
#[tokio::test(start_paused = true)]
async fn a_user_who_sends_other_requests_instead_of_pings_stays_online() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let gap = IDLE_TIMEOUT * 2 / 3;
        for muted in [true, false] {
            advance(gap).await;
            let state = VoiceState {
                off: false,
                muted,
                deafened: false,
            };
            ann.send(ClientMsg::SetState(state)).await;
            ann.until(&ServerMsg::State { id: ann.id, state }).await;
        }
        advance(gap).await;
        ann.send(ClientMsg::Ping).await;
        assert_eq!(ann.next().await, ServerMsg::Pong);
    })
    .await;
}

/// The relay passes on nothing that `gone` says, while `live` and `other`
/// hear each other, each at its own address.
async fn only_live_sessions_talk(gone: &mut Voice, live: &mut Voice, other: &mut Voice) {
    gone.say("ghost").await;
    live.say("live").await;
    other.say("other").await;
    assert_eq!(other.hear().await, (live.id, "live".into()));
    assert_eq!(live.hear().await, (other.id, "other".into()));
}

#[tokio::test(start_paused = true)]
async fn the_relay_forgets_a_session_that_is_replaced_or_leaves() {
    held(async {
        let (addr, key, admin) = start().await;
        let ann = Keypair::generate();
        let mut first = Session::log_in(addr, &key, &ann, &open("Ann", Some(admin)))
            .await
            .unwrap();
        let bob_inv = first.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
        first.voice.say("hi").await;
        assert_eq!(bob.voice.hear().await, (first.voice.id, "hi".into()));

        let second = Session::log_in(addr, &key, &ann, &open("Ann", None)).await;
        let mut second = second.unwrap();
        only_live_sessions_talk(&mut first.voice, &mut second.voice, &mut bob.voice).await;

        drop(second.link);
        // Bob hears Ann leave twice: replaced, then gone.
        for _ in 0..2 {
            bob.until(&ServerMsg::Left(id(&ann))).await;
        }
        let cy_inv = bob.invite(false).await;
        let mut cy = Session::join(addr, &key, "Cy", cy_inv).await;
        only_live_sessions_talk(&mut second.voice, &mut cy.voice, &mut bob.voice).await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_link_that_ends_during_its_login_leaves_no_user_online() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let ghost_inv = ann.invite(false).await;
        let bob_inv = ann.invite(false).await;
        let ghost = Keypair::generate();
        let mut ghost_link = corked(addr, &key, &ghost).await;
        // The empty message ends the link before the hub takes the Open, so
        // no one may ever hear of this user.
        let bad = ClientMsg::Say {
            channel: None,
            say_id: SayId::generate(),
            text: String::new(),
            mentions: Vec::new(),
            image: None,
            file: None,
            command: None,
            reply: None,
            sticker: None,
        };
        (ghost_link)
            .send_together(&open("Ghost", Some(ghost_inv)), &[bad])
            .await;
        while ghost_link.link.recv::<ServerMsg>().await.is_ok() {}

        let bob = Session::join(addr, &key, "Bob", bob_inv).await;
        loop {
            match ann.next().await {
                ServerMsg::Joined(u) if u.id == bob.id => break,
                ServerMsg::Joined(u) if u.id == id(&ghost) => panic!("Ann heard of the ghost"),
                ServerMsg::Left(gone) if gone == id(&ghost) => panic!("Ann heard of the ghost"),
                _ => {}
            }
        }
        assert!(bob.users.iter().all(|u| u.id != id(&ghost)));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_ping_sent_with_the_open_is_answered_after_the_welcome() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = corked(addr, &key, &Keypair::generate()).await;
        ann.send_together(&open("Ann", Some(admin)), &[ClientMsg::Ping])
            .await;
        let link = &mut ann.link;
        assert!(matches!(link.recv().await, Ok(ServerMsg::Welcome { .. })));
        assert!(matches!(link.recv().await, Ok(ServerMsg::History { .. })));
        assert!(matches!(link.recv().await, Ok(ServerMsg::Unread { .. })));
        assert!(matches!(link.recv().await, Ok(ServerMsg::Shares(_))));
        assert!(matches!(link.recv().await, Ok(ServerMsg::Admins(1))));
        assert!(matches!(link.recv().await, Ok(ServerMsg::Stickers(_))));
        // Ann's own presence line comes once the disk keeps it, before or
        // after the answer.
        let answer = loop {
            match link.recv::<ServerMsg>().await.unwrap() {
                ServerMsg::Presence { .. } => {}
                msg => break msg,
            }
        };
        assert_eq!(answer, ServerMsg::Pong);
    })
    .await;
}

/// A message of a later revision, which no client should send, costs
/// that message and keeps the session.
#[tokio::test(start_paused = true)]
async fn an_unknown_message_is_dropped_and_the_session_stays() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::log_in(addr, &key, &Keypair::generate(), &open("Ann", Some(admin)))
            .await
            .unwrap();
        // Variant 200 of `ClientMsg`, which has far fewer.
        ann.link.send(&200u32).await.unwrap();
        ann.send(ClientMsg::Ping).await;
        assert_eq!(ann.next().await, ServerMsg::Pong);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_request_before_the_open_ends_the_link_with_the_reason() {
    held(async {
        let (addr, key, _admin) = start().await;
        for first in [
            ClientMsg::Ping,
            ClientMsg::Move(ChannelId(1)),
            ClientMsg::SetState(Default::default()),
            ClientMsg::Say {
                channel: None,
                say_id: SayId::generate(),
                text: "hi".into(),
                mentions: Vec::new(),
                image: None,
                file: None,
                command: None,
                reply: None,
                sticker: None,
            },
            ClientMsg::Rename("Ann".into()),
        ] {
            let mut link = handshake(addr, &key, &Keypair::generate()).await;
            link.send(&first).await.unwrap();
            assert_eq!(
                link.recv::<ServerMsg>().await.unwrap(),
                ServerMsg::Closed(CloseReason::BadMessage)
            );
            assert!(matches!(
                link.recv::<ServerMsg>().await,
                Err(LinkError::Closed)
            ));
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_name_that_hides_characters_is_refused() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut link = handshake(addr, &key, &Keypair::generate()).await;
        let name = "\u{202E}nnA".to_owned();
        link.send(&open(&name, Some(admin))).await.unwrap();
        assert_eq!(
            link.recv::<ServerMsg>().await.unwrap(),
            ServerMsg::Closed(CloseReason::BadName)
        );
    })
    .await;
}
