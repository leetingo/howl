use howl_proto::{Excerpt, Quote, Recall, RecalledBy};

use super::*;
use crate::model::drafts::REST;
use crate::view::{Draft, MAX_DRAFT_CHARS};

fn text(text: &str) -> Draft {
    Draft {
        text: text.into(),
        command: None,
        reply: None,
    }
}

/// `draft` as an answer to message `seq`.
fn answering(seq: u64, draft: Draft) -> Draft {
    let said = Excerpt {
        from: UserId([2; 32]),
        name: "Bob".into(),
        color: Color::default(),
        text: "secret".into(),
        picture: false,
        file: None,
        sticker: false,
    };
    let said = Some(said);
    Draft {
        reply: Some(Quote { seq, said }),
        ..draft
    }
}

impl T {
    fn draft(&mut self, channel: ChannelId, draft: Option<Draft>) {
        self.m.set_draft(A, channel, draft, self.now);
        self.step();
    }

    /// The drafts the store holds, as a kill would leave them.
    fn drafts(&self) -> Vec<(ChannelId, Draft)> {
        let kept = self.store.load(ME).unwrap().drafts;
        (kept.into_iter())
            .map(|(server, channel, draft)| {
                assert_eq!(server, A);
                (channel, draft)
            })
            .collect()
    }
}

/// A draft goes to the store once the user rests, not at each key, and
/// the text they emptied leaves it so too.
#[test]
fn a_draft_goes_to_the_store_a_while_after_the_last_edit() {
    let mut t = T::new();
    t.draft(LOBBY, Some(text("h")));
    t.pass(REST / 2);
    t.draft(LOBBY, Some(text("hi")));
    t.pass(REST / 2);
    assert_eq!(t.drafts(), [], "still typing");
    assert_eq!(t.m.deadline(), Some(t.now + REST / 2));
    t.pass(REST / 2);
    assert_eq!(t.drafts(), [(LOBBY, text("hi"))]);
    assert_eq!(t.m.deadline(), None);
    t.draft(LOBBY, Some(text("hi")));
    assert_eq!(t.m.deadline(), None, "nothing new");
    t.draft(LOBBY, None);
    t.pass(REST);
    assert_eq!(t.drafts(), []);
}

/// The system may end a phone's app in the background without a word.
#[test]
fn the_drafts_go_to_the_store_at_once_in_the_background() {
    let mut t = T::new();
    t.draft(LOBBY, Some(text("hi")));
    t.act(Action::Background(true));
    assert_eq!(t.drafts(), [(LOBBY, text("hi"))]);
    assert_eq!(t.m.deadline(), None);
}

/// The next start tells the front end the drafts once, with the servers.
#[test]
fn a_start_tells_the_drafts_the_last_run_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("howl.db");
    let mut t = T::with(Store::open(&path, ME).unwrap());
    t.draft(SIDE, Some(text("hi")));
    t.act(Action::Background(true));
    drop(t);
    let mut t = T::with(Store::open(&path, ME).unwrap());
    let updates = t.m.updates();
    assert!(updates.contains(&Update::Drafts(vec![(A, SIDE, text("hi"))])));
    assert!(updates.iter().any(|u| matches!(u, Update::Servers(_))));
    t.act(Action::SetName("Annie".into()));
    let again = t.m.updates();
    assert!(!again.iter().any(|u| matches!(u, Update::Drafts(_))));
}

/// One transaction takes the draft and keeps the message it became, so a
/// crash leaves one of the two. A text the core refused stays a draft.
#[test]
fn a_draft_sent_leaves_the_store_with_the_message_it_became() {
    let mut t = T::new();
    t.draft(LOBBY, Some(text("hi")));
    t.pass(REST);
    assert_eq!(
        t.m.say(A, LOBBY, "hi", None, None),
        Err(NotSent::NotHere),
        "no room yet"
    );
    t.online(A, vec![]);
    assert_eq!(t.drafts(), [(LOBBY, text("hi"))]);

    assert_eq!(t.m.say(A, LOBBY, "hi", None, None), Ok(()));
    let step = t.m.take_writes();
    let line = |w: &Write| matches!(w, Write::Line { line, .. } if line.text == "hi");
    let gone = |w: &Write| {
        matches!(
            w,
            Write::Draft {
                server: A,
                channel: LOBBY,
                draft: None
            }
        )
    };
    assert!(step.iter().any(line) && step.iter().any(gone), "{step:?}");
    t.store.write(&step).unwrap();
    assert_eq!(t.drafts(), []);

    // One that never rested long enough to be written comes back no more
    // than one that did.
    t.draft(LOBBY, Some(text("quick")));
    assert!(t.say("quick").0);
    assert_eq!(t.m.deadline(), None);
    t.pass(REST);
    assert_eq!(t.drafts(), []);
}

/// A draft goes with its server, and with its channel, deleted while this
/// user is there or while they are away.
#[test]
fn a_draft_goes_with_its_server_and_its_channel() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.draft(LOBBY, Some(text("one")));
    t.draft(SIDE, Some(text("two")));
    t.pass(REST);
    assert_eq!(t.drafts().len(), 2);
    let mut left = two_channels();
    left.channels.pop();
    t.msg(A, link, ServerMsg::Server(left));
    assert_eq!(t.drafts(), [(LOBBY, text("one"))]);
    t.draft(SIDE, Some(text("late")));
    assert_eq!(t.m.deadline(), None, "no such channel");

    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    t.welcome(A, link, &["Side"]);
    assert_eq!(t.drafts(), []);

    t.draft(SIDE, Some(text("two")));
    t.pass(REST);
    assert_eq!(t.drafts(), [(SIDE, text("two"))]);
    t.draft(SIDE, Some(text("two more")));
    t.act(Action::RemoveServer(A));
    t.draft(SIDE, Some(text("late")));
    t.pass(REST);
    assert_eq!(t.drafts(), []);
}

/// A recall takes the quote from the draft that answers the message, in
/// the step that tells the store of the recall, and never the user's text.
#[test]
fn a_draft_loses_only_its_reply_to_a_message_recalled() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let recalled = |recalls: &[(ChannelId, u64)], cut| ServerMsg::Recalled {
        recalls: (recalls.iter())
            .map(|&(channel, seq)| Recall {
                channel,
                seq,
                by: RecalledBy::Author,
                last: 0,
            })
            .collect(),
        newest: 9,
        cut,
    };
    t.draft(LOBBY, Some(answering(5, text("why?"))));
    t.draft(SIDE, Some(answering(6, text(""))));
    t.pass(REST);
    t.msg(A, link, recalled(&[(LOBBY, 5), (LOBBY, 6)], false));
    let left = [(LOBBY, text("why?")), (SIDE, answering(6, text("")))];
    assert_eq!(t.drafts(), left);

    // Not at the disk yet, and more recalls than the server tells apart.
    t.draft(LOBBY, Some(answering(7, text("why not?"))));
    t.msg(A, link, recalled(&[], true));
    assert_eq!(t.drafts(), [(LOBBY, text("why not?"))]);
}

/// The store keeps no text of any length, and one it cut still cannot go
/// as a message.
#[test]
fn a_draft_past_the_bound_is_kept_cut_and_too_long_to_send() {
    let mut t = T::new();
    let whole = "名".repeat(MAX_DRAFT_CHARS);
    t.draft(LOBBY, Some(text(&whole)));
    t.draft(SIDE, Some(text(&format!("{whole}字"))));
    t.pass(REST);
    assert_eq!(t.drafts(), [LOBBY, SIDE].map(|c| (c, text(&whole))));
    assert_eq!(crate::chat_text(&whole), Err(NotSent::TooLong));
}
