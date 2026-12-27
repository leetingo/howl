//! Open admission and bans, seen from real sessions.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;

use crate::common::{Session, held, id, open, serve, start, start_running};
use howl_proto::{
    Ban, BanTarget, ClientMsg, CloseReason, Denied, Keypair, PublicKey, ServerMsg, UserId,
};
use howl_server::Server;

/// Reads past the news until the answer to a ban request.
async fn bans(session: &mut Session) -> Vec<Ban> {
    loop {
        match session.next().await {
            ServerMsg::Bans(mut bans) => {
                bans.sort_by_key(|b| matches!(b.target, BanTarget::Ip(_)));
                return bans;
            }
            ServerMsg::Denied(d) => panic!("{d:?}"),
            _ => {}
        }
    }
}

fn ban(target: BanTarget, name: &str) -> (BanTarget, String) {
    (target, name.to_owned())
}

fn shown(bans: &[Ban]) -> Vec<(BanTarget, String)> {
    bans.iter().map(|b| (b.target, b.name.clone())).collect()
}

async fn log_in(
    addr: SocketAddr,
    key: &PublicKey,
    me: &Keypair,
    name: &str,
) -> Result<Session, CloseReason> {
    Session::log_in(addr, key, me, &open(name, None)).await
}

#[tokio::test(start_paused = true)]
async fn an_open_server_lets_in_a_stranger_and_a_closed_one_does_not() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        assert!(!ann.server.open, "closed at first");
        let (bob, cy) = (Keypair::generate(), Keypair::generate());
        assert_eq!(
            log_in(addr, &key, &bob, "Bob").await.err(),
            Some(CloseReason::NotMember)
        );

        ann.send(ClientMsg::SetOpen(true)).await;
        let mut info = ann.server.clone();
        info.open = true;
        ann.until(&ServerMsg::Server(info.clone())).await;
        let mut bob_in = log_in(addr, &key, &bob, "Bob").await.unwrap();
        assert!(bob_in.server.open && !bob_in.admin(id(&bob)));
        bob_in.send(ClientMsg::SetOpen(false)).await;
        bob_in.until(&ServerMsg::Denied(Denied::NotAdmin)).await;

        ann.send(ClientMsg::SetOpen(false)).await;
        info.open = false;
        bob_in.until(&ServerMsg::Server(info)).await;
        drop(bob_in);
        log_in(addr, &key, &bob, "Bob").await.expect("a member now");
        assert_eq!(
            log_in(addr, &key, &cy, "Cy").await.err(),
            Some(CloseReason::NotMember)
        );
    })
    .await;
}

/// A banned identity is refused even on an open server, until an admin
/// unbans it; the ban outlasts a restart.
#[tokio::test]
async fn a_ban_refuses_the_identity_until_an_unban() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("server.db");
    let (addr, key, admin, running) = start_running(&["Lobby"], &db).await;
    let (ann_key, bob) = (Keypair::generate(), Keypair::generate());
    let ann_open = open("Ann", Some(admin));
    let mut ann = Session::log_in(addr, &key, &ann_key, &ann_open)
        .await
        .unwrap();
    ann.send(ClientMsg::SetOpen(true)).await;
    let mut bob_in = log_in(addr, &key, &bob, "Bob").await.unwrap();

    ann.send(ClientMsg::Ban {
        id: id(&bob),
        ip: false,
    })
    .await;
    assert_eq!(bob_in.closed().await, CloseReason::Banned);
    let listed = bans(&mut ann).await;
    assert_eq!(shown(&listed), [ban(BanTarget::User(id(&bob)), "Bob")]);
    assert_eq!(
        log_in(addr, &key, &bob, "Bob").await.err(),
        Some(CloseReason::Banned)
    );
    drop(ann);
    running.stop().await.unwrap();

    let (addr, key, running) = crate::common::run(crate::common::bind(&["Lobby"], &db).await);
    assert_eq!(
        log_in(addr, &key, &bob, "Bob").await.err(),
        Some(CloseReason::Banned),
        "kept on the disk"
    );
    let mut ann = log_in(addr, &key, &ann_key, "Ann").await.unwrap();
    ann.send(ClientMsg::Bans).await;
    assert_eq!(bans(&mut ann).await, listed);
    ann.send(ClientMsg::Unban(BanTarget::User(id(&bob)))).await;
    assert_eq!(bans(&mut ann).await, []);
    log_in(addr, &key, &bob, "Bob").await.expect("unbanned");
    drop(ann);
    running.stop().await.unwrap();
}

/// The admin links over IPv6 loopback and Bob over IPv4, so a ban of his
/// address stops only links from there, and stops them before any login.
#[tokio::test(start_paused = true)]
async fn an_ip_ban_refuses_every_new_link_from_the_address() {
    held(async {
        let mut server = Server::bind(
            (Ipv6Addr::UNSPECIFIED, 0),
            Keypair::generate(),
            vec!["Lobby".into()],
            Path::new(":memory:"),
        )
        .await
        .unwrap();
        let admin = server.admin_invite(true).unwrap().unwrap();
        server.set_open(true).unwrap();
        let (any, key) = serve(server);
        let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), any.port());
        let v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), any.port());
        let mut ann = Session::join(v6, &key, "Ann", admin).await;
        let (bob, cy, dan) = (
            Keypair::generate(),
            Keypair::generate(),
            Keypair::generate(),
        );
        let mut bob_in = log_in(v4, &key, &bob, "Bob").await.unwrap();
        let cy_in = log_in(v6, &key, &cy, "Cy").await.unwrap();

        ann.send(ClientMsg::Ban {
            id: cy_in.id,
            ip: true,
        })
        .await;
        ann.until(&ServerMsg::Denied(Denied::Yourself)).await;
        ann.send(ClientMsg::Ban {
            id: id(&bob),
            ip: true,
        })
        .await;
        assert_eq!(bob_in.closed().await, CloseReason::Banned);
        let ip = BanTarget::ip(Ipv4Addr::LOCALHOST.into());
        let listed = bans(&mut ann).await;
        assert_eq!(
            shown(&listed),
            [ban(BanTarget::User(id(&bob)), "Bob"), ban(ip, "Bob")]
        );
        assert_eq!(
            log_in(v4, &key, &dan, "Dan").await.err(),
            Some(CloseReason::Banned),
            "a new identity from the address"
        );
        log_in(v6, &key, &dan, "Dan")
            .await
            .expect("another address");
        ann.send(ClientMsg::Unban(ip)).await;
        bans(&mut ann).await;
        log_in(v4, &key, &Keypair::generate(), "Eve")
            .await
            .expect("unbanned");
        drop(cy_in);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn only_an_admin_bans_unbans_or_lists_bans() {
    held(async {
        let (addr, key, admin) = start().await;
        let mut ann = Session::join(addr, &key, "Ann", admin).await;
        let mut bob = Session::join(addr, &key, "Bob", ann.invite(false).await).await;
        for asked in [
            ClientMsg::Ban {
                id: ann.id,
                ip: false,
            },
            ClientMsg::Unban(BanTarget::User(ann.id)),
            ClientMsg::Bans,
        ] {
            bob.send(asked).await;
            bob.until(&ServerMsg::Denied(Denied::NotAdmin)).await;
        }
        ann.send(ClientMsg::Ban {
            id: ann.id,
            ip: false,
        })
        .await;
        ann.until(&ServerMsg::Denied(Denied::LastAdmin)).await;
        ann.send(ClientMsg::Ban {
            id: UserId([9; 32]),
            ip: false,
        })
        .await;
        ann.until(&ServerMsg::Denied(Denied::NotMember)).await;
        ann.send(ClientMsg::Bans).await;
        assert_eq!(bans(&mut ann).await, []);
    })
    .await;
}
