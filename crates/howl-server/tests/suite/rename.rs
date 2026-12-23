//! Renames, seen from real sessions.

use crate::common::{Session, held, start, start_with};
use howl_proto::{ChannelId, ClientMsg, CloseReason, MAX_NAME_CHARS, SayId, ServerMsg};

#[tokio::test(start_paused = true)]
async fn a_rename_reaches_everyone_and_later_messages_carry_it() {
    held(async {
        let (addr, key, admin) = start_with(&["Lobby", "Side"]).await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let bob_inv = ann.invite(false).await;
        let mut bob = Session::join(addr, &key, "Bob", bob_inv).await;
        // In another channel, as the news goes to every user online.
        bob.send(ClientMsg::Move(ChannelId(2))).await;
        let moved = ServerMsg::Moved {
            id: bob.id,
            channel: ChannelId(2),
            by: None,
        };
        ann.until(&moved).await;
        bob.until(&moved).await;
        assert!(matches!(bob.next().await, ServerMsg::History { .. }));
        // A rename that changes nothing tells no one, so the first news is
        // of the second.
        ann.send(ClientMsg::Rename("Ann".into())).await;
        ann.send(ClientMsg::Rename("Anna".into())).await;
        let renamed = ServerMsg::Renamed {
            id: ann.id,
            name: "Anna".into(),
        };
        assert_eq!(ann.next().await, renamed);
        assert_eq!(bob.next().await, renamed);

        ann.send(ClientMsg::Say {
            channel: None,
            say_id: SayId::generate(),
            text: "hi".into(),
            mentions: Vec::new(),
            image: None,
            file: None,
            command: None,
            reply: None,
            sticker: None,
        })
        .await;
        let ServerMsg::Chat { chat, .. } = ann.next().await else {
            panic!("no Chat")
        };
        assert_eq!(chat.name, "Anna");
        let cy_inv = ann.invite(false).await;
        let cy = Session::join(addr, &key, "Cy", cy_inv).await;
        let listed = cy.users.iter().find(|u| u.id == ann.id).unwrap();
        assert_eq!(listed.name, "Anna");
        assert_eq!(cy.history[0].name, "Anna");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_bad_name_ends_the_link_with_bad_name() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let long = "B".repeat(MAX_NAME_CHARS + 1);
        for bad in ["", " Bob", "\u{202E}boB", &long] {
            let inv = ann.invite(false).await;
            let mut bob = Session::join(addr, &key, "Bob", inv).await;
            bob.send(ClientMsg::Rename(bad.into())).await;
            assert_eq!(bob.next().await, ServerMsg::Closed(CloseReason::BadName));
            ann.until(&ServerMsg::Left(bob.id)).await;
        }
    })
    .await;
}
