//! Where this user is on each server: the channel they chose, and the
//! state, moves and name a session sent, which the server echoes.

use howl_proto::{ChannelInfo, ClientMsg, VoiceState, valid_name};

use super::RoomState;
use super::fx::Fx;
use super::shares::Shares;
use crate::view::{ChannelId, ServerKey};

/// A channel the user chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Want {
    First,
    /// As an invite link names it, until the server's channels are known.
    Named(String),
    Channel(ChannelId),
}

impl Want {
    /// The channel it means among `channels`: the first for a choice of
    /// none, or of one the server lacks.
    pub(super) fn among(&self, channels: &[ChannelInfo]) -> Option<ChannelId> {
        let found = match self {
            Self::First => None,
            Self::Named(name) => channels.iter().find(|c| c.name == *name),
            Self::Channel(id) => channels.iter().find(|c| c.id == *id),
        };
        found.or(channels.first()).map(|c| c.id)
    }

    /// The server's channels are known now, so the choice goes by its
    /// channel's id from here on, through renames and reorders.
    pub(super) fn by_id(&mut self, channels: &[ChannelInfo]) {
        *self = self.among(channels).map_or(Self::First, Self::Channel);
    }

    /// Makes `want` the channel this user goes to. A share and a watch
    /// belong to their channel: going to another ends them, and going back
    /// to a share's channel after a dropped link keeps it.
    pub(super) fn choose(
        &mut self,
        want: Want,
        key: ServerKey,
        room: Option<&RoomState>,
        shares: &mut Shares,
    ) {
        let Some(room) = room else {
            *self = want;
            return;
        };
        let to = want.among(&room.channels);
        shares.going(key, Some(room.here()), to);
        // By id, as the server's channels are known.
        *self = to.map_or(want, Self::Channel);
    }

    /// A channel chosen that went leaves the user where the server holds
    /// them, not in whichever channel is first.
    pub(super) fn forget_gone(&mut self, room: &RoomState) {
        if let Self::Channel(c) = *self
            && room.channel(c).is_none()
        {
            *self = Self::Channel(room.here());
        }
    }
}

/// What a session sent the server of this user.
pub(super) struct Sent {
    /// What the server holds for this user once it reads what was sent.
    state: VoiceState,
    /// The `SetState`s and `Move`s sent that the server has not echoed
    /// yet. Each differs from the one of its kind before it, so the
    /// server echoes each, with a `State` or a `Moved`; until then it
    /// holds an older state or channel.
    unechoed: u32,
    /// The `Move`s among them. The server answers each with a `Moved` of
    /// this user and no `by`; an admin's move comes between them.
    moving: u32,
    channel: ChannelId,
    /// The name the server has for this user once it reads what was
    /// sent.
    name: String,
}

impl Sent {
    /// A new session holds the defaults until this user sends otherwise.
    pub(super) fn new(landed: ChannelId, name: String) -> Self {
        Self {
            state: VoiceState::default(),
            unechoed: 0,
            moving: 0,
            channel: landed,
            name,
        }
    }

    /// The channel the server will hold this user in once it reads what
    /// was sent.
    pub(super) fn channel(&self) -> ChannelId {
        self.channel
    }

    /// The channel this user's moves on their way go to: the server
    /// answers them in order, so the last one sent wins.
    pub(super) fn going(&self) -> Option<ChannelId> {
        (self.moving > 0).then_some(self.channel)
    }

    /// The server echoed every state and move sent.
    pub(super) fn settled(&self) -> bool {
        self.unechoed == 0
    }

    /// The server echoed a `SetState`.
    pub(super) fn state_echoed(&mut self) {
        self.unechoed = self.unechoed.saturating_sub(1);
    }

    /// The server echoed a `Move`. Returns whether none is on its way now.
    pub(super) fn move_echoed(&mut self) -> bool {
        self.moving = self.moving.saturating_sub(1);
        self.unechoed = self.unechoed.saturating_sub(1);
        self.moving == 0
    }

    /// An admin moved this user while no move of theirs was on its way:
    /// the user stays there.
    pub(super) fn moved_by_admin(&mut self, channel: ChannelId, want: &mut Want) {
        self.channel = channel;
        *want = Want::Channel(channel);
    }

    /// Sends the server the name, the state and the channel it must hold,
    /// where they differ from what was sent.
    pub(super) fn reconcile(
        &mut self,
        key: ServerKey,
        name: &String,
        state: VoiceState,
        want: Option<ChannelId>,
        fx: &mut Fx,
    ) {
        // A server closes the link for a bad name, so one is never sent;
        // it fails at the next connect instead.
        if *name != self.name && valid_name(name) {
            self.name.clone_from(name);
            fx.send(key, ClientMsg::Rename(name.clone()));
        }
        if self.state != state {
            self.state = state;
            self.unechoed += 1;
            fx.send(key, ClientMsg::SetState(state));
        }
        if let Some(channel) = want.filter(|c| *c != self.channel) {
            self.channel = channel;
            self.unechoed += 1;
            self.moving += 1;
            fx.send(key, ClientMsg::Move(channel));
            // The room shows the move on its way, and the chat follows it.
            fx.server_changed();
            fx.chat_changed(key);
        }
    }
}
