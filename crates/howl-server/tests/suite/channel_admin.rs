//! An admin's changes to the channels and moves of other users, seen from
//! real sessions.

use crate::channels::moved;
use crate::common::{Session, held, start_at, start_running, start_with, wait_for};
use howl_proto::{
    ChannelId, ChannelInfo, ClientMsg, Codec, Denied, Keypair, MANAGE_REFILL, MAX_CHANNELS,
    MOVE_BURST, MOVE_REFILL, RATE_WINDOW, SayId, ServerMsg, ShareEnd, ShareId, ShareKind, UserId,
};

const LOBBY: ChannelId = ChannelId(1);
const SIDE: ChannelId = ChannelId(2);

/// Reads up to the next `Server` and returns its channels.
async fn next_channels(who: &mut Session) -> Vec<ChannelInfo> {
    loop {
        if let ServerMsg::Server(info) = who.next().await {
            return info.channels;
        }
    }
}

fn names(channels: &[ChannelInfo]) -> Vec<(u32, &str)> {
    channels.iter().map(|c| (c.id.0, c.name.as_str())).collect()
}

async fn says(who: &mut Session, text: &str) {
    who.send(ClientMsg::Say {
        channel: None,
        say_id: SayId::generate(),
        text: text.into(),
        mentions: Vec::new(),
        image: None,
        file: None,
        command: None,
        reply: None,
        sticker: None,
    })
    .await;
    loop {
        if let ServerMsg::Chat { chat, .. } = who.next().await
            && chat.text == text
        {
            return;
        }
    }
}

#[tokio::test]
async fn an_admin_creates_renames_places_and_deletes_channels_and_the_people_inside_move() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chat.db");
    let (addr, key, admin, running) = start_running(&["Lobby", "Side"], &db).await;
    let mut ann = Session::join(addr, &key, "Ann", admin).await;
    let bob_inv = ann.invite(false).await;
    let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
    bob.send(ClientMsg::Move(SIDE)).await;
    let moved = ServerMsg::Moved {
        id: bob.id,
        channel: SIDE,
        by: None,
    };
    bob.until(&moved).await;
    ann.until(&moved).await;
    says(&mut bob, "in Side").await;
    wait_for(&db, "SELECT count(*) FROM chat WHERE channel = 2").await;

    ann.send(ClientMsg::CreateChannel("Games".into())).await;
    let made = [(1, "Lobby"), (2, "Side"), (3, "Games")];
    assert_eq!(names(&next_channels(&mut ann).await), made);
    assert_eq!(names(&next_channels(&mut bob).await), made);
    ann.send(ClientMsg::CreateChannel("Games".into())).await;
    assert_eq!(ann.answer().await, ServerMsg::Denied(Denied::ChannelTaken));

    let games = ChannelId(3);
    let rename = |name: &str| ClientMsg::RenameChannel {
        channel: games,
        name: name.into(),
    };
    ann.send(rename("Play")).await;
    let renamed = [(1, "Lobby"), (2, "Side"), (3, "Play")];
    assert_eq!(names(&next_channels(&mut bob).await), renamed);
    ann.send(rename("Side")).await;
    assert_eq!(names(&next_channels(&mut ann).await), renamed);
    assert_eq!(ann.answer().await, ServerMsg::Denied(Denied::ChannelTaken));

    ann.send(ClientMsg::PlaceChannel {
        channel: games,
        before: Some(LOBBY),
    })
    .await;
    let placed = [(3, "Play"), (1, "Lobby"), (2, "Side")];
    assert_eq!(names(&next_channels(&mut bob).await), placed);
    ann.send(ClientMsg::PlaceChannel {
        channel: LOBBY,
        before: None,
    })
    .await;
    let last = [(3, "Play"), (2, "Side"), (1, "Lobby")];
    assert_eq!(names(&next_channels(&mut bob).await), last);

    // Bob first moves to the first channel left, then hears it is gone.
    ann.send(ClientMsg::DeleteChannel(SIDE)).await;
    let by_ann = ServerMsg::Moved {
        id: bob.id,
        channel: games,
        by: Some(ann.id),
    };
    assert_eq!(bob.answer().await, by_ann);
    assert_eq!(
        bob.answer().await,
        ServerMsg::History {
            channel: games,
            chats: Vec::new(),
            events: Vec::new(),
        }
    );
    let left = [(3, "Play"), (1, "Lobby")];
    assert_eq!(names(&next_channels(&mut bob).await), left);
    ann.until(&by_ann).await;
    assert_eq!(names(&next_channels(&mut ann).await), left);
    // A move to Side, asked before Ann heard it went, leaves her in place.
    ann.send(ClientMsg::Move(SIDE)).await;
    let stays = ServerMsg::Moved {
        id: ann.id,
        channel: LOBBY,
        by: None,
    };
    assert_eq!(ann.answer().await, stays);

    // The server keeps the channels, not the flags, and Side's chat is
    // gone with it. A new channel never takes Side's id.
    drop((ann, bob));
    running.stop().await.unwrap();
    let file = rusqlite::Connection::open(&db).unwrap();
    let sql = "SELECT count(*) FROM chat WHERE channel = 2";
    let side: i64 = file.query_row(sql, [], |row| row.get(0)).unwrap();
    assert_eq!(side, 0);
    drop(file);
    let (addr, key, dee_inv) = start_at(&["Other"], &db).await;
    let mut dee = Session::join(addr, &key, "Dee", dee_inv).await;
    assert_eq!(names(&dee.server.channels), left);
    assert!(dee.history.is_empty());
    dee.send(ClientMsg::CreateChannel("Side".into())).await;
    let again = [(3, "Play"), (1, "Lobby"), (4, "Side")];
    assert_eq!(names(&next_channels(&mut dee).await), again);
}

#[tokio::test(start_paused = true)]
async fn only_an_admin_changes_channels_or_moves_others_and_within_bounds() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let bob_inv = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
        let asks = [
            ClientMsg::CreateChannel("Games".into()),
            ClientMsg::DeleteChannel(LOBBY),
            ClientMsg::RenameChannel {
                channel: LOBBY,
                name: "Hall".into(),
            },
            ClientMsg::PlaceChannel {
                channel: LOBBY,
                before: None,
            },
            ClientMsg::MoveUser {
                id: ann.id,
                channel: LOBBY,
            },
        ];
        for ask in asks {
            bob.send(ask).await;
            assert_eq!(bob.answer().await, ServerMsg::Denied(Denied::NotAdmin));
        }

        let stranger = UserId(*Keypair::generate().public());
        let refused = [
            (ClientMsg::DeleteChannel(LOBBY), Denied::LastChannel),
            (ClientMsg::DeleteChannel(SIDE), Denied::NoChannel),
            (
                ClientMsg::MoveUser {
                    id: bob.id,
                    channel: SIDE,
                },
                Denied::NoChannel,
            ),
            (
                ClientMsg::MoveUser {
                    id: stranger,
                    channel: LOBBY,
                },
                Denied::NotOnline,
            ),
            (
                ClientMsg::PlaceChannel {
                    channel: LOBBY,
                    before: Some(SIDE),
                },
                Denied::NoChannel,
            ),
        ];
        for (ask, denied) in refused {
            ann.send(ask).await;
            assert_eq!(ann.answer().await, ServerMsg::Denied(denied));
        }

        for n in 1..=MAX_CHANNELS {
            // Each spends Ann's budget for requests about the server.
            tokio::time::advance(MANAGE_REFILL).await;
            ann.send(ClientMsg::CreateChannel(format!("Room {n}")))
                .await;
            let answer = ann.answer().await;
            if n < MAX_CHANNELS {
                let ServerMsg::Server(info) = answer else {
                    panic!("{answer:?}")
                };
                assert_eq!(info.channels.len(), n + 1);
            } else {
                assert_eq!(answer, ServerMsg::Denied(Denied::TooManyChannels));
            }
        }
    })
    .await;
}

/// The move that waits still gets its answer: its channel went, so the
/// admin stays.
#[tokio::test(start_paused = true)]
async fn an_admin_whose_move_waits_deletes_a_channel_at_once() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side", "Back"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        for n in 0..MOVE_BURST {
            let channel = [SIDE, LOBBY][n % 2];
            ann.send(ClientMsg::Move(channel)).await;
            assert_eq!(moved(&mut ann).await, channel);
        }
        // They spent the second's reads too, and two moves are back by the
        // time the server reads on.
        tokio::time::advance(RATE_WINDOW).await;
        for channel in [ChannelId(3), LOBBY, SIDE] {
            ann.send(ClientMsg::Move(channel)).await;
        }
        ann.send(ClientMsg::DeleteChannel(SIDE)).await;
        let left = [(1, "Lobby"), (3, "Back")];
        assert_eq!(names(&next_channels(&mut ann).await), left);

        tokio::time::advance(MOVE_REFILL).await;
        let stays = ServerMsg::Moved {
            id: ann.id,
            channel: LOBBY,
            by: None,
        };
        assert_eq!(ann.answer().await, stays);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_admins_move_reaches_everyone_and_ends_the_share_of_the_user_moved() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let bob_inv = ann.invite(false).await;
        let cy_inv = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
        let mut cy = Session::join(addr, &key, "Cy", cy_inv).await;
        bob.send(ClientMsg::Share {
            id: ShareId(1),
            kind: ShareKind::Screen,
            paused: false,
            encodes: [Codec::H264].into_iter().collect(),
        })
        .await;
        let started = cy.started(bob.id).await;
        says(&mut cy, "in Lobby").await;

        ann.send(ClientMsg::MoveUser {
            id: bob.id,
            channel: SIDE,
        })
        .await;
        let moved = ServerMsg::Moved {
            id: bob.id,
            channel: SIDE,
            by: Some(ann.id),
        };
        let ended = ServerMsg::ShareEnded {
            id: started.id,
            end: ShareEnd::Stopped,
        };
        assert_eq!(cy.answer().await, ended);
        assert_eq!(cy.answer().await, moved);
        ann.until(&moved).await;
        bob.until(&moved).await;
        assert_eq!(
            bob.answer().await,
            ServerMsg::History {
                channel: SIDE,
                chats: Vec::new(),
                events: Vec::new(),
            }
        );

        // Bob's own move back goes as any move does.
        bob.send(ClientMsg::Move(LOBBY)).await;
        let back = ServerMsg::Moved {
            id: bob.id,
            channel: LOBBY,
            by: None,
        };
        assert_eq!(bob.answer().await, back);
        let ServerMsg::History { channel, chats, .. } = bob.answer().await else {
            panic!("no History")
        };
        assert_eq!((channel, chats.len()), (LOBBY, 1));
        cy.until(&back).await;
    })
    .await;
}
