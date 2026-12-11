//! A local server with people in its channels, some talking, one with the
//! mic off and one with the sound off, a short chat with a file, and a second
//! server with one person: what the phone app needs to show every state.
//! Once 林舟 is in, 阿岚 mentions them and 小鹿 starts to share a window in
//! their channel. It prints the invite links of both servers and runs until
//! stdin closes.
//!
//! With `--seed <dir>` it also saves the name 林舟 and both servers in the
//! client directory `dir`, as first launch would, so a simulator's app
//! opens on the root page with its server rail:
//! `cargo run -p howl-mobile --example stage -- --seed <dir>`

// The tests' servers and peers; this crowd needs only a part of them.
#[path = "../tests/support/mod.rs"]
#[allow(dead_code)]
mod support;

use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use howl_client::{Action, Client};
use support::{Peer, crowded_server};

fn main() {
    let (link, _) = crowded_server("杭州", 7);
    let (weekend, _) = crowded_server("周末车队", 1);
    let dirs = tempfile::tempdir().unwrap();
    let _driver = Peer::join(&dirs.path().join("dm"), &weekend, "大猫", 0, false);
    let people = [
        ("阿岚", 0, true),
        ("Bob", 0, false),
        ("小周", 0, false),
        ("老许", 1, true),
        ("Kai", 1, false),
        ("大熊", 1, false),
    ];
    let peers: Vec<Peer> = people
        .iter()
        .map(|&(name, channel, talking)| {
            Peer::join(&dirs.path().join(name), &link, name, channel, talking)
        })
        .collect();
    peers[1].client.act(Action::SetMuted(true));
    peers[5].client.act(Action::SetSoundOff(true));
    std::thread::sleep(Duration::from_secs(1));
    let invites = [&link, &weekend].map(|l| howl_ui::invite::Invite::parse(l).unwrap());
    for (who, text) in [
        (0, "今晚八点半开一局？"),
        (1, "我可以，先在大厅等"),
        (0, "好，人齐了就切过去"),
    ] {
        peers[who].say(text);
        std::thread::sleep(Duration::from_millis(200));
    }
    let guide = &peers[2];
    drop(guide.client.attach(
        guide.server,
        guide.channel,
        "开黑攻略.pdf".into(),
        howl_client::Source::Bytes(vec![7; 180_000]),
    ));
    std::thread::sleep(Duration::from_millis(500));
    let args: Vec<String> = std::env::args().collect();
    if let [_, flag, dir] = args.as_slice()
        && flag == "--seed"
    {
        let me = Client::start(dir.as_ref(), Box::new(()), Arc::new(()), |_| {}).unwrap();
        me.act(Action::SetName("林舟".into()));
        // The link is this phone's: pasted or seeded, one invite.
        for server in invites {
            me.act(Action::AddServer {
                key: server.key,
                addr: server.addr,
                invite: server.token,
                channel: None,
            });
        }
        // The client saves on its own thread; give it the time to.
        std::thread::sleep(Duration::from_millis(500));
        drop(me);
    }
    println!("{link}\n{weekend}");
    let mut peers = peers;
    let lan = peers.remove(0);
    let late = std::thread::spawn({
        let dir = dirs.path().join("小鹿");
        let link = link.clone();
        move || {
            while lan.id_of("林舟").is_none() {
                std::thread::sleep(Duration::from_millis(500));
            }
            std::thread::sleep(Duration::from_secs(3));
            lan.say("@林舟 八点半见");
            let deer = Peer::sharing(&dir, &link, "小鹿", 0);
            (lan, deer)
        }
    });
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
    drop((late, peers));
}
