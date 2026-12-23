//! Replies and recalls between clients of a real server.

use std::path::Path;

use crate::common::{TestServer, User, photo};
use howl_client::{Action, ChannelId, Message, RecalledBy, STORE_FILE, ServerKey, Source};
use howl_proto::HISTORY;

const LOBBY: ChannelId = ChannelId(1);

fn messages(user: &User, key: ServerKey) -> &[Message] {
    (user.chats.get(&key).and_then(Option::as_ref)).map_or(&[], |c| &c.messages)
}

/// The message shown whose text is `text`, once the server has it.
fn sent<'a>(user: &'a User, key: ServerKey, text: &str) -> Option<&'a Message> {
    (messages(user, key).iter()).find(|m| m.text == text && m.seq.is_some())
}

fn recalled(user: &User, key: ServerKey) -> Vec<RecalledBy> {
    messages(user, key)
        .iter()
        .filter_map(|m| m.recalled)
        .collect()
}

/// What `text` quotes: `None` for no such reply, `Some(None)` for a
/// recalled original.
fn quoted(user: &User, key: ServerKey, text: &str) -> Option<Option<String>> {
    let quote = sent(user, key, text)?.reply.as_ref()?;
    Some(quote.said.as_ref().map(|s| s.text.clone()))
}

fn say(user: &mut User, key: ServerKey, text: &str, reply: Option<u64>) {
    drop((user.client).say(key, LOBBY, text.into(), None, reply));
    user.until(text, |u| sent(u, key, text).is_some());
}

fn seq(user: &User, key: ServerKey, text: &str) -> Option<u64> {
    sent(user, key, text)?.seq
}

fn recall(user: &User, key: ServerKey, id: i64) {
    assert!(messages(user, key).iter().any(|m| m.id == id));
    user.act(Action::Recall(id));
}

/// All that the rows of the client's messages hold as text.
fn rows(dir: &Path) -> String {
    let db = rusqlite::Connection::open(dir.join(STORE_FILE)).unwrap();
    let sql = "SELECT coalesce(group_concat(text || '|' || coalesce(file_name, '') || '|' ||
                   coalesce(reply_text, '') || '|' || coalesce(reply_file, '')), '')
               FROM message";
    db.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn images(dir: &Path) -> usize {
    std::fs::read_dir(dir.join("images")).unwrap().count()
}

/// Bob says, replies and recalls; an admin takes one more away. Ann, online,
/// and Cy, offline meanwhile and started again since, end with the same
/// chat, and neither holds a recalled word on the screen or in the store.
#[test]
fn a_recall_reaches_one_online_and_one_offline_alike() {
    let server = TestServer::members_only(&["Lobby"]);
    let key = server.key();
    let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
    let mut ann = User::start(dirs[0].path(), "Ann", &[]);
    ann.act(server.add_with(server.admin));
    ann.connect(key);
    let mut join = |dir: &Path, name| {
        ann.act(Action::CreateInvite {
            server: key,
            days: 1,
            admin: false,
            request: 0,
        });
        let before = ann.invites.len();
        ann.until("an invite", |u| u.invites.len() > before);
        let user = User::start(dir, name, &[]);
        user.act(server.add_with(ann.invites.last().unwrap().token));
        user
    };
    let mut bob = join(dirs[1].path(), "Bob");
    let mut cy = join(dirs[2].path(), "Cy");
    bob.connect(key);
    cy.connect(key);

    say(&mut cy, key, "who has the key?", None);
    bob.until("the question", |u| {
        sent(u, key, "who has the key?").is_some()
    });
    let question = seq(&bob, key, "who has the key?");
    say(&mut bob, key, "secret 1234", question);
    let secret = seq(&bob, key, "secret 1234");
    let picture = Source::Bytes(photo(640, 480, 3));
    drop((bob.client).attach(key, LOBBY, "p.jpg".into(), picture));
    bob.until("his picture sent", |u| {
        (messages(u, key).iter()).any(|m| m.image.is_some() && m.seq.is_some())
    });
    say(&mut bob, key, "spam 5678", None);
    say(&mut bob, key, "thanks", secret);
    let whole = |u: &User| {
        let pictures = messages(u, key).iter().filter_map(|m| m.image.as_ref());
        let ready = |i: &howl_client::MessageImage| {
            matches!(i.thumb.state, howl_client::ImgState::Ready(_))
        };
        quoted(u, key, "thanks") == Some(Some("secret 1234".into()))
            && pictures.filter(|i| ready(i)).count() == 1
    };
    for user in [&mut ann, &mut bob, &mut cy] {
        user.until("the whole chat", whole);
    }
    assert_eq!(
        quoted(&cy, key, "secret 1234"),
        Some(Some("who has the key?".into()))
    );
    let notes = |u: &User| u.room(key).map_or(0, |r| r.mentions.len());
    assert_eq!(notes(&cy), 1, "a reply calls on its original's author");
    drop(cy);
    assert!(rows(dirs[2].path()).contains("secret 1234"));

    // Bob may not take the question away; Ann may, but leaves it.
    let question = sent(&bob, key, "who has the key?").unwrap();
    assert_eq!(question.may_recall, None);
    let mine = |m: &&Message| m.text == "secret 1234" || m.image.is_some();
    let ids: Vec<_> = (messages(&bob, key).iter().filter(mine))
        .map(|m| m.id)
        .collect();
    assert_eq!(ids.len(), 2);
    for id in ids {
        recall(&bob, key, id);
    }
    let spam = sent(&ann, key, "spam 5678").unwrap();
    assert_eq!(spam.may_recall, Some(RecalledBy::Admin));
    recall(&ann, key, spam.id);

    let mut cy = User::open(dirs[2].path());
    cy.act(Action::Connect(key));
    use RecalledBy::{Admin, Author};
    let rest = |u: &User| {
        let all = recalled(u, key);
        all.len() == 3 && all.iter().filter(|by| **by == Admin).count() == 1
    };
    for user in [&mut ann, &mut bob, &mut cy] {
        user.until("the recalls", rest);
        assert_eq!(recalled(user, key), [Author, Author, Admin]);
        assert_eq!(quoted(user, key, "thanks"), Some(None));
        assert_eq!(notes(user), 0);
    }
    let view = |u: &User| -> Vec<_> {
        let line = |m: &Message| (m.seq, m.author, m.text.clone(), m.recalled, m.reply.clone());
        messages(u, key).iter().map(line).collect()
    };
    let same = view(&ann);
    assert_eq!(view(&bob), same);
    assert_eq!(view(&cy), same);
    drop((ann, bob, cy));
    for dir in &dirs {
        let text = rows(dir.path());
        assert!(text.contains("who has the key?") && text.contains("thanks"));
        assert!(!text.contains("secret") && !text.contains("spam"), "{text}");
        assert_eq!(images(dir.path()), 0);
    }
}

/// A recall of a message older than the lines a login brings: only the
/// catch-up can tell of it.
#[test]
fn a_recall_missed_offline_reaches_a_message_older_than_the_login_brings() {
    let server = TestServer::start(&["Lobby"]);
    let key = server.key();
    let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
    let mut bob = User::start(dirs[0].path(), "Bob", &[&server]);
    let mut cy = User::start(dirs[1].path(), "Cy", &[&server]);
    bob.connect(key);
    cy.connect(key);
    say(&mut bob, key, "secret 1234", None);
    let secret = sent(&bob, key, "secret 1234").unwrap();
    let (id, original) = (secret.id, secret.seq);
    say(&mut bob, key, "thanks", original);
    for n in 0..HISTORY + 2 {
        say(&mut bob, key, &format!("later {n}"), None);
    }
    let last = format!("later {}", HISTORY + 1);
    // With no gap, the next login keeps every line held.
    cy.until("the last message", |u| sent(u, key, &last).is_some());
    drop(cy);
    recall(&bob, key, id);
    bob.until("the recall", |u| recalled(u, key).len() == 1);

    let mut cy = User::open(dirs[1].path());
    assert!(rows(dirs[1].path()).contains("secret"));
    cy.connect(key);
    cy.until("the recall", |u| recalled(u, key).len() == 1);
    assert_eq!(quoted(&cy, key, "thanks"), Some(None));
    drop((bob, cy));
    let text = rows(dirs[1].path());
    assert!(text.contains(&last) && !text.contains("secret"), "{text}");
}
