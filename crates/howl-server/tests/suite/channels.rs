//! Channels and voice states, seen from real sessions.
//!
//! A check that some voice did not arrive sends voice that must arrive after
//! it: the relay handles datagrams in order, and loopback keeps the order, so
//! the next datagram heard shows that the earlier one was not relayed.

use crate::common::{Session, handshake, held, start_with};
use howl_proto::ClientMsg::{Move, SetState};
use howl_proto::{
    ChannelId, ClientMsg, CloseReason, Keypair, MANAGE_BURST, MANAGE_WINDOW, MAX_CHANNELS,
    RELAY_BITRATES, ServerMsg, VoiceState,
};
use howl_server::Server;

const LOBBY: ChannelId = ChannelId(1);
const SIDE: ChannelId = ChannelId(2);

const DEAF: VoiceState = VoiceState {
    muted: false,
    deafened: true,
};
const MUTED: VoiceState = VoiceState {
    muted: true,
    deafened: false,
};
const OPEN: VoiceState = VoiceState {
    muted: false,
    deafened: false,
};

/// `who` moves, and each of `seen` reads up to the news of it. The hub queues
/// the move for the relay before the news, and the relay applies what is
/// queued before each datagram, so voice sent after this follows the move.
async fn moves(who: &mut Session, channel: ChannelId, seen: &mut [&mut Session]) {
    let news = ServerMsg::Moved {
        id: who.id,
        channel,
        by: None,
    };
    who.send(ClientMsg::Move(channel)).await;
    who.until(&news).await;
    for member in seen {
        member.until(&news).await;
    }
}

async fn sets(who: &mut Session, state: VoiceState, seen: &mut [&mut Session]) {
    let news = ServerMsg::State { id: who.id, state };
    who.send(ClientMsg::SetState(state)).await;
    who.until(&news).await;
    for member in seen {
        member.until(&news).await;
    }
}

#[tokio::test(start_paused = true)]
async fn voice_reaches_only_the_same_channel_and_follows_a_move() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let bob_inv = ann.invite(false).await;
        let cy_inv = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
        let mut cy = Session::join(addr, &key, "Cy", cy_inv).await;
        moves(&mut cy, SIDE, &mut [&mut ann, &mut bob]).await;

        ann.voice.say("lobby only").await;
        assert_eq!(bob.voice.hear().await, (ann.voice.id, "lobby only".into()));
        cy.voice.say("side only").await;

        moves(&mut cy, LOBBY, &mut [&mut ann, &mut bob]).await;
        ann.voice.say("all of lobby").await;
        let heard = (ann.voice.id, "all of lobby".into());
        assert_eq!(cy.voice.hear().await, heard, "Cy heard the Lobby from Side");
        assert_eq!(
            bob.voice.hear().await,
            heard,
            "Bob heard Side from the Lobby"
        );
        cy.voice.say("back").await;
        assert_eq!(ann.voice.hear().await, (cy.voice.id, "back".into()));
        assert_eq!(bob.voice.hear().await, (cy.voice.id, "back".into()));

        moves(&mut bob, SIDE, &mut [&mut ann, &mut cy]).await;
        ann.voice.say("bob left").await;
        assert_eq!(cy.voice.hear().await, (ann.voice.id, "bob left".into()));
        bob.voice.say("alone").await;
        moves(&mut bob, LOBBY, &mut [&mut ann, &mut cy]).await;
        cy.voice.say("together").await;
        assert_eq!(
            bob.voice.hear().await,
            (cy.voice.id, "together".into()),
            "Bob heard the Lobby from Side"
        );
        assert_eq!(
            ann.voice.hear().await,
            (cy.voice.id, "together".into()),
            "Ann heard Side from the Lobby"
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_deafened_user_gets_no_voice_and_a_muted_user_sends_none() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let bob_inv = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;

        sets(&mut bob, DEAF, &mut [&mut ann]).await;
        ann.voice.say("unheard").await;
        bob.voice.say("a deaf user still talks").await;
        assert_eq!(
            ann.voice.hear().await,
            (bob.voice.id, "a deaf user still talks".into())
        );
        sets(&mut bob, OPEN, &mut [&mut ann]).await;
        ann.voice.say("heard").await;
        assert_eq!(bob.voice.hear().await, (ann.voice.id, "heard".into()));

        sets(&mut ann, MUTED, &mut [&mut bob]).await;
        ann.voice.say("muted").await;
        bob.voice.say("a muted user still hears").await;
        assert_eq!(
            ann.voice.hear().await,
            (bob.voice.id, "a muted user still hears".into())
        );
        sets(&mut ann, OPEN, &mut [&mut bob]).await;
        ann.voice.say("open").await;
        assert_eq!(bob.voice.hear().await, (ann.voice.id, "open".into()));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn moves_and_states_reach_everyone_once_and_a_newcomer_sees_them() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let dee_inv = ann.invite(false).await;
        let bob_inv = ann.invite(false).await;
        let mut dee = Session::join(addr, &key, "Dee", dee_inv).await;
        let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
        assert_eq!(
            (bob.users[0].channel, bob.users[0].state),
            (LOBBY, OPEN),
            "a new session is in the first channel"
        );
        while !matches!(ann.next().await, ServerMsg::Joined(u) if u.id == bob.id) {}

        // Each link's last request changes something, and each link's news
        // keeps its order, so news repeated for a request that changes nothing
        // would come before the last.
        let bob_last = ServerMsg::State {
            id: bob.id,
            state: DEAF,
        };
        for msg in [Move(SIDE), Move(SIDE), SetState(DEAF)] {
            bob.send(msg).await;
        }
        // Bob is in Side before Ann starts, so her news must cross channels.
        dee.until(&bob_last).await;
        for msg in [SetState(MUTED), SetState(MUTED), Move(LOBBY), Move(SIDE)] {
            ann.send(msg).await;
        }
        let ann_last = ServerMsg::Moved {
            id: ann.id,
            channel: SIDE,
            by: None,
        };
        let bob_moved = ServerMsg::Moved {
            id: bob.id,
            channel: SIDE,
            by: None,
        };
        let ann_muted = ServerMsg::State {
            id: ann.id,
            state: MUTED,
        };
        // Each mover also gets the history of where it went.
        let history = ServerMsg::History {
            channel: SIDE,
            chats: Vec::new(),
        };
        let want = vec![
            bob_moved.clone(),
            bob_last.clone(),
            ann_muted,
            ann_last.clone(),
            history.clone(),
        ];
        // A move to the mover's own channel is answered to the mover alone.
        let ann_stays = ServerMsg::Moved {
            id: ann.id,
            channel: LOBBY,
            by: None,
        };
        for (member, own) in [(&mut ann, ann_stays), (&mut bob, bob_moved)] {
            let mut want = want.clone();
            want.push(own);
            want.sort_by_key(|m| format!("{m:?}"));
            let mut got = Vec::new();
            while !(got.contains(&bob_last) && got.contains(&ann_last) && got.contains(&history)) {
                got.push(member.next().await);
            }
            got.sort_by_key(|m| format!("{m:?}"));
            assert_eq!(got, want);
        }

        let cy_inv = dee.invite(false).await;
        let cy = Session::join(addr, &key, "Cy", cy_inv).await;
        let mut seen: Vec<_> = cy
            .users
            .iter()
            .map(|u| (u.id, u.channel, u.state))
            .collect();
        seen.sort_by_key(|(id, ..)| id.to_string());
        let mut want = vec![
            (ann.id, SIDE, MUTED),
            (bob.id, SIDE, DEAF),
            (dee.id, LOBBY, OPEN),
            (cy.id, LOBBY, OPEN),
        ];
        want.sort_by_key(|(id, ..)| id.to_string());
        assert_eq!(seen, want);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_request_out_of_bounds_or_out_of_place_ends_the_link() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let invite = |days| ClientMsg::Invite { days, admin: false };
        for (i, bad) in [
            invite(0),
            invite(31),
            ClientMsg::SetServerName(" Howl".into()),
            ClientMsg::SetRelayBitrate(*RELAY_BITRATES.start() - 1),
            ClientMsg::SetRelayBitrate(*RELAY_BITRATES.end() + 1),
            ClientMsg::CreateChannel(" Side".into()),
            ClientMsg::RenameChannel {
                channel: SIDE,
                name: String::new(),
            },
        ]
        .into_iter()
        .enumerate()
        {
            // Ann's invites spend her budget for requests about the server.
            if i == MANAGE_BURST {
                tokio::time::advance(MANAGE_WINDOW).await;
            }
            let bob_inv = ann.invite(false).await;
            let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
            bob.send(bad).await;
            assert_eq!(bob.next().await, ServerMsg::Closed(CloseReason::BadMessage));
            ann.until(&ServerMsg::Left(bob.id)).await;
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn the_welcome_lists_the_channels_in_order() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side", "Back"]).await;
        let mut link = handshake(addr, &key, &Keypair::generate()).await;
        let name = "Ann".to_owned();
        link.send(&crate::common::open(&name, Some(admin)))
            .await
            .unwrap();
        let Ok(ServerMsg::Welcome { server, .. }) = link.recv().await else {
            panic!("no Welcome")
        };
        let names: Vec<_> = server.channels.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Lobby", "Side", "Back"]);
    })
    .await;
}

#[tokio::test]
async fn a_bad_channel_list_is_refused_at_start() {
    let too_many = (0..=MAX_CHANNELS).map(|n| n.to_string()).collect();
    for channels in [
        Vec::new(),
        too_many,
        vec!["Lobby".into(), "Lobby".into()],
        vec![" Lobby".into()],
    ] {
        let memory = std::path::Path::new(":memory:");
        let bound = Server::bind("127.0.0.1:0", Keypair::generate(), channels, memory).await;
        assert_eq!(
            bound.err().map(|e| e.kind()),
            Some(std::io::ErrorKind::InvalidInput)
        );
    }
}
