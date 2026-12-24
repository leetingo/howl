//! What the user typed in each channel and has not sent, as the store
//! keeps it for the next start. The front end holds the text the user
//! edits; this copy only follows it.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use tokio::time::Instant;

use super::RoomState;
use super::fx::Fx;
use crate::store::Write;
use crate::view::{ChannelId, Draft, MAX_DRAFT_CHARS, Recalled, ServerKey};

/// How long a draft rests before it goes to the store: a write at each key
/// would be a commit each.
pub(super) const REST: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct Drafts {
    held: HashMap<ChannelId, Draft>,
    /// The channels whose draft the store holds as it was before, and when
    /// each is due there.
    unsaved: HashMap<ChannelId, Instant>,
}

impl Drafts {
    pub(super) fn keep(&mut self, channel: ChannelId, draft: Draft) {
        self.held.insert(channel, draft);
    }

    /// The draft in `channel` is `draft` now, `None` for none. It goes to
    /// the store at `due`.
    pub(super) fn set(&mut self, channel: ChannelId, mut draft: Option<Draft>, now: Instant) {
        if let Some(Draft { text, .. }) = &mut draft
            && let Some((end, _)) = text.char_indices().nth(MAX_DRAFT_CHARS)
        {
            text.truncate(end);
        }
        if self.held.get(&channel) == draft.as_ref() {
            return;
        }
        match draft {
            Some(draft) => self.held.insert(channel, draft),
            None => self.held.remove(&channel),
        };
        self.unsaved.insert(channel, now + REST);
    }

    /// When the drafts changed go to the store, if any did.
    pub(super) fn due(&self) -> Option<Instant> {
        self.unsaved.values().min().copied()
    }

    /// Writes every draft changed, due or not.
    pub(super) fn save(&mut self, key: ServerKey, fx: &mut Fx) {
        let unsaved = std::mem::take(&mut self.unsaved);
        self.write(key, unsaved.into_keys(), fx);
    }

    /// The draft in `channel` is a message now. The store loses it in the
    /// step that keeps the message, so a crash never leaves both.
    pub(super) fn sent(&mut self, key: ServerKey, channel: ChannelId, fx: &mut Fx) {
        if self.held.remove(&channel).is_some() | self.unsaved.remove(&channel).is_some() {
            self.write(key, [channel], fx);
        }
    }

    /// The drafts of the channels that `room` lacks go: an id is never
    /// given to another channel.
    pub(super) fn forget_gone(&mut self, key: ServerKey, room: &RoomState, fx: &mut Fx) {
        let all = self.held.keys().chain(self.unsaved.keys());
        let gone: HashSet<_> = (all.copied())
            .filter(|c| room.channel(*c).is_none())
            .collect();
        for channel in &gone {
            self.held.remove(channel);
            self.unsaved.remove(channel);
        }
        self.write(key, gone, fx);
    }

    /// Each draft that answers one of `which` answers nothing any more. The
    /// store loses the quote at once, with the text recalled.
    pub(super) fn recalled(&mut self, key: ServerKey, which: &Recalled, fx: &mut Fx) {
        let answers = |c: ChannelId, d: &Draft| {
            (d.reply.as_ref()).is_some_and(|quote| which.takes(c, quote.seq))
        };
        let touched: Vec<_> = (self.held.iter())
            .filter(|(c, d)| answers(**c, d))
            .map(|(c, _)| *c)
            .collect();
        for channel in &touched {
            let draft = self.held.get_mut(channel).unwrap();
            draft.reply = None;
            if draft.text.is_empty() {
                self.held.remove(channel);
            }
            self.unsaved.remove(channel);
        }
        self.write(key, touched, fx);
    }

    fn write(&self, server: ServerKey, channels: impl IntoIterator<Item = ChannelId>, fx: &mut Fx) {
        fx.writes(channels.into_iter().map(|channel| Write::Draft {
            server,
            channel,
            draft: self.held.get(&channel).cloned(),
        }));
    }
}
