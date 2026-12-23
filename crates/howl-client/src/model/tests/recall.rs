use howl_proto::{Excerpt, Quote, RECALL_REV, Recall, RecalledBy};

use super::*;

const BOB: UserId = UserId([2; 32]);
const CY: UserId = UserId([3; 32]);

/// The server's word that Lobby's message `seq` was recalled, as its recall
/// `newest`, which left `last` the newest message there.
fn gone(seq: u64, by: RecalledBy, last: u64, newest: u64) -> ServerMsg {
    ServerMsg::Recalled {
        recalls: vec![Recall {
            channel: LOBBY,
            seq,
            by,
            last,
        }],
        newest,
        cut: false,
    }
}

/// `chat` as a reply to `original`.
fn replying(original: &howl_proto::Chat, chat: howl_proto::Chat) -> howl_proto::Chat {
    let (seq, said) = (original.seq, original.excerpt());
    howl_proto::Chat {
        reply: Some(Quote { seq, said }),
        ..chat
    }
}

fn to_me(chat: howl_proto::Chat) -> howl_proto::Chat {
    let me = Mention {
        user: ME,
        start: 0,
        end: 3,
    };
    howl_proto::Chat {
        mentions: vec![me],
        ..chat
    }
}

impl T {
    /// Every message shown in the chat of A, in order.
    fn shown(&mut self) -> Vec<Message> {
        self.chat(A).unwrap().messages
    }

    /// The text of each message shown, and what it quotes: `None` for no
    /// reply, `Some(None)` for a recalled original.
    fn quotes(&mut self) -> Vec<(String, Option<Option<String>>)> {
        let quoted = |m: &Message| Some(m.reply.as_ref()?.said.as_ref().map(|s| s.text.clone()));
        (self.shown().iter())
            .map(|m| (m.text.clone(), quoted(m)))
            .collect()
    }

    /// The seqs of the notes on A, newest first.
    fn notes(&mut self) -> Vec<u64> {
        let room = self.room(A);
        room.mentions.iter().map(|m| m.seq).collect()
    }

    /// Those of them that tell of a reply alone.
    fn reply_notes(&mut self) -> Vec<u64> {
        let room = self.room(A);
        let replies = room.mentions.iter().filter(|m| m.reply);
        replies.map(|m| m.seq).collect()
    }

    /// The recall number that the last dial of A in `out` tells.
    fn told(out: &[Out]) -> u64 {
        (out.iter())
            .find_map(|o| match o {
                Out::Dial { recalled, .. } => Some(*recalled),
                _ => None,
            })
            .expect("a dial")
    }
}

/// A recall takes the text from the line, from the quotes of it, held or
/// not sent yet, and from the notes, on the screen and in the store alike,
/// and the next login tells the server so.
#[test]
fn a_recall_takes_the_text_from_every_copy_and_from_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![user(2, 1)]);
    let secret = to_me(chat(BOB, 5, "@me secret"));
    t.msg(A, link, heard(1, secret.clone()));
    let quoting = replying(&secret, chat(CY, 6, "why?"));
    t.msg(A, link, heard(1, quoting.clone()));
    // One this user replies with, which the server never took.
    assert_eq!(t.m.say(A, LOBBY, "sure", None, Some(5)), Ok(()));
    t.step();
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let text = Some(Some("@me secret".to_string()));
    let quotes = [
        ("@me secret".to_string(), None),
        ("why?".into(), text.clone()),
        ("sure".into(), text),
    ];
    assert_eq!(t.quotes(), quotes);
    assert_eq!(t.notes(), [5]);

    let out = t.retry(A);
    assert_eq!(T::told(&out), 0);
    let link = T::dialed(&out, A);
    t.event(A, link, welcome(vec!["Lobby".into()], vec![user(2, 1)]));
    t.msg(A, link, gone(5, RecalledBy::Admin, 6, 9));
    let check = |t: &mut T| {
        let quotes = [
            (String::new(), None),
            ("why?".into(), Some(None)),
            ("sure".into(), Some(None)),
        ];
        assert_eq!(t.quotes(), quotes);
        let line = &t.shown()[0];
        assert_eq!(line.recalled, Some(RecalledBy::Admin));
        assert_eq!((&*line.name, line.author), ("someone", BOB));
        assert!(line.mentions.is_empty() && !line.mentions_me && !line.live);
        assert_eq!(t.notes(), [0_u64; 0]);
    };
    check(&mut t);
    drop(t);

    let store = Store::open(&path, ME).unwrap();
    let kept = store.load(ME).unwrap();
    assert_eq!(kept.servers[0].recalled, 9);
    let lines = format!("{:?}", kept.lines);
    assert!(!lines.contains("secret"), "{lines}");
    let mut t = T::with(store);
    let link = t.link(A);
    t.event(A, link, welcome(vec!["Lobby".into()], vec![user(2, 1)]));
    check(&mut t);
}

/// More recalls than the server tells one by one: the lines from before go,
/// with their notes and their files, and the history brings back what is
/// left. A line not sent yet stays, and quotes nothing until its echo.
#[test]
fn a_cut_catch_up_drops_what_may_be_recalled() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let old = to_me(chat(BOB, 5, "@me old"));
    t.msg(A, link, heard(1, old));
    t.msg(A, link, heard(2, chat(BOB, 6, "aside")));
    t.m.say(A, LOBBY, "mine", None, Some(5)).unwrap();
    t.step();
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let out = t.retry(A);
    let link = T::dialed(&out, A);
    let channels = vec!["Lobby".into(), "Side".into()];
    t.event(A, link, welcome(channels, vec![user(2, 1)]));
    let cut = ServerMsg::Recalled {
        recalls: Vec::new(),
        newest: 900,
        cut: true,
    };
    t.msg(A, link, cut);
    assert_eq!(t.quotes(), [("mine".into(), Some(None))]);
    assert_eq!(t.kept(A), [s("mine", Delivery::Failed)]);
    assert_eq!((t.held(A, SIDE), t.notes()), (0, vec![]));
    t.msg(A, link, history(1, 7..9));
    t.msg(A, link, unread([8, 6], [6, 6], vec![]));
    let mut texts: Vec<_> = t.quotes().into_iter().map(|(text, _)| text).collect();
    texts.sort();
    assert_eq!(texts, ["7", "8", "mine"]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(T::told(&t.retry(A)), 900);
}

/// A page the server read before a recall comes after it: the message and
/// the quotes of it in the page lose their text all the same.
#[test]
fn a_page_read_before_a_recall_brings_no_text_back() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, history(1, 40..42));
    t.act(Action::Older(A));
    t.msg(A, link, gone(30, RecalledBy::Author, 41, 50));
    let secret = chat(BOB, 30, "secret");
    let quoting = replying(&secret, chat(CY, 31, "why?"));
    let page = ServerMsg::Page {
        channel: LOBBY,
        before: 40,
        chats: vec![secret, quoting],
        events: Vec::new(),
        start: true,
    };
    t.msg(A, link, page);
    let shown = t.quotes();
    assert_eq!(shown[0], (String::new(), None));
    assert_eq!(shown[1], ("why?".into(), Some(None)));
    assert_eq!(t.shown()[0].recalled, Some(RecalledBy::Author));
}

/// A recalled message is nothing to read: the channel is unread up to the
/// newest one left, also where this device holds no line.
#[test]
fn a_recalled_message_leaves_nothing_unread() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, unread([12, 0], [10, 0], vec![]));
    assert_eq!(t.unread(A), [true, false]);
    // No line held says whether 11 is another one.
    t.msg(A, link, gone(12, RecalledBy::Author, 11, 13));
    assert_eq!(t.unread(A), [true, false]);
    t.msg(A, link, gone(11, RecalledBy::Author, 10, 14));
    assert_eq!(t.unread(A), [false, false]);
    t.msg(A, link, heard(1, chat(BOB, 20, "oops")));
    assert_eq!(t.unread(A), [true, false]);
    t.msg(A, link, gone(20, RecalledBy::Author, 10, 21));
    assert_eq!(t.unread(A), [false, false]);
    // One that a history brings recalled counts for nothing either.
    let mut late = chat(BOB, 30, "late");
    late.recall(RecalledBy::Author);
    let history = ServerMsg::History {
        channel: LOBBY,
        chats: vec![late],
        events: Vec::new(),
    };
    t.msg(A, link, history);
    assert_eq!(t.unread(A), [false, false]);
}

/// A reply to this user's message is a note as a mention is, and no longer
/// once either is recalled; a reply to anyone else's, or this user's own
/// reply to themselves, is none.
#[test]
fn a_reply_calls_on_the_author_of_its_original() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let mine = chat(ME, 5, "who comes?");
    let bobs = chat(BOB, 6, "not me");
    let said = [
        mine.clone(),
        bobs.clone(),
        replying(&mine, chat(BOB, 7, "me")),
        replying(&mine, chat(ME, 8, "I do")),
        replying(&bobs, chat(CY, 9, "a pity")),
        replying(&mine, to_me(chat(CY, 10, "@me later"))),
        replying(&mine, chat(CY, 11, "maybe")),
    ];
    for chat in said {
        t.msg(A, link, heard(1, chat));
    }
    assert_eq!(t.notes(), [11, 10, 7]);
    assert_eq!(t.reply_notes(), [11, 7], "10 names them");
    let to_me = |t: &mut T| -> Vec<_> {
        let all = t.shown().into_iter().filter(|m| m.mentions_me);
        all.map(|m| m.seq.unwrap()).collect()
    };
    assert_eq!(to_me(&mut t), [7, 10, 11]);
    t.msg(A, link, gone(11, RecalledBy::Author, 10, 12));
    assert_eq!(t.notes(), [10, 7]);
    t.msg(A, link, gone(5, RecalledBy::Author, 10, 13));
    assert_eq!(t.notes(), [10], "its text still mentions them");
    assert_eq!(to_me(&mut t), [10]);
}

/// A reply names its original to the server on each try, also after a
/// restart, and shows its quote from the start; the server's quote stands.
#[test]
fn a_reply_keeps_its_original_through_a_resend_and_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, heard(1, chat(BOB, 5, "\n when?\nnow?")));
    t.m.say(A, LOBBY, "at 8", None, Some(5)).unwrap();
    let names = |out: &[Out]| {
        out.iter().find_map(|o| match o {
            Out::Send(A, ClientMsg::Say { reply, .. }) => Some(*reply),
            _ => None,
        })
    };
    assert_eq!(names(&t.step()), Some(Some(5)));
    let quoted = Some(Quote {
        seq: 5,
        said: Some(Excerpt {
            from: BOB,
            name: "someone".into(),
            color: Color::default(),
            text: "when?".into(),
            picture: false,
            file: None,
        }),
    });
    let mine = |t: &mut T| t.shown().into_iter().find(|m| m.author == ME).unwrap();
    assert_eq!(mine(&mut t).reply, quoted);
    drop(t);

    let mut t = T::with(Store::open(&path, ME).unwrap());
    let link = t.online(A, vec![user(2, 1)]);
    let line = mine(&mut t);
    assert_eq!((line.delivery, line.reply), (Delivery::Failed, quoted));
    let out = t.resend(line.id);
    assert_eq!(names(&out), Some(Some(5)));
    // The original went meanwhile.
    let mut echo = echo(&out, 9);
    echo.reply = Some(Quote { seq: 5, said: None });
    t.msg(A, link, heard(1, echo.clone()));
    assert_eq!(mine(&mut t).reply, echo.reply);
}

/// A message the server took, and that was recalled before its author
/// heard so, turns recalled as the author sends it again.
#[test]
fn a_message_sent_again_after_its_recall_shows_recalled() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.say("once");
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    t.event(A, link, welcome(vec!["Lobby".into()], vec![]));
    let id = t.shown()[0].id;
    let mut echo = echo(&t.resend(id), 7);
    echo.recall(RecalledBy::Admin);
    t.msg(A, link, heard(1, echo));
    let shown = t.shown();
    assert_eq!((shown.len(), &*shown[0].text), (1, ""));
    assert_eq!(shown[0].recalled, Some(RecalledBy::Admin));
    assert_eq!(t.kept(A), [s("", Delivery::Sent)]);
}

/// This user recalls their own message, and an admin anyone's, where the
/// server knows of recalls, once it is sent, and only while online: nothing
/// waits to go later.
#[test]
fn who_may_recall_what_and_when() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, heard(1, chat(BOB, 5, "his")));
    let (_, out) = t.say("mine");
    let may = |t: &mut T| t.shown().iter().map(|m| m.may_recall).collect::<Vec<_>>();
    assert_eq!(may(&mut t), [None, None], "not his, nor one on its way");
    t.msg(A, link, heard(1, echo(&out, 6)));
    let author = Some(RecalledBy::Author);
    assert_eq!(may(&mut t), [None, author]);
    let ids: Vec<_> = t.shown().iter().map(|m| m.id).collect();
    let recall = |seq| {
        let channel = LOBBY;
        Out::Send(A, ClientMsg::Recall { channel, seq })
    };
    assert_eq!(t.act(Action::Recall(ids[0])), []);
    assert_eq!(t.act(Action::Recall(ids[1])), [recall(6)]);
    assert_eq!(may(&mut t), [None, author], "until the server says so");
    let admin = ServerMsg::Admin {
        id: ME,
        admin: true,
    };
    t.m.updates();
    t.msg(A, link, admin);
    let told = |u: &Update| {
        matches!(
            u,
            Update::Chat {
                server: A,
                chat: Some(_)
            }
        )
    };
    assert!(t.m.updates().iter().any(told), "the menus change at once");
    assert_eq!(may(&mut t), [Some(RecalledBy::Admin), author]);
    assert_eq!(t.act(Action::Recall(ids[0])), [recall(5)]);
    t.msg(A, link, gone(5, RecalledBy::Admin, 6, 7));
    assert_eq!(may(&mut t), [None, author]);
    assert_eq!(t.act(Action::Recall(ids[0])), []);

    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert_eq!(may(&mut t), [None, author], "the menu item stays");
    assert_eq!(t.act(Action::Recall(ids[1])), []);
    let link = T::dialed(&t.retry(A), A);
    let old = at_rev(
        welcome(vec!["Lobby".into()], vec![user(2, 1)]),
        RECALL_REV - 1,
    );
    let out = t.event(A, link, old);
    assert!(!out.contains(&recall(6)), "{out:?}");
    assert!(!t.room(A).replies);
    assert_eq!(may(&mut t), [None, None]);
}

/// A recalled picture and file leave this device, one still on its way too,
/// but not a file another message names, here or on another server.
#[test]
fn the_files_of_a_recalled_message_leave_this_device() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let other = t.online(B, vec![user(2, 1)]);
    let picture = picture(1);
    t.msg(A, link, theirs(1, 1));
    t.blob(A, link, fetched(101, 100));
    t.act(Action::OpenImage {
        server: A,
        image: picture.full,
    });
    // Its full picture is on its way as the recall comes.
    t.msg(A, link, gone(1, RecalledBy::Author, 0, 10));
    assert_eq!(t.deleted(), [picture.thumb]);
    t.blob(A, link, fetched(1, 1000));
    assert!(!t.cache().has(picture.full) && !t.cache().has(picture.thumb));

    // Said again, it is fetched again.
    let again = howl_proto::Chat {
        image: Some(picture),
        ..chat(BOB, 12, "")
    };
    let out = t.msg(A, link, heard(1, again.clone()));
    assert_eq!(out, [get(picture.thumb, Purpose::Thumb)]);
    t.blob(A, link, fetched(101, 100));
    t.msg(B, other, heard(1, again));
    t.deleted();
    t.msg(A, link, gone(12, RecalledBy::Author, 0, 13));
    assert_eq!(t.deleted(), [], "a message on B names it");
    t.msg(B, other, gone(12, RecalledBy::Author, 0, 13));
    assert_eq!(t.deleted(), [picture.thumb]);

    // A file asked for is answered: it is gone.
    let file = |seq| howl_proto::Chat {
        file: Some(howl_proto::ChatFile {
            hash: hash(3),
            name: "3.zip".into(),
            size: 100,
        }),
        ..chat(BOB, seq, "")
    };
    t.msg(A, link, heard(1, file(20)));
    t.fetch_file(3);
    t.m.updates();
    t.msg(A, link, gone(20, RecalledBy::Author, 0, 21));
    assert_eq!(t.fetched(), [(hash(3), Err(Unfetched::Gone))]);
    t.blob(A, link, fetched(3, 100));
    assert!(!t.cache().has(hash(3)));
}
