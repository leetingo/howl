//! Chat through the client against real servers: sending, the server's
//! echo, failures, and the local copy merged with the server's history.

use crate::common::{TestServer, User};
use howl_client::{Action, ChannelId, Delivery, MAX_CHAT_CHARS, NotSent, Older, ServerKey};
use howl_proto::{HISTORY, PAGE, UNREAD_MENTIONS};

/// In the channel this user was last seen in.
fn say(user: &User, server: ServerKey, text: &str) {
    let room = (user.servers.iter())
        .find(|s| s.key == server)
        .and_then(|s| s.room.as_ref());
    let me = room.and_then(|r| r.members.iter().find(|m| m.id == r.me));
    let channel = me.map_or(ChannelId(1), |m| m.channel);
    drop(user.client.say(server, channel, text.into(), None, None));
}

fn sent(texts: &[&str]) -> Vec<(String, Delivery)> {
    texts
        .iter()
        .map(|t| (t.to_string(), Delivery::Sent))
        .collect()
}

fn both_online(server: &TestServer, ann: &mut User, bob: &mut User) {
    for user in [&mut *ann, &mut *bob] {
        user.act(Action::Connect(server.key()));
        user.until("online", |u| u.online(server.key()));
    }
}

#[test]
fn a_message_shows_at_once_as_sending_then_as_the_servers_copy() {
    let server = TestServer::start(&["Lobby"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    both_online(&server, &mut ann, &mut bob);
    let key = server.key();
    // The core answers from what it holds: no such channel here.
    let answer = |said| {
        let rt = tokio::runtime::Builder::new_current_thread().build();
        rt.unwrap().block_on(said)
    };
    let elsewhere = ann
        .client
        .say(key, ChannelId(2), "hello".into(), None, None);
    assert_eq!(answer(elsewhere), Err(NotSent::NotHere));
    let long = ann.client.say(
        key,
        ChannelId(1),
        "a".repeat(MAX_CHAT_CHARS + 1),
        None,
        None,
    );
    assert_eq!(answer(long), Err(NotSent::TooLong));
    let here = ann
        .client
        .say(key, ChannelId(1), "hello".into(), None, None);
    assert_eq!(answer(here), Ok(()));
    ann.until("the message", |u| !u.said(key).is_empty());
    assert_eq!(ann.said(key), [("hello".into(), Delivery::Sending)]);
    ann.until("the server's copy", |u| u.said(key) == sent(&["hello"]));
    bob.until("Bob has it", |u| u.said(key) == sent(&["hello"]));
    let (a, b) = (&ann.chats[&key], &bob.chats[&key]);
    let (a, b) = (
        &a.as_ref().unwrap().messages[0],
        &b.as_ref().unwrap().messages[0],
    );
    assert_eq!((a.at_ms, &a.name, a.author), (b.at_ms, &b.name, b.author));
}

#[test]
fn the_chat_kept_across_a_restart_merges_with_the_servers_history_once() {
    let server = TestServer::start(&["Lobby"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    both_online(&server, &mut ann, &mut bob);
    let key = server.key();
    say(&bob, key, "b1");
    ann.until("b1", |u| u.said(key) == sent(&["b1"]));
    say(&ann, key, "a1");
    ann.until("a1", |u| u.said(key) == sent(&["b1", "a1"]));
    drop(ann);
    say(&bob, key, "b2");
    bob.until("b2", |u| u.said(key) == sent(&["b1", "a1", "b2"]));

    let mut ann = User::open(d1.path());
    ann.act(Action::Connect(key));
    ann.until("the kept chat and the missed message, once each", |u| {
        u.said(key) == sent(&["b1", "a1", "b2"])
    });
}

#[test]
fn a_message_said_while_the_server_is_down_fails_and_stays_failed() {
    let mut server = TestServer::start(&["Lobby"]);
    let dir = tempfile::tempdir().unwrap();
    let mut ann = User::start(dir.path(), "Ann", &[&server]);
    let key = server.key();
    ann.connect(key);
    say(&ann, key, "before");
    ann.until("before", |u| u.said(key) == sent(&["before"]));

    server.stop();
    ann.until("offline", |u| !u.online(key));
    say(&ann, key, "lost");
    let failed = |u: &User| u.said(key).last() == Some(&("lost".into(), Delivery::Failed));
    ann.until("lost failed", failed);
    server.run();
    ann.until("online again", |u| u.online(key));
    say(&ann, key, "after");
    ann.until("after", |u| {
        u.said(key).last() == Some(&("after".into(), Delivery::Sent))
    });
    let expected = [
        ("before".into(), Delivery::Sent),
        ("lost".into(), Delivery::Failed),
        ("after".into(), Delivery::Sent),
    ];
    assert_eq!(ann.said(key), expected);
}

/// A name changed while online shows at once to the others, on the
/// member and on the messages said after it.
#[test]
fn a_name_changed_while_online_shows_at_once() {
    let server = TestServer::start(&["Lobby"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    both_online(&server, &mut ann, &mut bob);
    let (key, a) = (server.key(), ann.me());
    say(&ann, key, "before");
    bob.until("before", |u| u.said(key) == sent(&["before"]));
    ann.act(Action::SetName("Annie".into()));
    bob.until("Annie", |u| {
        u.member(key, a).is_some_and(|m| m.name == "Annie")
    });
    say(&ann, key, "after");
    bob.until("after", |u| u.said(key) == sent(&["before", "after"]));
    let names: Vec<_> = (bob.chats[&key].as_ref().unwrap().messages.iter())
        .map(|m| m.name.as_str())
        .collect();
    assert_eq!(names, ["Ann", "Annie"]);
}

/// Equal messages said at once stay two, live and merged with the
/// history after a restart.
#[test]
fn equal_messages_said_at_once_stay_two_across_a_restart() {
    let server = TestServer::start(&["Lobby"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    both_online(&server, &mut ann, &mut bob);
    let key = server.key();
    for _ in 0..3 {
        say(&ann, key, "same");
    }
    let three = sent(&["same", "same", "same"]);
    ann.until("Ann has three", |u| u.said(key) == three);
    bob.until("Bob has three", |u| u.said(key) == three);
    drop(bob);
    let mut bob = User::open(d2.path());
    bob.until("still three after the history", |u| {
        u.online(key) && u.said(key) == three
    });
    bob.stays("three", std::time::Duration::from_millis(300), |u| {
        u.said(key) == three
    });
}

/// A user who joins later pages back from the history to the first
/// message, a page at a time.
#[test]
fn older_pages_reach_the_first_message() {
    let server = TestServer::start(&["Lobby"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let key = server.key();
    ann.connect(key);
    let total = HISTORY + PAGE + 3;
    let texts: Vec<String> = (0..total).map(|n| n.to_string()).collect();
    for text in &texts {
        say(&ann, key, text);
    }
    let all: Vec<&str> = texts.iter().map(String::as_str).collect();
    ann.until("all sent", |u| u.said(key) == sent(&all));

    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    bob.act(Action::Connect(key));
    let older = |u: &User| u.chats[&key].as_ref().map(|c| c.older);
    bob.until("the history", |u| u.said(key).len() == HISTORY);
    assert_eq!(older(&bob), Some(Older::More));
    bob.act(Action::Older(key));
    bob.until("a page", |u| u.said(key).len() == HISTORY + PAGE);
    assert_eq!(older(&bob), Some(Older::More));
    bob.act(Action::Older(key));
    bob.until("the start", |u| older(u) == Some(Older::Start));
    assert_eq!(bob.said(key), sent(&all));
}

/// Long messages cut a history short to fit one message: the user still
/// pages back to the first one.
#[test]
fn a_history_cut_short_by_long_messages_pages_on_to_the_first() {
    let server = TestServer::start(&["Lobby"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let key = server.key();
    ann.connect(key);
    let texts: Vec<String> = (0..HISTORY + 3)
        .map(|n| format!("{n:02}{}", "汉".repeat(MAX_CHAT_CHARS - 2)))
        .collect();
    for text in &texts {
        say(&ann, key, text);
    }
    let all: Vec<&str> = texts.iter().map(String::as_str).collect();
    ann.until("all sent", |u| u.said(key) == sent(&all));

    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    bob.act(Action::Connect(key));
    let older = |u: &User| u.chats[&key].as_ref().map(|c| c.older);
    bob.until("the history", |u| !u.said(key).is_empty());
    let shown = bob.said(key).len();
    assert!(shown < HISTORY, "the history is cut: {shown}");
    assert_eq!(older(&bob), Some(Older::More));
    for _ in 0..texts.len() {
        if older(&bob) == Some(Older::Start) {
            break;
        }
        let held = bob.said(key).len();
        bob.act(Action::Older(key));
        bob.until("a page", |u| {
            u.said(key).len() > held || older(u) == Some(Older::Start)
        });
    }
    assert_eq!(older(&bob), Some(Older::Start));
    assert_eq!(bob.said(key), sent(&all));
}

/// A login lists every mention its user has not read, up to as many as
/// the list keeps, none of them as news.
#[test]
fn a_login_lists_every_mention_not_read() {
    let server = TestServer::start(&["Lobby"]);
    let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut ann = User::start(d1.path(), "Ann", &[&server]);
    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    both_online(&server, &mut ann, &mut bob);
    let key = server.key();
    let texts: Vec<String> = (0..UNREAD_MENTIONS + 4)
        .map(|n| format!("@Bob {n}"))
        .collect();
    for text in &texts {
        say(&ann, key, text);
    }
    let all: Vec<&str> = texts.iter().map(String::as_str).collect();
    ann.until("all sent", |u| u.said(key) == sent(&all));
    let mentions = |u: &User| u.room(key).map_or(0, |r| r.mentions.len());
    bob.until("all heard", |u| mentions(u) == texts.len());
    drop(bob);

    let mut bob = User::start(d2.path(), "Bob", &[&server]);
    bob.connect(key);
    bob.until("every mention", |u| mentions(u) == texts.len());
    let room = bob.room(key).unwrap();
    let listed: Vec<&str> = (room.mentions.iter().rev())
        .map(|m| m.text.as_str())
        .collect();
    assert_eq!(listed, all);
    assert!(room.mentions.iter().all(|m| !m.live), "none is news");
}
