//! Users out of voice and availability, and presence lines, seen from
//! real sessions.

use crate::common::{Session, handshake, held, open, released, start, start_with};
use howl_proto::{Availability, ClientMsg, Game, Keypair, Open, ServerMsg, Spot, User, VoiceState};
use howl_server::OFFLINE_GRACE;
use tokio::time::advance;

const OFF: VoiceState = VoiceState {
    off: true,
    muted: false,
    deafened: false,
};

/// `who` sets `state`, and each of `seen` reads up to `news` of it.
async fn sets(who: &mut Session, state: VoiceState, news: VoiceState, seen: &mut [&mut Session]) {
    who.send(ClientMsg::SetState(state)).await;
    let id = who.id;
    who.until(&ServerMsg::State { id, state }).await;
    for member in seen {
        member.until(&ServerMsg::State { id, state: news }).await;
    }
}

/// The next datagram heard shows that none sent before it was relayed:
/// the relay keeps the order, and so does loopback.
#[tokio::test(start_paused = true)]
async fn a_user_out_of_voice_neither_talks_nor_hears_until_back() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let invite = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", invite).await;

        sets(&mut ann, OFF, OFF, &mut [&mut bob]).await;
        ann.voice.say("unheard").await;
        bob.voice.say("not for Ann").await;
        let open = VoiceState::default();
        sets(&mut ann, open, open, &mut [&mut bob]).await;
        bob.voice.say("back").await;
        assert_eq!(ann.voice.hear().await, (bob.voice.id, "back".into()));
        ann.voice.say("heard").await;
        assert_eq!(bob.voice.hear().await, (ann.voice.id, "heard".into()));
    })
    .await;
}

/// A peer of wire revision 2 knows no `off` and no availability: it sees
/// a user out of voice as muted and deafened, in the news and in a later
/// Welcome, and hears nothing of their availability.
#[tokio::test(start_paused = true)]
async fn an_older_peer_sees_a_user_out_of_voice_as_muted_and_deafened() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let invite = ann.invite(false).await;
        let old = |invite| async move {
            let me = Keypair::generate();
            let open = open("Bob", Some(invite));
            (Session::log_in_as(addr, &key, &me, &open, released(2)).await).unwrap()
        };
        let mut bob = old(invite).await;
        let shown = VoiceState {
            off: false,
            muted: true,
            deafened: true,
        };

        sets(&mut ann, OFF, shown, &mut [&mut bob]).await;
        ann.send(ClientMsg::SetAvailability {
            availability: Availability::Busy,
            note: Some("lunch".into()),
        })
        .await;
        let id = ann.id;
        let news = ServerMsg::Availability {
            id,
            availability: Availability::Busy,
            note: Some("lunch".into()),
        };
        ann.until(&news).await;
        bob.send(ClientMsg::Ping).await;
        assert_eq!(bob.next().await, ServerMsg::Pong, "no Availability");

        let invite = ann.invite(false).await;
        let cy = old(invite).await;
        let seen: &User = cy.users.iter().find(|u| u.id == id).unwrap();
        assert_eq!(seen.state, shown);
        assert_eq!(seen.availability, Availability::Online);
        assert_eq!(seen.note, None);
    })
    .await;
}

/// A peer of wire revision 5 knows no game played: it hears nothing of
/// one, in the news or in a later Welcome, and keeps its link; a peer of
/// this build hears both.
#[tokio::test(start_paused = true)]
async fn a_game_played_reaches_only_peers_of_revision_6() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let (invite, other) = (ann.invite(false).await, ann.invite(false).await);
        let old = |invite| async move {
            let me = Keypair::generate();
            let open = open("Bob", Some(invite));
            (Session::log_in_as(addr, &key, &me, &open, released(5)).await).unwrap()
        };
        let mut bob = old(invite).await;
        let playing = Game::new(570, "Dota 2", Some("刀塔 2"));
        ann.send(ClientMsg::SetPlaying(playing.clone())).await;
        let id = ann.id;
        let news = ServerMsg::Playing {
            id,
            playing: playing.clone(),
        };
        ann.until(&news).await;
        bob.send(ClientMsg::Ping).await;
        loop {
            match bob.link.recv().await.unwrap() {
                ServerMsg::Pong => break,
                ServerMsg::Playing { .. } => panic!("a Playing at revision 5"),
                _ => {}
            }
        }
        let seen = |s: &Session| {
            let ann = s.users.iter().find(|u| u.id == id).unwrap();
            ann.playing.clone()
        };
        assert_eq!(seen(&old(other).await), None);
        let invite = ann.invite(false).await;
        let cy = Session::join(addr, &key, "Cy", invite).await;
        assert_eq!(seen(&cy), playing);
    })
    .await;
}

/// A peer of wire revision 5 hears each presence line, and finds the lines
/// in a channel's history; a peer of revision 4 hears none and keeps its
/// link.
#[tokio::test(start_paused = true)]
async fn presence_lines_reach_only_peers_of_revision_5() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let lobby = ann.server.channels[0].id;
        let invite = ann.invite(false).await;
        let open_bob = open("Bob", Some(invite));
        let bob_key = Keypair::generate();
        let mut bob = Session::log_in_as(addr, &key, &bob_key, &open_bob, released(4))
            .await
            .unwrap();
        let on = Spot {
            channel: lobby,
            voice: true,
        };
        let (channel, line) = ann.line().await;
        assert_eq!(
            (channel, line.user, line.from, line.to),
            (lobby, bob.id, None, Some(on))
        );

        sets(&mut ann, OFF, OFF, &mut [&mut bob]).await;
        let (_, line) = ann.line().await;
        let off = Spot { voice: false, ..on };
        assert_eq!(
            (line.user, line.from, line.to),
            (ann.id, Some(on), Some(off))
        );
        bob.send(ClientMsg::Ping).await;
        loop {
            match bob.link.recv().await.unwrap() {
                ServerMsg::Pong => break,
                ServerMsg::Presence { .. } => panic!("a presence line at revision 4"),
                _ => {}
            }
        }

        let invite = ann.invite(false).await;
        let mut cy = handshake(addr, &key, &Keypair::generate()).await;
        cy.send(&open("Cy", Some(invite))).await.unwrap();
        assert!(matches!(
            cy.recv().await.unwrap(),
            ServerMsg::Welcome { .. }
        ));
        let ServerMsg::History { events, .. } = cy.recv().await.unwrap() else {
            panic!("no History")
        };
        let went: Vec<_> = events.iter().map(|e| (e.user, e.to)).collect();
        assert_eq!(
            went,
            [(ann.id, Some(on)), (bob.id, Some(on)), (ann.id, Some(off))]
        );
    })
    .await;
}

/// A login that names a channel lands there: one presence line there, none
/// in the first channel, and its history is that channel's.
#[tokio::test(start_paused = true)]
async fn a_login_lands_in_the_channel_it_names() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let side = ann.server.channels[1].id;
        let invite = ann.invite(false).await;
        let mut bob = handshake(addr, &key, &Keypair::generate()).await;
        let Open::Session {
            name,
            avatar,
            invite,
            off,
            ..
        } = open("Bob", Some(invite))
        else {
            unreachable!()
        };
        let open = Open::Session {
            name,
            avatar,
            invite,
            off,
            channel: Some(side),
            recalled: 0,
        };
        bob.send(&open).await.unwrap();
        let ServerMsg::Welcome { users, .. } = bob.recv().await.unwrap() else {
            panic!("no Welcome")
        };
        let me = users.iter().find(|u| u.name == "Bob").unwrap();
        assert_eq!(me.channel, side);
        let ServerMsg::History { channel, .. } = bob.recv().await.unwrap() else {
            panic!("no History")
        };
        assert_eq!(channel, side);
        let (channel, line) = ann.line().await;
        let to = Spot {
            channel: side,
            voice: true,
        };
        assert_eq!(
            (channel, line.user, line.from, line.to),
            (side, me.id, None, Some(to))
        );
    })
    .await;
}

/// Reads up to the answer to a ping, and fails on a presence line before
/// it.
async fn no_line(who: &mut Session) {
    who.send(ClientMsg::Ping).await;
    loop {
        match who.link.recv().await.unwrap() {
            ServerMsg::Pong => return,
            ServerMsg::Presence { presence, .. } => panic!("a presence line: {presence:?}"),
            _ => {}
        }
    }
}

/// A user whose link drops and who logs in again within the grace leaves
/// no presence line; once their link drops for good, they go offline
/// when the grace passes, while the online list drops them at once.
#[tokio::test(start_paused = true)]
async fn a_dropped_link_goes_offline_only_once_the_grace_passes() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let lobby = ann.server.channels[0].id;
        let invite = ann.invite(false).await;
        let bob_key = Keypair::generate();
        let open_bob = open("Bob", Some(invite));
        let bob = Session::log_in(addr, &key, &bob_key, &open_bob).await;
        let bob = bob.unwrap();
        let id = bob.id;
        ann.line().await;

        drop(bob);
        ann.until(&ServerMsg::Left(id)).await;
        let open_bob = open("Bob", None);
        let bob = Session::log_in(addr, &key, &bob_key, &open_bob).await;
        let mut bob = bob.unwrap();
        for _ in 0..3 {
            advance(OFFLINE_GRACE / 2).await;
            no_line(&mut ann).await;
            no_line(&mut bob).await;
        }

        drop(bob);
        ann.until(&ServerMsg::Left(id)).await;
        advance(OFFLINE_GRACE / 2).await;
        no_line(&mut ann).await;
        advance(OFFLINE_GRACE / 2).await;
        let (channel, line) = ann.line().await;
        let on = Spot {
            channel: lobby,
            voice: true,
        };
        assert_eq!(
            (channel, line.user, line.from, line.to),
            (lobby, id, Some(on), None)
        );
    })
    .await;
}
