//! A local server with people in its channels, some talking, one with the
//! mic off, one with the sound off, one 暂离 with a status text and one
//! 请勿打扰, some in a game with its pictures, a short chat with replies, a
//! recalled message and a file, a second server with one person, and a
//! third with a set of stickers, some in its chat, where 林舟 is an admin:
//! what the phone app needs to show every state.
//! Once 林舟 is in, 阿岚 mentions them and 小鹿 starts to share a window in
//! their channel. It prints the invite links of the servers and runs until
//! stdin closes.
//!
//! With `--seed <dir>` it also saves the name 林舟 and the servers in the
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

use howl_client::harness::{face, moving_face, with_art};
use howl_client::{Action, Client, Game};
use support::{Peer, crowded_server, staffed_server};

fn play(peer: &Peer, game: Option<Game>) {
    peer.client.act(Action::SetShareGame(true));
    peer.client.act(Action::SetPlaying(game));
}

/// A server whose set 老陈 filled, with a still sticker, a moving one and a
/// small one in its chat, and its link for one more admin.
fn sticker_server(dir: &std::path::Path) -> (String, [Peer; 2]) {
    let (admin, mut links) = staffed_server(1);
    let chen = Peer::join_by_link(&dir.join("老陈"), &admin, "老陈");
    let qing = Peer::join_by_link(&dir.join("阿青"), &links.pop().unwrap(), "阿青");
    let mut set: Vec<_> = (0..12).map(|n| chen.add_sticker(face(n, 320))).collect();
    set.push(chen.add_sticker(moving_face(12, 320, 20)));
    set.push(chen.add_sticker(face(13, 48)));
    chen.say("这把稳了");
    qing.say_sticker(set[0]);
    chen.reply_to_sticker(set[0], "哈哈");
    qing.say_sticker(set[12]);
    chen.say_sticker(set[13]);
    let mut invite = howl_ui::invite::Invite::parse(&admin).unwrap();
    invite.token = Some(chen.admin_invite());
    (invite.link(), [chen, qing])
}

fn main() {
    let (link, _) = crowded_server("杭州", 7);
    let (weekend, _) = crowded_server("周末车队", 1);
    let dirs = tempfile::tempdir().unwrap();
    let (stickers, _crew) = sticker_server(dirs.path());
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
    peers[4]
        .client
        .act(Action::SetAvailability(howl_client::Availability::Away));
    peers[4].client.act(Action::SetNote(Some("午饭".into())));
    peers[3]
        .client
        .act(Action::SetAvailability(howl_client::Availability::Busy));
    for (who, app, name, name_zh) in [
        (0, 2358720, "Black Myth: Wukong", Some("黑神话：悟空")),
        (3, 730, "Counter-Strike 2", None),
        (4, 730, "Counter-Strike 2", None),
        (5, 2183900, "Warhammer 40,000: Space Marine 2", None),
    ] {
        play(
            &peers[who],
            Game::new(app, name, name_zh).map(|g| with_art(g, who as u8)),
        );
    }
    std::thread::sleep(Duration::from_secs(1));
    let invites = [&link, &weekend, &stickers].map(|l| howl_ui::invite::Invite::parse(l).unwrap());
    let asked = "今晚八点半开一局？";
    peers[0].say(asked);
    peers[1].reply(asked, "我可以，房间 https://b23.tv/AbC9");
    peers[2].say("我请假");
    peers[0].reply("我请假", "啊？");
    peers[2].recall("我请假");
    peers[0].reply("我可以，房间 https://b23.tv/AbC9", "好，人齐了就切过去");
    let guide = &peers[2];
    drop(guide.client.attach(
        guide.server,
        guide.channel,
        "开黑攻略.pdf".into(),
        howl_client::Source::Bytes(vec![7; 180_000]),
        None,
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
    println!("{link}\n{weekend}\n{stickers}");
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
            let ring = Game::new(1245620, "ELDEN RING", Some("艾尔登法环"));
            play(&deer, ring.map(|g| with_art(g, 6)));
            (lan, deer)
        }
    });
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
    drop((late, peers));
}
