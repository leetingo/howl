//! The server's lists the front end asked for, the invites this session
//! asked for, and the admin changes the user asks of the server.

use std::collections::VecDeque;

use howl_proto::{ClientMsg, INVITE_DAYS, User, relay_bitrates, valid_name};

use super::RoomState;
use super::fx::Fx;
use crate::view::{AdminChange, ChannelId, MemberInfo, ServerKey, UserId};

/// The lists of the server's that the front end asked for. Each new
/// session asks for them again, as a list open through a dropped link
/// waits for an answer its first request may have lost.
#[derive(Default)]
pub(super) struct Lists {
    members: bool,
    invites: bool,
    bans: bool,
    /// The server's last member list, with names and roles that live
    /// events changed since.
    list: Option<Vec<MemberInfo>>,
}

impl Lists {
    /// Marks the list `msg` asks for as asked.
    pub(super) fn ask(&mut self, msg: &ClientMsg) {
        match msg {
            ClientMsg::Members => self.members = true,
            ClientMsg::Invites => self.invites = true,
            ClientMsg::Bans => self.bans = true,
            _ => {}
        }
    }

    pub(super) fn asked_members(&self) -> bool {
        self.members
    }

    pub(super) fn asked_invites(&self) -> bool {
        self.invites
    }

    /// What a new session asks again. The server lists its bans to an
    /// admin alone and denies anyone else, with a notice.
    pub(super) fn asks(&self, admin: bool) -> Vec<ClientMsg> {
        let asks = [
            (self.members, ClientMsg::Members),
            (self.invites, ClientMsg::Invites),
            (self.bans && admin, ClientMsg::Bans),
        ];
        (asks.into_iter())
            .filter_map(|(asked, msg)| asked.then_some(msg))
            .collect()
    }

    pub(super) fn list(&self) -> Option<&Vec<MemberInfo>> {
        self.list.as_ref()
    }

    pub(super) fn set(&mut self, key: ServerKey, list: Vec<MemberInfo>, fx: &mut Fx) {
        self.list = Some(list);
        fx.members_changed(key);
    }

    /// A member who came online shows by their name and role now. Only
    /// the server's list adds a member: it is checked as a whole and has
    /// the server's time.
    pub(super) fn joined(&mut self, key: ServerKey, user: &User, fx: &mut Fx) {
        let Some(list) = &mut self.list else { return };
        match list.iter_mut().find(|m| m.id == user.id) {
            Some(m) => {
                m.name.clone_from(&user.name);
                m.admin = user.admin;
                fx.members_changed(key);
            }
            None => fx.send(key, ClientMsg::Members),
        }
    }

    /// Changes the member `id` as a live event says.
    pub(super) fn patch(
        &mut self,
        key: ServerKey,
        id: UserId,
        change: impl FnOnce(&mut MemberInfo),
        fx: &mut Fx,
    ) {
        if let Some(m) = self.list.iter_mut().flatten().find(|m| m.id == id) {
            change(m);
            fx.members_changed(key);
        }
    }

    pub(super) fn removed(&mut self, key: ServerKey, id: UserId, fx: &mut Fx) {
        if let Some(list) = &mut self.list {
            let before = list.len();
            list.retain(|m| m.id != id);
            if list.len() != before {
                fx.members_changed(key);
            }
        }
    }
}

/// The front end's names of the `ClientMsg::Invite`s sent on this session
/// and not answered yet, oldest first: the server answers each once, in
/// order, so an answer is the oldest one's, and one with none waiting is
/// ignored.
#[derive(Default)]
pub(super) struct Pending(VecDeque<u64>);

impl Pending {
    /// Asks the server for a new invite link and keeps the request's name
    /// for its answer.
    pub(super) fn invite(
        &mut self,
        key: ServerKey,
        days: u8,
        admin: bool,
        request: u64,
        fx: &mut Fx,
    ) {
        self.0.push_back(request);
        let msg = ClientMsg::Invite {
            days: days.clamp(*INVITE_DAYS.start(), *INVITE_DAYS.end()),
            admin,
        };
        fx.send(key, msg);
    }

    /// The oldest request still waiting, which the answer that came is for.
    pub(super) fn answered(&mut self) -> Option<u64> {
        self.0.pop_front()
    }
}

/// What an admin change asks of the server.
pub(super) enum Change {
    Send(ClientMsg),
    /// The server's icon, or with a channel that channel's, made first.
    Icon(Option<ChannelId>, Option<Vec<u8>>),
    /// The server would close the link for it, or the room lacks what it
    /// names.
    Drop,
}

pub(super) fn change(change: AdminChange, room: Option<&RoomState>) -> Change {
    let relay = room.map(|r| relay_bitrates(r.relay_ceiling));
    let known = |c| room.is_some_and(|r| r.channel(c).is_some());
    let msg = match change {
        AdminChange::SetAdmin { user, admin } => ClientMsg::SetAdmin { id: user, admin },
        AdminChange::Remove(user) => ClientMsg::Remove(user),
        AdminChange::Silence { user, silenced } => ClientMsg::Silence { id: user, silenced },
        AdminChange::Kick(user) => ClientMsg::Kick(user),
        // A server closes the link for a bad name.
        AdminChange::ServerName(name) if !valid_name(&name) => return Change::Drop,
        AdminChange::ServerName(name) => ClientMsg::SetServerName(name),
        AdminChange::ServerIcon(image) => return Change::Icon(None, image),
        AdminChange::ChannelIcon { channel, .. }
        | AdminChange::ChannelQuality { channel, .. }
        | AdminChange::DeleteChannel(channel)
        | AdminChange::RenameChannel { channel, .. }
        | AdminChange::MoveUser { channel, .. }
            if !known(channel) =>
        {
            return Change::Drop;
        }
        AdminChange::PlaceChannel { channel, before }
            if !known(channel) || before.is_some_and(|b| !known(b)) =>
        {
            return Change::Drop;
        }
        // A server closes the link for a bad name.
        AdminChange::CreateChannel(name) | AdminChange::RenameChannel { name, .. }
            if !valid_name(&name) =>
        {
            return Change::Drop;
        }
        AdminChange::CreateChannel(name) => ClientMsg::CreateChannel(name),
        AdminChange::DeleteChannel(channel) => ClientMsg::DeleteChannel(channel),
        AdminChange::RenameChannel { channel, name } => ClientMsg::RenameChannel { channel, name },
        AdminChange::PlaceChannel { channel, before } => {
            ClientMsg::PlaceChannel { channel, before }
        }
        AdminChange::MoveUser { user, channel } => ClientMsg::MoveUser { id: user, channel },
        AdminChange::ChannelIcon { channel, image } => return Change::Icon(Some(channel), image),
        AdminChange::ChannelQuality { channel, quality } => {
            ClientMsg::SetChannelQuality { channel, quality }
        }
        // A server closes the link for a bitrate it does not take.
        AdminChange::RelayBitrate(bitrate) if !relay.is_some_and(|r| r.contains(&bitrate)) => {
            return Change::Drop;
        }
        AdminChange::RelayBitrate(bitrate) => ClientMsg::SetRelayBitrate(bitrate),
        AdminChange::Open(open) => ClientMsg::SetOpen(open),
        AdminChange::Ban { user, ip } => ClientMsg::Ban { id: user, ip },
        AdminChange::Unban(target) => ClientMsg::Unban(target),
    };
    Change::Send(msg)
}
