use howl_proto::{Excerpt, Quote, RECALL_REV, Recall, RecalledBy};

use super::*;
use crate::view::{Recalled, Update};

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
/// and the next login tells the server so. The front end hears of it first.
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
    t.updates();
    t.msg(A, link, gone(5, RecalledBy::Admin, 6, 9));
    let which = Recalled::These(vec![(LOBBY, 5)]);
    let told = Update::Recalled {
        server: A,
        which,
        live: false,
    };
    assert_eq!(t.updates().first(), Some(&told), "before the blocks");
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
    t.updates();
    t.msg(A, link, cut);
    let told = Update::Recalled {
        server: A,
        which: Recalled::Any,
        live: false,
    };
    assert_eq!(t.updates().first(), Some(&told));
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
    t.updates();
    // No line held says whether 11 is another one.
    t.msg(A, link, gone(12, RecalledBy::Author, 11, 13));
    assert!(matches!(
        t.updates().first(),
        Some(Update::Recalled { live: true, .. })
    ));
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
            sticker: false,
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

/// A picture and a file name their original on each try as a text does:
/// after the core made them, after the upload, again when the server lost
/// a blob, and after a lost link and a restart. An original recalled while
/// the core makes the file shows no word of it.
#[test]
fn a_picture_and_a_file_keep_their_original_until_they_go() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, heard(1, chat(BOB, 5, "show me")));
    t.msg(A, link, heard(1, chat(BOB, 6, "oops")));
    let attach = |t: &mut T, seq| {
        let source = Source::Bytes(vec![1]);
        let later = t.m.attach(A, LOBBY, "a.pdf".into(), source, Some(seq));
        assert!(matches!(later, Answer::Later(_)));
        t.step()
    };
    let replies = |out: &[Out]| -> Vec<Option<u64>> {
        out.iter()
            .filter_map(|o| match o {
                Out::Send(A, ClientMsg::Say { reply, .. }) => Some(*reply),
                _ => None,
            })
            .collect()
    };
    let p = picture(1);
    let out = attach(&mut t, 5);
    let made = Made::Picture(p, [vec![1; 1000], vec![2; 100]]);
    let out = t.made(&out, Ok(made)).1;
    assert_eq!(out, [Out::Put(A, p.full), Out::Put(A, p.thumb)]);
    let upload = |t: &mut T, link| {
        t.blob(A, link, BlobEvent::Stored(p.full));
        t.blob(A, link, BlobEvent::Stored(p.thumb))
    };
    let out = upload(&mut t, link);
    assert_eq!(replies(&out), [Some(5)]);
    let lost = echo(&out, 7).say_id;
    t.msg(A, link, ServerMsg::NotSaid(lost));
    assert_eq!(replies(&upload(&mut t, link)), [Some(5)]);

    let out = attach(&mut t, 6);
    t.msg(A, link, gone(6, RecalledBy::Author, 10, 12));
    let file = Made::File(hash(7), Content::Bytes(vec![1]));
    assert_eq!(t.made(&out, Ok(file)).0, Some(Ok(())));
    let words = |t: &mut T| -> Vec<_> {
        let mine = t.shown().into_iter().filter(|m| m.author == ME);
        mine.map(|m| m.reply.unwrap())
            .map(|q| (q.seq, q.said.map(|s| s.text)))
            .collect()
    };
    let quoted = [(5, Some("show me".to_owned())), (6, None)];
    assert_eq!(words(&mut t), quoted);

    let mut t = t.restart();
    let link = t.online(A, vec![user(2, 1)]);
    assert_eq!(words(&mut t), quoted);
    let ids: Vec<i64> = (t.shown().iter())
        .filter(|m| m.delivery == Delivery::Failed)
        .map(|m| m.id)
        .collect();
    t.resend(ids[0]);
    assert_eq!(replies(&upload(&mut t, link)), [Some(5)]);
    t.resend(ids[1]);
    let out = t.blob(A, link, BlobEvent::Stored(hash(7)));
    assert_eq!(replies(&out), [Some(6)]);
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
    t.updates();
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
    assert!(t.updates().iter().any(told), "the menus change at once");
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
    t.updates();
    t.msg(A, link, gone(20, RecalledBy::Author, 0, 21));
    assert_eq!(t.fetched(), [(hash(3), Err(Unfetched::Gone))]);
    t.blob(A, link, fetched(3, 100));
    assert!(!t.cache().has(hash(3)));
}

/// Bob's message `seq` with the picture `picture(n)`.
fn pictured(seq: u64, n: u8) -> howl_proto::Chat {
    howl_proto::Chat {
        image: Some(picture(n)),
        ..chat(BOB, seq, "")
    }
}

/// The server's word that more messages were recalled than it tells of.
fn cut(newest: u64) -> ServerMsg {
    ServerMsg::Recalled {
        recalls: Vec::new(),
        newest,
        cut: true,
    }
}

impl T {
    /// Drops the link of `key` and logs in again past a gap up to `last`,
    /// so every line held in Lobby goes.
    fn past_a_gap(&mut self, key: ServerKey, last: u64) -> u64 {
        let link = self.link(key);
        self.event(key, link, LinkEvent::Lost(Failure::Dropped));
        let link = Self::dialed(&self.retry(key), key);
        let channels = vec!["Lobby".into(), "Side".into()];
        self.event(key, link, welcome(channels, vec![user(2, 1)]));
        self.msg(key, link, history(1, last..last + 1));
        self.msg(key, link, unread([last, 0], [last, 0], vec![]));
        assert_eq!(self.held(key, LOBBY), 1);
        link
    }

    /// The next start of the app, on the same store and files.
    pub(super) fn restart(self) -> Self {
        let mut cache = Cache::empty("/images".into());
        let blobs: Vec<Hash> = self.cache().blobs().collect();
        for blob in blobs {
            cache.save(blob, Content::Bytes(vec![0; 100]));
            cache.done(FileDone::Saved(blob, true));
        }
        let m = Model::new(ME, self.store.load(ME).unwrap(), cache);
        let files = Vec::new();
        let mut t = Self { m, files, ..self };
        t.step();
        t
    }

    /// The names the store keeps, by blob.
    fn named(&self) -> Vec<Hash> {
        let mut blobs: Vec<_> = (self.store.load(ME).unwrap().named)
            .into_iter()
            .map(|(blob, _)| blob)
            .collect();
        blobs.sort();
        blobs
    }
}

/// The device knows which messages name a file after their lines are gone:
/// the file goes with the last of them to be recalled, on any server.
#[test]
fn a_file_goes_with_the_last_message_that_names_it_long_after_the_lines() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let other = t.online(B, vec![user(2, 1)]);
    let thumb = picture(1).thumb;
    t.msg(A, link, heard(1, pictured(5, 1)));
    t.blob(A, link, fetched(101, 100));
    t.msg(A, link, heard(1, pictured(6, 1)));
    t.msg(B, other, heard(1, pictured(5, 1)));
    let link = t.past_a_gap(A, 30);
    let other = t.past_a_gap(B, 30);
    t.msg(A, link, gone(5, RecalledBy::Author, 30, 31));
    t.msg(A, link, gone(6, RecalledBy::Author, 30, 32));
    assert_eq!(t.deleted(), [], "a message on B names it");
    t.msg(B, other, gone(5, RecalledBy::Author, 30, 31));
    assert_eq!(t.deleted(), [thumb]);
    assert_eq!(t.named(), []);

    // One on its way from B as the last message to name it goes, on A.
    for (key, link) in [(A, link), (B, other)] {
        t.msg(key, link, heard(1, pictured(40, 2)));
    }
    t.msg(B, other, gone(40, RecalledBy::Author, 30, 41));
    t.msg(A, link, gone(40, RecalledBy::Author, 30, 41));
    t.blob(B, other, fetched(102, 100));
    assert!(!t.cache().has(picture(2).thumb));
}

/// A picture of a line not sent yet stays when a message with the same one
/// is recalled, and goes with the line.
#[test]
fn a_recalled_picture_a_line_not_sent_names_goes_with_that_line() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let mine = picture(1);
    t.show(mine);
    t.blob(A, link, BlobEvent::Unstored(mine.full));
    t.msg(A, link, heard(1, pictured(5, 1)));
    t.msg(A, link, gone(5, RecalledBy::Author, 0, 6));
    assert_eq!(t.deleted(), []);
    let failed = t.shown().into_iter().find(|m| m.seq.is_none()).unwrap();
    t.act(Action::Discard(failed.id));
    let mut gone = t.deleted();
    gone.sort();
    assert_eq!(gone, [mine.full, mine.thumb]);
}

/// A catch-up that does not say which messages were recalled takes every
/// chat file of that server, also of the lines long gone, but none that
/// something else names: a message on another server, or an avatar.
#[test]
fn a_cut_catch_up_takes_the_files_of_the_lines_long_gone() {
    let mut t = T::new();
    let ann = User {
        avatar: Some(picture(3).thumb),
        ..user(3, 1)
    };
    let link = t.online(A, vec![user(2, 1)]);
    let other = t.online(B, vec![user(2, 1), ann]);
    for n in 1..=3 {
        t.msg(A, link, heard(1, pictured(4 + u64::from(n), n)));
        t.blob(A, link, fetched(100 + n, 100));
    }
    t.msg(B, other, heard(1, pictured(5, 2)));
    let link = t.past_a_gap(A, 30);
    t.deleted();
    t.msg(A, link, cut(900));
    assert_eq!(t.deleted(), [picture(1).thumb]);
}

/// A file that comes after its line is gone, as one asked for in the older
/// pages of a channel the user then left, is known by its message too.
#[test]
fn a_file_that_comes_after_its_line_is_gone_goes_with_its_recall() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    // As many as the window keeps: an older one stays while its page shows.
    t.msg(A, link, history(1, 40..540));
    t.act(Action::Older(A));
    let page = ServerMsg::Page {
        channel: LOBBY,
        before: 40,
        chats: vec![pictured(30, 1)],
        events: Vec::new(),
        start: true,
    };
    t.msg(A, link, page);
    assert_eq!(t.held(A, LOBBY), 501);
    let full = picture(1).full;
    let open = Action::OpenImage {
        server: A,
        image: full,
    };
    assert_eq!(t.act(open), [get(full, Purpose::Full)]);
    t.join(link, 2);
    assert_eq!(t.held(A, LOBBY), 500, "the older page is gone");
    t.blob(A, link, fetched(1, 1000));
    assert!(t.cache().has(full));
    t.msg(A, link, gone(30, RecalledBy::Author, 539, 600));
    assert_eq!(t.deleted(), [full]);
}

/// A channel deleted takes its messages and the files only they name; a
/// file a message elsewhere names goes with that one's recall.
#[test]
fn a_deleted_channel_names_no_file() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, heard(1, pictured(5, 1)));
    t.blob(A, link, fetched(101, 100));
    t.join(link, 2);
    t.msg(A, link, heard(2, pictured(6, 1)));
    t.msg(A, link, heard(2, pictured(7, 2)));
    t.blob(A, link, fetched(102, 100));
    t.join(link, 1);
    let mut left = two_channels();
    left.channels.truncate(1);
    t.msg(A, link, ServerMsg::Server(left));
    assert_eq!(t.deleted(), [picture(2).thumb]);
    t.msg(A, link, gone(5, RecalledBy::Author, 0, 8));
    assert_eq!(t.deleted(), [picture(1).thumb]);
}

/// The memory of a file is no longer than the file: it goes with it when
/// the cache lets it go and with its server, and one fetched again is known
/// again.
#[test]
fn what_names_a_file_is_forgotten_with_the_file() {
    let mut t = T::new();
    t.cache_mut().set_quota(150);
    let link = t.online(A, vec![user(2, 1)]);
    let thumb = |n| picture(n).thumb;
    t.msg(A, link, heard(1, pictured(5, 1)));
    t.blob(A, link, fetched(101, 100));
    assert_eq!(t.named(), [thumb(1)]);
    t.join(link, 2);
    t.msg(A, link, heard(2, pictured(6, 2)));
    t.blob(A, link, fetched(102, 100));
    assert_eq!(t.deleted(), [thumb(1)]);
    assert_eq!(t.named(), [thumb(2)]);
    t.join(link, 1);
    t.blob(A, link, fetched(101, 100));
    assert_eq!(t.named(), [thumb(1)]);
    let link = t.past_a_gap(A, 30);
    t.deleted();
    t.msg(A, link, gone(5, RecalledBy::Author, 30, 31));
    assert_eq!(t.deleted(), [thumb(1)]);
    t.msg(A, link, heard(1, pictured(40, 3)));
    t.blob(A, link, fetched(103, 100));
    t.act(Action::RemoveServer(A));
    assert_eq!(t.deleted(), [thumb(3)]);
    assert_eq!(t.named(), []);
}

/// A start deletes the files nothing names, but not the picture of a line
/// not sent yet, which no message names.
#[test]
fn a_start_keeps_the_picture_of_a_line_not_sent() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let mine = picture(1);
    t.show(mine);
    t.blob(A, link, BlobEvent::Unstored(mine.full));
    let mut t = t.restart();
    assert_eq!(t.deleted(), []);
    assert!(t.cache().has(mine.full) && t.cache().has(mine.thumb));
}

/// A recalled message names its file no more after a restart either, so the
/// file goes with the other message that named it.
#[test]
fn a_recalled_message_names_no_file_after_a_restart() {
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, heard(1, pictured(5, 1)));
    t.blob(A, link, fetched(101, 100));
    t.msg(A, link, heard(1, pictured(6, 1)));
    t.msg(A, link, gone(5, RecalledBy::Author, 6, 7));
    let mut t = t.restart();
    assert_eq!(t.deleted(), []);
    let link = t.online(A, vec![user(2, 1)]);
    t.msg(A, link, gone(6, RecalledBy::Author, 0, 8));
    assert_eq!(t.deleted(), [picture(1).thumb]);
}
