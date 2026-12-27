//! Messages for tests, each made of what the test is about: a new field
//! edits this file and not every test.

use crate::{
    ChannelId, ChatFile, ClientMsg, Invoke, Keypair, LaneAsk, LaneEnds, LaneKeys, LaneSetup,
    Mention, Picture, SayId, ServerKey, ShareId, Sticker, UserId,
};

/// The keys of the sharer and of the watcher of `setup`'s lane, after the
/// handshake of two users made up for it.
pub fn lane_keys(setup: &LaneSetup) -> [LaneKeys; 2] {
    let users = [Keypair::generate(), Keypair::generate()];
    let ends = |n: usize| LaneEnds {
        me: &users[n],
        peer: UserId(*users[1 - n].public()),
        server: ServerKey([0; 32]),
        share: ShareId(0),
    };
    let (ask, hello) = LaneAsk::new(&ends(1));
    let (sharer, answer) = LaneKeys::sharer(setup, &ends(0), Some(&hello)).expect("a true hello");
    let mut watcher = LaneKeys::watcher(setup, ask);
    assert!(answer.is_none_or(|a| watcher.answered(&a)));
    [sharer, watcher]
}

/// `ClientMsg::Say`, as a struct that takes `..`.
pub struct Say {
    pub say_id: SayId,
    pub text: String,
    pub mentions: Vec<Mention>,
    pub image: Option<Picture>,
    pub file: Option<ChatFile>,
    pub channel: Option<ChannelId>,
    pub command: Option<Invoke>,
    pub reply: Option<u64>,
    pub sticker: Option<Sticker>,
}

impl Say {
    /// Plain text, in the channel the user is in.
    pub fn new(say_id: SayId, text: impl Into<String>) -> Say {
        Say {
            say_id,
            text: text.into(),
            mentions: Vec::new(),
            image: None,
            file: None,
            channel: None,
            command: None,
            reply: None,
            sticker: None,
        }
    }
}

impl From<Say> for ClientMsg {
    fn from(say: Say) -> ClientMsg {
        let Say {
            say_id,
            text,
            mentions,
            image,
            file,
            channel,
            command,
            reply,
            sticker,
        } = say;
        ClientMsg::Say {
            say_id,
            text,
            mentions,
            image,
            file,
            channel,
            command,
            reply,
            sticker,
        }
    }
}
