//! The server's lists the front end asked for, the invites this session
//! asked for, and the admin changes the user asks of the server.

use std::collections::VecDeque;

use howl_proto::{ClientMsg, ExtensionInfo, INVITE_DAYS, User, relay_bitrates, valid_name};

use super::RoomState;
use super::fx::Fx;
use crate::view::{Action, AdminChange, ChannelId, MemberInfo, ServerKey, UserId};

/// The lists of the server's that the front end asked for. Each new
/// session asks for them again, as a list open through a dropped link
/// waits for an answer its first request may have lost.
#[derive(Default)]
pub(super) struct Lists {
    members: bool,
    invites: bool,
    bans: bool,
    extensions: bool,
    /// The server's last member list, with what live events changed of its
    /// members since.
    list: Option<Vec<MemberInfo>>,
    /// The server's extensions as its session last listed them: none
    /// until it does.
    bots: Vec<ExtensionInfo>,
}

impl Lists {
    /// Marks the list `msg` asks for as asked.
    pub(super) fn ask(&mut self, msg: &ClientMsg) {
        match msg {
            ClientMsg::Members => self.members = true,
            ClientMsg::Invites => self.invites = true,
            ClientMsg::Bans => self.bans = true,
            ClientMsg::Extensions => self.extensions = true,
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
    /// admin alone and denies anyone else, with a notice; only a session
    /// that speaks of `extensions` may ask for them, and one that speaks
    /// of `commands` always does, as a message resolves its command by
    /// them. The last session's extensions are gone.
    pub(super) fn asks(&mut self, admin: bool, extensions: bool, commands: bool) -> Vec<ClientMsg> {
        self.bots.clear();
        self.extensions |= commands;
        let asks = [
            (self.members, ClientMsg::Members),
            (self.invites, ClientMsg::Invites),
            (self.bans && admin, ClientMsg::Bans),
            (self.extensions && extensions, ClientMsg::Extensions),
        ];
        (asks.into_iter())
            .filter_map(|(asked, msg)| asked.then_some(msg))
            .collect()
    }

    pub(super) fn bots(&self) -> &[ExtensionInfo] {
        &self.bots
    }

    pub(super) fn set_bots(&mut self, bots: &[ExtensionInfo]) {
        self.bots = bots.to_vec();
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
    /// the server's time. A bot is no member, so it asks for no list. Nor
    /// does anyone but an `admin`: the list they get holds only those
    /// online, whom the room has.
    pub(super) fn joined(&mut self, key: ServerKey, user: &User, admin: bool, fx: &mut Fx) {
        let Some(list) = &mut self.list else { return };
        if user.bot {
            return;
        }
        match list.iter_mut().find(|m| m.id == user.id) {
            Some(m) => {
                m.name.clone_from(&user.name);
                m.admin = user.admin;
                fx.members_changed(key);
            }
            None if admin => fx.send(key, ClientMsg::Members),
            None => {}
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

/// The `ClientMsg::Invite`s, and apart from them the
/// `ClientMsg::ExtensionLink`s, sent on this session and not answered yet,
/// oldest first: the server answers each once, in order, so an answer is
/// the oldest one's, and one with none waiting is ignored.
#[derive(Default)]
pub(super) struct Pending {
    /// Each by the front end's name for it, with its days and whether it
    /// lets an admin in.
    invites: VecDeque<(u64, u8, bool)>,
    /// Each by the front end's name for it.
    links: VecDeque<u64>,
}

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
        self.invites.push_back((request, days, admin));
        let msg = ClientMsg::Invite {
            days: days.clamp(*INVITE_DAYS.start(), *INVITE_DAYS.end()),
            admin,
        };
        fx.send(key, msg);
    }

    /// The oldest invite request still waiting, which the answer that
    /// came is for.
    pub(super) fn answered(&mut self) -> Option<u64> {
        self.invites.pop_front().map(|(request, ..)| request)
    }

    /// Asks the server for a new extension link and keeps the request's
    /// name for its answer.
    pub(super) fn extension_link(&mut self, key: ServerKey, request: u64, fx: &mut Fx) {
        self.links.push_back(request);
        fx.send(key, ClientMsg::ExtensionLink);
    }

    /// The oldest extension link request still waiting, which the answer
    /// that came is for.
    pub(super) fn link_answered(&mut self) -> Option<u64> {
        self.links.pop_front()
    }

    /// The requests not answered, to ask `server` again: their answers may
    /// have gone with the link. One it did answer leaves a link nobody has,
    /// which expires.
    pub(super) fn unanswered(&self, server: ServerKey) -> Vec<Action> {
        let invites = (self.invites.iter()).map(|&(request, days, admin)| Action::CreateInvite {
            server,
            days,
            admin,
            request,
        });
        let links = self.links.iter();
        let links = links.map(|&request| Action::CreateExtensionLink { server, request });
        invites.chain(links).collect()
    }
}

/// What an admin change asks of the server.
#[expect(
    clippy::large_enum_variant,
    reason = "one lives for the moment an admin change takes"
)]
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
    let extensions = room.is_some_and(RoomState::extensions);
    let stickers = room.is_some_and(RoomState::stickers);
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
        // An older session cannot send it, and its link would end.
        AdminChange::SetExtension { .. } | AdminChange::RemoveExtension(_) if !extensions => {
            return Change::Drop;
        }
        AdminChange::SetExtension {
            id,
            scopes,
            enabled,
            wants,
            name,
        } => ClientMsg::SetExtension {
            id,
            scopes,
            enabled,
            wants,
            name,
        },
        AdminChange::RemoveExtension(id) => ClientMsg::RemoveExtension(id),
        AdminChange::RemoveSticker(_) if !stickers => return Change::Drop,
        AdminChange::RemoveSticker(sticker) => ClientMsg::RemoveSticker(sticker),
    };
    Change::Send(msg)
}
