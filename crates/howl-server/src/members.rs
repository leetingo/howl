//! Who may log in and who may run the server: the members, the invites
//! still open, the extensions and their links, and what every user sees of
//! the server, its stickers among them. The hub owns one
//! `Book`, read from the database at the start, so no admission reads the
//! disk; after a change the hub queues a copy of the whole book for it.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

use howl_proto::{
    Ban, BanTarget, ChannelId, CloseReason, Color, Command, Denied, EXTENSION_LINK_TIME,
    ExtensionInfo, Hash, INVITE_DAYS, InviteInfo, MAX_ADMIN_INVITES, MAX_BANS, MAX_EXTENSIONS,
    MAX_MEMBERS, MAX_STICKERS, MemberInfo, Scopes, ServerInfo, Sticker, Token, UserId, Wants,
};
use unicode_normalization::UnicodeNormalization;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub admin: bool,
    /// Given on admission, as `Color::assign` picks it, and kept while
    /// they stay a member.
    pub color: Color,
    /// Milliseconds since the Unix epoch.
    pub seen: u64,
    /// An admin muted them for everyone, until an admin lifts it.
    pub silenced: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    /// `None` for an invite the operator asked for.
    pub creator: Option<UserId>,
    /// An admin invite lets one person in as an admin and is gone. Any
    /// other lets in anyone until it expires or is revoked.
    pub admin: bool,
    /// Milliseconds since the Unix epoch; `None` never expires.
    pub expires: Option<u64>,
}

impl Invite {
    pub fn live(&self, now: u64) -> bool {
        self.expires.is_none_or(|at| now < at)
    }
}

/// A program that an extension link brings, under a key that is never a
/// member's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extension {
    /// The name it registered with, or the one an admin last approved.
    pub name: String,
    /// The name its last link brought, when not `name`, until an admin
    /// approves it.
    pub new_name: Option<String>,
    /// The avatar, version and wants of its last link.
    pub avatar: Option<Hash>,
    pub version: String,
    pub wants: Scopes,
    /// Within `decided`.
    pub grant: Scopes,
    /// The scopes it asked for that an admin answered, granted or not.
    pub decided: Scopes,
    pub enabled: bool,
    /// The admin who last set the grant; `None` until one does.
    pub by: Option<UserId>,
    /// When the grant was last set, or the extension registered.
    pub at: u64,
    /// What its last link said it does, and its commands, within
    /// `check_commands`; they need no admin.
    pub about: String,
    pub commands: Vec<Command>,
}

impl Extension {
    /// What its link may see and do: the grant, within what the link asks.
    pub fn scopes(&self) -> Scopes {
        self.grant & self.wants
    }

    /// Whether it declares the command `name`.
    pub fn declares(&self, name: &str) -> bool {
        self.commands.iter().any(|c| c.name == name)
    }
}

/// An admin's decision on an extension, and what they saw it ask for.
pub struct Decision<'a> {
    pub scopes: Scopes,
    pub enabled: bool,
    pub wants: Scopes,
    pub name: &'a str,
    /// The scopes the admin's app shows, as `Scopes::shown_at` its
    /// revision: the others keep their grant and decision.
    pub shown: Scopes,
}

/// `name` as a reader may take it: compatibility forms, such as full-width
/// letters, folded to their plain ones, and case folded.
fn fold(name: &str) -> String {
    name.nfkc().flat_map(char::to_lowercase).collect()
}

/// Whether the folded `name` holds `#` and four hex digits, as the suffix
/// a client shows to tell people of one name apart.
fn suffix_like(folded: &str) -> bool {
    let hex = |rest: &str| rest.chars().take(4).filter(char::is_ascii_hexdigit).count() == 4;
    folded
        .match_indices('#')
        .any(|(at, _)| hex(&folded[at + 1..]))
}

/// A link that registers one extension and is then used up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionLink {
    /// `None` for one the operator asked for.
    pub creator: Option<UserId>,
    /// Milliseconds since the Unix epoch.
    pub expires: u64,
}

#[derive(Clone)]
pub struct Book {
    /// Its `relay_bitrate` is what the relay holds lanes to now: the one
    /// `relay_asked` within what the operator lets the relay take.
    pub info: ServerInfo,
    /// The relay bitrate an admin set, which the database keeps, so an
    /// operator's lower ceiling for a while does not change it.
    relay_asked: u32,
    pub members: HashMap<UserId, Member>,
    pub invites: HashMap<Token, Invite>,
    pub bans: HashMap<BanTarget, Ban>,
    pub extensions: HashMap<UserId, Extension>,
    pub extension_links: HashMap<Token, ExtensionLink>,
    /// The server's set, in the order added; at most `MAX_STICKERS`, each
    /// once.
    pub stickers: Vec<Sticker>,
    /// The last channel id given, which no channel gets again.
    pub last_channel: ChannelId,
    /// Changed since the last `take_changed`.
    changed: bool,
}

impl Default for Book {
    fn default() -> Self {
        Self::new(ServerInfo::default(), HashMap::new(), HashMap::new())
    }
}

impl Book {
    pub fn new(
        info: ServerInfo,
        members: HashMap<UserId, Member>,
        invites: HashMap<Token, Invite>,
    ) -> Self {
        let ids = info.channels.iter().map(|c| c.id);
        Self {
            relay_asked: info.relay_bitrate,
            last_channel: ids.max().unwrap_or(ChannelId(0)),
            info,
            members,
            invites,
            bans: HashMap::new(),
            extensions: HashMap::new(),
            extension_links: HashMap::new(),
            stickers: Vec::new(),
            changed: false,
        }
    }

    pub fn relay_asked(&self) -> u32 {
        self.relay_asked
    }

    /// Holds the relay bitrate to `ceiling`, the most one relayed lane may
    /// take, as the relay asked for allows.
    pub fn set_relay_ceiling(&mut self, ceiling: u32) {
        self.info.relay_ceiling = ceiling;
        let allowed = self.info.relay_bitrates();
        self.info.relay_bitrate = if allowed.is_empty() {
            self.relay_asked
        } else {
            self.relay_asked.clamp(*allowed.start(), *allowed.end())
        };
    }

    /// An admin's relay bitrate, within the ceiling: `Ok(false)` when the
    /// info stays as it was.
    pub fn set_relay_bitrate(&mut self, by: UserId, bitrate: u32) -> Result<bool, Denied> {
        self.require_admin(by)?;
        if self.relay_asked != bitrate {
            self.relay_asked = bitrate;
            self.changed = true;
        }
        let mut info = self.info.clone();
        info.relay_bitrate = bitrate;
        self.set_info(by, info)
    }

    pub fn require_admin(&self, id: UserId) -> Result<(), Denied> {
        self.is_admin(id).then_some(()).ok_or(Denied::NotAdmin)
    }

    /// Adds a sticker after the others: `Ok(false)` when the set holds it.
    pub fn add_sticker(&mut self, by: UserId, sticker: Sticker) -> Result<bool, Denied> {
        self.require_admin(by)?;
        if self.stickers.iter().any(|s| s.hash == sticker.hash) {
            return Ok(false);
        }
        if self.stickers.len() >= MAX_STICKERS {
            return Err(Denied::TooManyStickers);
        }
        self.stickers.push(sticker);
        self.changed = true;
        Ok(true)
    }

    /// Takes a sticker out of the set: `Ok(false)` when it holds no such one.
    pub fn remove_sticker(&mut self, by: UserId, hash: Hash) -> Result<bool, Denied> {
        self.require_admin(by)?;
        let before = self.stickers.len();
        self.stickers.retain(|s| s.hash != hash);
        let changed = self.stickers.len() < before;
        self.changed |= changed;
        Ok(changed)
    }

    /// Whether the book changed since the last call, and so must be kept.
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    pub fn is_admin(&self, id: UserId) -> bool {
        self.members.get(&id).is_some_and(|m| m.admin)
    }

    /// How many members are admins.
    pub fn admins(&self) -> u16 {
        let admins = self.members.values().filter(|m| m.admin).count();
        u16::try_from(admins).unwrap_or(u16::MAX)
    }

    /// Lets `id` in as `name` from `ip`, or says why not. A ban of the
    /// identity or of the address comes first. Admission comes before
    /// capacity so uninvited users do not learn capacity and an admin
    /// invite is only spent on a successful login. A member's invite counts
    /// as `redeem` says. An open server lets in anyone not banned, invite or
    /// not, while it has room: no member ever goes to make room.
    pub fn admit(
        &mut self,
        id: UserId,
        ip: IpAddr,
        name: &str,
        token: Option<Token>,
        now: u64,
        online_full: bool,
    ) -> Result<(), CloseReason> {
        let banned = [BanTarget::User(id), BanTarget::ip(ip)];
        if banned.iter().any(|t| self.bans.contains_key(t)) {
            return Err(CloseReason::Banned);
        }
        if self.extensions.contains_key(&id) {
            return Err(CloseReason::NotMember);
        }
        let invite = token.filter(|t| self.open(*t, now));
        let known = self.members.contains_key(&id);
        if !known && invite.is_none() && !self.info.open {
            return Err(match token {
                Some(_) => CloseReason::BadInvite,
                None => CloseReason::NotMember,
            });
        }
        if online_full || (!known && self.members.len() >= MAX_MEMBERS) {
            return Err(CloseReason::Full);
        }
        match invite {
            Some(token) if known => {
                self.redeem(id, token, now);
            }
            _ if known => {}
            invite => {
                let admin = invite.is_some_and(|token| self.spend(token));
                let taken = self.members.values().map(|m| m.color);
                let member = Member {
                    name: String::new(),
                    admin,
                    color: Color::assign(&id, taken),
                    seen: now,
                    silenced: false,
                };
                self.members.insert(id, member);
            }
        }
        let member = self.members.get_mut(&id).unwrap();
        member.name = name.to_owned();
        member.seen = now;
        self.changed = true;
        Ok(())
    }

    /// Whether the book holds the invite `token`, not expired.
    pub fn open(&self, token: Token, now: u64) -> bool {
        self.invites.get(&token).is_some_and(|i| i.live(now))
    }

    /// A member's invite: an admin invite still open is spent and makes
    /// them an admin, even one already; any other changes nothing. Whether
    /// they became an admin.
    pub fn redeem(&mut self, id: UserId, token: Token, now: u64) -> bool {
        let admin_invite = self
            .invites
            .get(&token)
            .is_some_and(|i| i.admin && i.live(now));
        if !admin_invite || !self.members.contains_key(&id) {
            return false;
        }
        self.spend(token);
        let member = self.members.get_mut(&id).unwrap();
        let promoted = !member.admin;
        member.admin = true;
        promoted
    }

    /// A session of `id` ended at `now`.
    pub fn saw(&mut self, id: UserId, now: u64) {
        if let Some(m) = self.members.get_mut(&id) {
            m.seen = now;
            self.changed = true;
        }
    }

    /// A session of `id` took a new name.
    pub fn rename(&mut self, id: UserId, name: &str) {
        if let Some(m) = self.members.get_mut(&id) {
            m.name = name.to_owned();
            self.changed = true;
        }
    }

    /// The members `by` may see: an admin every one, and anyone else those
    /// `online`, whose `seen` it leaves out.
    pub fn list(&self, by: UserId, online: impl Fn(UserId) -> bool) -> Vec<MemberInfo> {
        let admin = self.is_admin(by);
        (self.members.iter())
            .filter(|(id, _)| admin || online(**id))
            .map(|(id, m)| MemberInfo {
                id: *id,
                name: m.name.clone(),
                admin: m.admin,
                color: m.color,
                seen: if admin { m.seen } else { 0 },
                silenced: m.silenced,
            })
            .collect()
    }

    pub fn is_silenced(&self, id: UserId) -> bool {
        self.members.get(&id).is_some_and(|m| m.silenced)
    }

    /// Whether an admin `by` mutes `id` for everyone from now; `Ok(false)`
    /// when that is no change.
    pub fn silence(&mut self, by: UserId, id: UserId, silenced: bool) -> Result<bool, Denied> {
        self.check(by, id, false)?;
        let m = self.members.get_mut(&id).unwrap();
        if m.silenced == silenced {
            return Ok(false);
        }
        m.silenced = silenced;
        self.changed = true;
        Ok(true)
    }

    /// The invite `by` asks for, open for `days` days at least, with the
    /// time it expires. A member invite is the one `by` holds, open now
    /// until the later of its old and new expiry, or a new one. An admin
    /// invite is a new one each time. The caller has checked the bounds of
    /// `days`.
    pub fn invite(
        &mut self,
        by: UserId,
        days: u8,
        admin: bool,
        now: u64,
    ) -> Result<(Token, u64), Denied> {
        debug_assert!(INVITE_DAYS.contains(&days));
        if admin && !self.is_admin(by) {
            return Err(Denied::NotAdmin);
        }
        self.invites.retain(|_, i| i.live(now));
        let expires = now + u64::from(days) * DAY_MS;
        if !admin {
            // A database from before one link per member may hold several.
            let held = (self.invites.iter_mut())
                .filter(|(_, i)| i.creator == Some(by) && !i.admin)
                .max_by_key(|(_, i)| i.expires);
            if let Some((token, invite)) = held {
                let expires = invite.expires.map_or(expires, |old| old.max(expires));
                self.changed |= invite.expires != Some(expires);
                invite.expires = Some(expires);
                return Ok((*token, expires));
            }
        } else {
            // One place stays for the operator's admin invite, the way back
            // in once every admin lost their key.
            let made = self
                .invites
                .values()
                .filter(|i| i.admin && i.creator.is_some());
            if made.count() >= MAX_ADMIN_INVITES - 1 {
                return Err(Denied::TooManyInvites);
            }
        }
        let invite = Invite {
            creator: Some(by),
            admin,
            expires: Some(expires),
        };
        Ok((self.add_invite(invite), expires))
    }

    /// The invites still open at `now` that `by` sees, at most `max`:
    /// their own, and to an admin every one. Their own come first, then
    /// those that expire last.
    pub fn open_invites(&self, by: UserId, now: u64, max: usize) -> Vec<InviteInfo> {
        let admin = self.is_admin(by);
        let mut open: Vec<_> = (self.invites.iter())
            .filter(|(_, i)| i.live(now) && (admin || i.creator == Some(by)))
            .map(|(token, i)| InviteInfo {
                token: *token,
                by: i.creator,
                admin: i.admin,
                expires: i.expires,
            })
            .collect();
        open.sort_by_key(|i| (i.by != Some(by), Reverse(i.expires.unwrap_or(u64::MAX))));
        open.truncate(max);
        open
    }

    /// Ends `token` if `by` sees it, as `open_invites` says; else changes
    /// nothing.
    pub fn revoke(&mut self, by: UserId, token: Token) {
        let Some(invite) = self.invites.get(&token) else {
            return;
        };
        if invite.creator == Some(by) || self.is_admin(by) {
            self.invites.remove(&token);
            self.changed = true;
        }
    }

    /// The invite that makes the first admin, or a new admin after every
    /// admin lost their key. Without `new`, the one still open, or a new
    /// one while the server has no admin; `None` once it has one. A new one
    /// replaces the operator's admin invites not used yet.
    pub fn admin_invite(&mut self, new: bool) -> Option<Token> {
        if !new {
            if self.members.values().any(|m| m.admin) {
                return None;
            }
            let open = (self.invites.iter()).find(|(_, i)| i.admin && i.expires.is_none());
            if let Some((token, _)) = open {
                return Some(*token);
            }
        }
        self.invites.retain(|_, i| i.creator.is_some() || !i.admin);
        let invite = Invite {
            creator: None,
            admin: true,
            expires: None,
        };
        Some(self.add_invite(invite))
    }

    /// A member invite from the operator, which never expires.
    #[cfg(any(test, feature = "test-support"))]
    pub fn member_invite(&mut self) -> Token {
        let invite = Invite {
            creator: None,
            admin: false,
            expires: None,
        };
        self.add_invite(invite)
    }

    /// Whether `id` is an admin from now; `Ok(false)` when that is no
    /// change. Demotion deletes any unused admin invites created by `id`.
    pub fn set_admin(&mut self, by: UserId, id: UserId, admin: bool) -> Result<bool, Denied> {
        self.check(by, id, !admin)?;
        let m = self.members.get_mut(&id).unwrap();
        if m.admin == admin {
            return Ok(false);
        }
        m.admin = admin;
        if !admin {
            self.invites
                .retain(|_, i| !(i.creator == Some(id) && i.admin));
            self.extension_links.retain(|_, l| l.creator != Some(id));
        }
        self.changed = true;
        Ok(true)
    }

    /// Removes `id` and the invites they made, so none of those brings
    /// them back. Any other member invite still open does, the one they
    /// joined with too; a ban keeps them out.
    pub fn remove(&mut self, by: UserId, id: UserId) -> Result<(), Denied> {
        self.check(by, id, true)?;
        self.forget(id);
        Ok(())
    }

    /// Bans the member `id` and, from `ip` on, the links from where they
    /// last came, and removes them as `remove` does. `from` is where the
    /// admin `by` asks from: an admin bans neither themselves nor their own
    /// address.
    pub fn ban(
        &mut self,
        by: UserId,
        id: UserId,
        ip: Option<IpAddr>,
        from: IpAddr,
        now: u64,
    ) -> Result<(), Denied> {
        self.check(by, id, true)?;
        let ip = ip.map(BanTarget::ip);
        if by == id || ip.is_some_and(|ip| ip.covers(from)) {
            return Err(Denied::Yourself);
        }
        let targets: Vec<_> = [BanTarget::User(id)].into_iter().chain(ip).collect();
        let new = targets.iter().filter(|t| !self.bans.contains_key(t));
        if self.bans.len() + new.count() > MAX_BANS {
            return Err(Denied::TooManyBans);
        }
        let name = self.members[&id].name.clone();
        for target in targets {
            let name = name.clone();
            self.bans.insert(
                target,
                Ban {
                    target,
                    name,
                    at: now,
                },
            );
        }
        self.forget(id);
        Ok(())
    }

    /// `Ok(false)` when no such ban was kept.
    pub fn unban(&mut self, by: UserId, target: BanTarget) -> Result<bool, Denied> {
        self.require_admin(by)?;
        let gone = self.bans.remove(&target).is_some();
        self.changed |= gone;
        Ok(gone)
    }

    /// Every ban, for an admin `by`.
    pub fn list_bans(&self, by: UserId) -> Result<Vec<Ban>, Denied> {
        self.require_admin(by)?;
        Ok(self.bans.values().cloned().collect())
    }

    /// The addresses no link may come from.
    pub fn ip_bans(&self) -> HashSet<BanTarget> {
        let ips = self.bans.keys().filter(|t| matches!(t, BanTarget::Ip(_)));
        ips.copied().collect()
    }

    /// The operator's choice, as an admin's `set_info` would make it.
    pub fn set_open(&mut self, open: bool) {
        self.changed |= self.info.open != open;
        self.info.open = open;
    }

    /// `Ok(false)` when the info stays as it was.
    pub fn set_info(&mut self, by: UserId, info: ServerInfo) -> Result<bool, Denied> {
        self.require_admin(by)?;
        if self.info == info {
            return Ok(false);
        }
        self.info = info;
        self.changed = true;
        Ok(true)
    }

    /// Whether `by` may change `id`; when `removes_admin`, the change must
    /// not leave the server without an admin.
    fn check(&self, by: UserId, id: UserId, removes_admin: bool) -> Result<(), Denied> {
        self.require_admin(by)?;
        let target = self.members.get(&id).ok_or(Denied::NotMember)?;
        if removes_admin && target.admin && self.admins() == 1 {
            return Err(Denied::LastAdmin);
        }
        Ok(())
    }

    fn forget(&mut self, id: UserId) {
        self.members.remove(&id);
        self.invites.retain(|_, i| i.creator != Some(id));
        self.extension_links.retain(|_, l| l.creator != Some(id));
        self.changed = true;
    }

    /// Lets in the extension `id` from `ip`, as its link names and wants
    /// it, or says why not. A member's key is never an extension's. A
    /// known extension comes back without a link while enabled, and keeps
    /// its grant whatever it wants now. An unknown key registers with a
    /// link still open, which it uses up, while the server keeps fewer
    /// than `MAX_EXTENSIONS`; it starts with no grant. It takes what
    /// `wants` says it does, which its link bounded, with no admin.
    #[allow(clippy::too_many_arguments)]
    pub fn admit_extension(
        &mut self,
        id: UserId,
        ip: IpAddr,
        name: &str,
        avatar: Option<Hash>,
        link: Option<Token>,
        wants: &Wants,
        now: u64,
        online_full: bool,
    ) -> Result<(), CloseReason> {
        let banned = [BanTarget::User(id), BanTarget::ip(ip)];
        if banned.iter().any(|t| self.bans.contains_key(t)) {
            return Err(CloseReason::Banned);
        }
        if self.members.contains_key(&id) {
            return Err(CloseReason::NotMember);
        }
        let open = link.filter(|t| self.extension_links.get(t).is_some_and(|l| now < l.expires));
        match self.extensions.get(&id) {
            Some(e) if !e.enabled => return Err(CloseReason::Disabled),
            Some(_) => {}
            None if open.is_none() => {
                return Err(match link {
                    Some(_) => CloseReason::BadInvite,
                    None => CloseReason::NotMember,
                });
            }
            None if self.extensions.len() >= MAX_EXTENSIONS => return Err(CloseReason::Full),
            None => {}
        }
        let keeps = self.extensions.get(&id).is_some_and(|e| e.name == name);
        if !keeps && !self.name_free(id, name) {
            return Err(CloseReason::BadName);
        }
        if online_full {
            return Err(CloseReason::Full);
        }
        if !self.extensions.contains_key(&id) {
            self.extension_links.remove(&open.unwrap());
            let extension = Extension {
                name: name.to_owned(),
                new_name: None,
                avatar: None,
                version: String::new(),
                wants: Scopes::NONE,
                grant: Scopes::NONE,
                decided: Scopes::NONE,
                enabled: true,
                by: None,
                at: now,
                about: String::new(),
                commands: Vec::new(),
            };
            self.extensions.insert(id, extension);
            self.changed = true;
        }
        let e = self.extensions.get_mut(&id).unwrap();
        let was = e.clone();
        e.new_name = (e.name != name).then(|| name.to_owned());
        e.avatar = avatar;
        e.version.clone_from(&wants.version);
        e.wants = wants.scopes.known();
        e.about.clone_from(&wants.about);
        e.commands.clone_from(&wants.commands);
        self.changed |= *e != was;
        Ok(())
    }

    /// Whether the extension `id` may take `name`: it folds to no member's
    /// name nor any other extension's, approved or asked for, and looks
    /// like no suffix. So a bot passes for no one, on a client of any
    /// revision, and a mention meant for someone else never names it.
    fn name_free(&self, id: UserId, name: &str) -> bool {
        let folded = fold(name);
        let same = |other: &str| fold(other) == folded;
        let others = self.extensions.iter().filter(|(e, _)| **e != id);
        !suffix_like(&folded)
            && !self.members.values().any(|m| same(&m.name))
            && !others
                .map(|(_, e)| e)
                .any(|e| same(&e.name) || e.new_name.as_deref().is_some_and(same))
    }

    /// A link that registers one extension, open for
    /// `EXTENSION_LINK_TIME`, with the time it expires. `by` is the admin
    /// who asks, or `None` for the operator. The server keeps at most
    /// `MAX_EXTENSIONS` open.
    pub fn extension_link(&mut self, by: Option<UserId>, now: u64) -> Result<(Token, u64), Denied> {
        if let Some(by) = by {
            self.require_admin(by)?;
        }
        let before = self.extension_links.len();
        self.extension_links.retain(|_, l| now < l.expires);
        self.changed |= self.extension_links.len() != before;
        if self.extension_links.len() >= MAX_EXTENSIONS {
            return Err(Denied::TooManyInvites);
        }
        let expires = now + EXTENSION_LINK_TIME.as_millis() as u64;
        let token = Token::generate();
        let link = ExtensionLink {
            creator: by,
            expires,
        };
        self.extension_links.insert(token, link);
        self.changed = true;
        Ok((token, expires))
    }

    /// An admin grants the extension `id` scopes within what it wants,
    /// and enables or disables it: `Ok(false)` when that is no change.
    ///
    /// A decision that keeps an enabled extension enabled approves what the
    /// admin saw it ask for, within what it asks for now: a scope left out
    /// of the grant asks for nothing until its link wants it anew, and a
    /// scope it asked for since the admin looked asks still. It takes the
    /// name the admin saw if its link still asks for that one.
    ///
    /// Any other decision disables it, enables it again, or turns a switch
    /// while it is disabled. That answers no request but for a scope it
    /// grants. Apps up to 0.1.11 name the new name and every scope asked
    /// for there too, so `enabled` decides and not what the request names.
    pub fn set_extension(
        &mut self,
        by: UserId,
        id: UserId,
        d: Decision,
        now: u64,
    ) -> Result<bool, Denied> {
        self.require_admin(by)?;
        let e = self.extensions.get_mut(&id).ok_or(Denied::NotMember)?;
        let hidden = Scopes::ALL - d.shown;
        let approves = e.enabled && d.enabled;
        let seen = d.wants.known() & e.wants & d.shown;
        let decided = match approves {
            true => seen | (e.decided & hidden),
            false => e.decided | (seen & d.scopes),
        };
        let grant = (d.scopes.known() & decided & d.shown) | (e.grant & hidden);
        let renamed = approves && e.new_name.as_deref() == Some(d.name);
        let approved = e.by.is_some();
        let same = e.grant == grant && e.enabled == d.enabled && e.decided == decided;
        if same && approved && !renamed {
            return Ok(false);
        }
        if renamed {
            e.name = e.new_name.take().unwrap();
        }
        e.grant = grant;
        e.decided = decided;
        e.enabled = d.enabled;
        e.by = Some(by);
        e.at = now;
        self.changed = true;
        Ok(true)
    }

    /// Removes the extension `id` and its grant: its key registers again
    /// only with a new link.
    pub fn remove_extension(&mut self, by: UserId, id: UserId) -> Result<(), Denied> {
        self.require_admin(by)?;
        self.extensions.remove(&id).ok_or(Denied::NotMember)?;
        self.changed = true;
        Ok(())
    }

    /// The operator registers `id` as `name` and grants it `scopes`, as an
    /// admin would approve it, for an extension they run themselves.
    pub fn grant_extension(&mut self, id: UserId, name: &str, scopes: Scopes, now: u64) {
        let scopes = scopes.known();
        let extension = Extension {
            name: name.to_owned(),
            new_name: None,
            avatar: None,
            version: String::new(),
            wants: scopes,
            grant: scopes,
            decided: scopes,
            enabled: true,
            by: None,
            at: now,
            about: String::new(),
            commands: Vec::new(),
        };
        self.extensions.insert(id, extension);
        self.changed = true;
    }

    /// Every extension, which any member may see; `online` says which are.
    pub fn list_extensions(&self, online: impl Fn(UserId) -> bool) -> Vec<ExtensionInfo> {
        (self.extensions.iter())
            .map(|(id, e)| ExtensionInfo {
                id: *id,
                name: e.name.clone(),
                avatar: e.avatar,
                version: e.version.clone(),
                wants: e.wants,
                grant: e.grant,
                decided: e.decided,
                enabled: e.enabled,
                online: online(*id),
                by: e.by,
                at: e.at,
                new_name: e.new_name.clone(),
                about: e.about.clone(),
                commands: e.commands.clone(),
            })
            .collect()
    }

    /// Uses the open invite `token`: an admin invite is gone, any other
    /// stays. Whether it makes admins.
    fn spend(&mut self, token: Token) -> bool {
        let admin = self.invites[&token].admin;
        if admin {
            self.invites.remove(&token);
            self.changed = true;
        }
        admin
    }

    fn add_invite(&mut self, invite: Invite) -> Token {
        let token = Token::generate();
        self.invites.insert(token, invite);
        self.changed = true;
        token
    }
}

#[cfg(test)]
mod tests {
    use howl_proto::MAX_INVITES;

    use super::*;

    const NOW: u64 = 1_000_000;
    const ANN: UserId = UserId([1; 32]);
    const BOB: UserId = UserId([2; 32]);
    const CY: UserId = UserId([3; 32]);
    /// Where Ann, the admin, asks from.
    const IP: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    /// A server with Ann as its admin.
    fn book() -> Book {
        let mut book = Book::default();
        let first = book.admin_invite(false);
        book.admit(ANN, IP, "Ann", first, NOW, false).unwrap();
        book
    }

    fn admit_member(book: &mut Book, id: UserId, name: &str) {
        let (tok, _) = book.invite(ANN, 1, false, NOW).unwrap();
        book.admit(id, IP, name, Some(tok), NOW, false).unwrap();
    }

    /// Members whose keys pick the same color by themselves.
    fn alike(n: u8) -> UserId {
        let mut key = [0u8; 32];
        key[4] = n;
        UserId(key)
    }

    #[test]
    fn a_full_set_takes_no_sticker_until_one_goes() {
        let mut book = book();
        let sticker = |n: usize| Sticker {
            hash: Hash([n as u8; 32]),
            width: 320,
            height: 320,
        };
        for n in 0..MAX_STICKERS {
            assert_eq!(book.add_sticker(ANN, sticker(n)), Ok(true));
        }
        book.take_changed();
        let one_more = sticker(MAX_STICKERS);
        assert_eq!(
            book.add_sticker(ANN, one_more),
            Err(Denied::TooManyStickers)
        );
        assert_eq!(book.add_sticker(ANN, sticker(0)), Ok(false), "held already");
        assert!(!book.take_changed());
        assert_eq!(book.remove_sticker(ANN, sticker(0).hash), Ok(true));
        assert!(book.take_changed());
        assert_eq!(book.add_sticker(ANN, one_more), Ok(true));
        assert_eq!(book.stickers.last(), Some(&one_more));
    }

    #[test]
    fn members_keep_distinct_colors_and_a_removed_one_frees_theirs() {
        let mut book = Book::default();
        let first = book.admin_invite(false);
        book.admit(alike(0), IP, "Ann", first, NOW, false).unwrap();
        for n in 1..Color::COUNT {
            admit_member_by(&mut book, alike(0), alike(n));
        }
        let color = |book: &Book, id| book.members[&id].color;
        let colors: std::collections::HashSet<_> = book.members.values().map(|m| m.color).collect();
        assert_eq!(
            colors.len(),
            usize::from(Color::COUNT),
            "ten members, ten colors"
        );
        assert_eq!(color(&book, alike(0)), Color::of(&alike(0).0), "own pick");

        let bob = color(&book, alike(3));
        book.admit(alike(3), IP, "Bob", None, NOW + 1, false)
            .unwrap();
        book.rename(alike(3), "Bobby");
        assert_eq!(color(&book, alike(3)), bob, "a member keeps theirs");
        book.remove(alike(0), alike(3)).unwrap();
        admit_member_by(&mut book, alike(0), alike(30));
        assert_eq!(color(&book, alike(30)), bob, "the freed one");
        admit_member_by(&mut book, alike(0), alike(3));
        assert_eq!(
            color(&book, alike(3)),
            Color::of(&alike(3).0),
            "back: a new pick, a tie"
        );
        let listed = book.list(alike(0), |_| false);
        let shown = listed.iter().find(|m| m.id == alike(30)).unwrap();
        assert_eq!(shown.color, bob, "the list shows it");
    }

    fn admit_member_by(book: &mut Book, by: UserId, id: UserId) {
        let (tok, _) = book.invite(by, 1, false, NOW).unwrap();
        book.admit(id, IP, "m", Some(tok), NOW, false).unwrap();
    }

    /// The tokens of the invites `by` sees, sorted.
    fn listed(book: &Book, by: UserId) -> Vec<Token> {
        let open = book.open_invites(by, NOW, MAX_INVITES);
        let mut tokens: Vec<_> = open.iter().map(|i| i.token).collect();
        tokens.sort_by_key(|t| t.0);
        tokens
    }

    /// A member link lets in anyone, as members, until it expires, and
    /// stays open.
    #[test]
    fn a_member_link_lets_in_many_until_it_expires() {
        let mut book = book();
        let (token, expires) = book.invite(ANN, 1, false, NOW).unwrap();
        assert_eq!(expires, NOW + DAY_MS);
        assert_eq!(book.admit(ANN, IP, "Ann", Some(token), NOW, false), Ok(()));
        assert_eq!(book.admit(BOB, IP, "Bob", Some(token), NOW, false), Ok(()));
        assert_eq!(book.admit(CY, IP, "Cy", Some(token), NOW, false), Ok(()));
        assert!(!book.is_admin(BOB) && !book.is_admin(CY));
        assert_eq!(listed(&book, ANN), [token], "still open");

        let dan = UserId([4; 32]);
        assert_eq!(
            book.admit(dan, IP, "Dan", Some(token), expires, false),
            Err(CloseReason::BadInvite),
            "expired"
        );
        assert_eq!(
            book.admit(dan, IP, "Dan", Some(token), expires - 1, false),
            Ok(())
        );
    }

    /// A member holds one link: a copy again gives the same one, open until
    /// the later of its two expiries. Once revoked, a copy gives a new one.
    #[test]
    fn a_member_copies_the_same_link_until_it_is_revoked() {
        let mut book = book();
        admit_member(&mut book, BOB, "Bob");
        let (first, week) = book.invite(BOB, 7, false, NOW).unwrap();
        assert_eq!(week, NOW + 7 * DAY_MS);
        let later = NOW + DAY_MS + 14 * DAY_MS;
        assert_eq!(
            book.invite(BOB, 14, false, NOW + DAY_MS),
            Ok((first, later))
        );
        assert_eq!(
            book.invite(BOB, 1, false, NOW + 2 * DAY_MS),
            Ok((first, later)),
            "a shorter ask cuts none of it"
        );
        let shown = book.open_invites(BOB, NOW, MAX_INVITES);
        assert_eq!(
            shown
                .iter()
                .map(|i| (i.token, i.expires))
                .collect::<Vec<_>>(),
            [(first, Some(later))]
        );
        let (anns, _) = book.invite(ANN, 7, false, NOW).unwrap();
        assert_ne!(anns, first, "each member has their own");

        book.revoke(BOB, first);
        let (second, _) = book.invite(BOB, 7, false, NOW).unwrap();
        assert_ne!(second, first);
        assert_eq!(
            book.admit(CY, IP, "Cy", Some(first), NOW, false),
            Err(CloseReason::BadInvite)
        );
        assert_eq!(book.admit(CY, IP, "Cy", Some(second), NOW, false), Ok(()));
    }

    /// A database from before one link per member may hold several of one
    /// member's links: each stays open, and a copy gives the one that
    /// expires last.
    #[test]
    fn a_member_with_several_old_links_copies_the_one_that_lasts() {
        let mut book = book();
        admit_member(&mut book, BOB, "Bob");
        let old = |days| Invite {
            creator: Some(BOB),
            admin: false,
            expires: Some(NOW + days * DAY_MS),
        };
        book.invites.insert(Token([1; 16]), old(3));
        book.invites.insert(Token([2; 16]), old(5));
        book.invites.insert(Token([3; 16]), old(4));
        assert_eq!(
            book.invite(BOB, 1, false, NOW),
            Ok((Token([2; 16]), NOW + 5 * DAY_MS))
        );
        assert_eq!(book.open_invites(BOB, NOW, MAX_INVITES).len(), 3);
    }

    #[test]
    fn an_admin_invite_is_consumed_even_by_an_existing_admin() {
        let mut book = book();
        admit_member(&mut book, BOB, "Bob");
        let (token, _) = book.invite(ANN, 1, true, NOW).unwrap();
        assert_eq!(book.invite(BOB, 1, true, NOW), Err(Denied::NotAdmin));
        book.admit(BOB, IP, "Bob", Some(token), NOW, false).unwrap();
        assert!(book.is_admin(BOB));
        assert!(!book.invites.contains_key(&token));
        assert_eq!(
            book.admit(CY, IP, "Cy", Some(token), NOW, false),
            Err(CloseReason::BadInvite)
        );
        // An existing admin logging in with an admin invite also consumes it.
        let (extra, _) = book.invite(ANN, 1, true, NOW).unwrap();
        book.admit(BOB, IP, "Bob", Some(extra), NOW, false).unwrap();
        assert!(
            !book.invites.contains_key(&extra),
            "consumed by existing admin"
        );
    }

    #[test]
    fn a_member_redeems_an_admin_invite_in_the_session() {
        let mut book = book();
        admit_member(&mut book, BOB, "Bob");
        let (normal, _) = book.invite(ANN, 1, false, NOW).unwrap();
        assert!(!book.redeem(BOB, normal, NOW));
        assert!(
            book.invites.contains_key(&normal),
            "a member uses none of it"
        );
        let (admin, _) = book.invite(ANN, 1, true, NOW).unwrap();
        assert!(!book.redeem(BOB, admin, NOW + DAY_MS), "expired");
        assert!(!book.open(admin, NOW + DAY_MS));
        assert!(book.open(admin, NOW));
        assert!(book.redeem(BOB, admin, NOW));
        assert!(book.is_admin(BOB));
        assert!(!book.invites.contains_key(&admin));
        let (more, _) = book.invite(ANN, 1, true, NOW).unwrap();
        assert!(!book.redeem(BOB, more, NOW), "already an admin");
        assert!(!book.invites.contains_key(&more), "spent all the same");
        let (other, _) = book.invite(ANN, 1, true, NOW).unwrap();
        assert!(!book.redeem(CY, other, NOW), "not a member");
        assert!(book.invites.contains_key(&other));
    }

    #[test]
    fn demoting_an_admin_deletes_their_unused_admin_invites() {
        let mut book = book();
        admit_member(&mut book, BOB, "Bob");
        book.set_admin(ANN, BOB, true).unwrap();
        let (bob_admin_inv, _) = book.invite(BOB, 1, true, NOW).unwrap();
        let (bob_member_inv, _) = book.invite(BOB, 1, false, NOW).unwrap();
        let (ann_admin_inv, _) = book.invite(ANN, 1, true, NOW).unwrap();

        assert_eq!(book.set_admin(ANN, BOB, false), Ok(true));
        assert!(!book.is_admin(BOB));
        assert!(!book.invites.contains_key(&bob_admin_inv));
        assert!(
            book.invites.contains_key(&bob_member_inv),
            "regular invite kept"
        );
        assert!(
            book.invites.contains_key(&ann_admin_inv),
            "other admin's invite kept"
        );
        // Bob cannot regain admin with the invite he created before demotion.
        book.admit(BOB, IP, "Bob", Some(bob_admin_inv), NOW, false)
            .unwrap();
        assert!(!book.is_admin(BOB));
    }

    #[test]
    fn the_server_never_loses_its_last_admin() {
        let mut book = book();
        admit_member(&mut book, BOB, "Bob");
        assert_eq!(book.set_admin(ANN, ANN, true), Ok(false), "no-op grant");
        assert_eq!(book.set_admin(ANN, ANN, false), Err(Denied::LastAdmin));
        assert_eq!(book.remove(ANN, ANN), Err(Denied::LastAdmin));
        assert_eq!(book.set_admin(BOB, BOB, true), Err(Denied::NotAdmin));
        assert_eq!(book.set_admin(ANN, CY, true), Err(Denied::NotMember));
        assert_eq!(book.set_admin(ANN, BOB, true), Ok(true));
        assert_eq!(book.set_admin(ANN, BOB, true), Ok(false));
        assert_eq!(book.set_admin(ANN, ANN, false), Ok(true));
        assert_eq!(book.remove(BOB, BOB), Err(Denied::LastAdmin));
        assert_eq!(book.set_admin(ANN, BOB, false), Err(Denied::NotAdmin));
    }

    #[test]
    fn a_removed_member_needs_an_open_invite_and_their_own_ones_are_gone() {
        let mut book = book();
        let (token, _) = book.invite(ANN, 1, false, NOW).unwrap();
        book.admit(BOB, IP, "Bob", Some(token), NOW, false).unwrap();
        let (own, _) = book.invite(BOB, 1, false, NOW).unwrap();
        assert_eq!(book.remove(BOB, ANN), Err(Denied::NotAdmin));
        book.remove(ANN, BOB).unwrap();
        assert_eq!(
            book.admit(BOB, IP, "Bob", None, NOW, false),
            Err(CloseReason::NotMember)
        );
        assert_eq!(
            book.admit(BOB, IP, "Bob", Some(own), NOW, false),
            Err(CloseReason::BadInvite)
        );
        assert_eq!(book.remove(ANN, BOB), Err(Denied::NotMember));
        let again = book.admit(BOB, IP, "Bob", Some(token), NOW, false);
        assert_eq!(again, Ok(()), "the link he joined with");
    }

    /// Only an admin mutes a member for everyone or lifts it, and the mute
    /// stays through the member's next login.
    #[test]
    fn an_admin_silences_a_member_until_an_admin_lifts_it() {
        let mut book = book();
        admit_member(&mut book, BOB, "Bob");
        assert_eq!(book.silence(BOB, BOB, false), Err(Denied::NotAdmin));
        assert_eq!(book.silence(ANN, CY, true), Err(Denied::NotMember));
        assert_eq!(book.silence(ANN, BOB, true), Ok(true));
        assert_eq!(book.silence(ANN, BOB, true), Ok(false), "no change");
        book.admit(BOB, IP, "Bob", None, NOW, false).unwrap();
        assert!(book.is_silenced(BOB), "kept through a login");
        assert!(book.list(ANN, |_| false).iter().any(|m| m.silenced));
        assert_eq!(book.silence(ANN, BOB, false), Ok(true));
        assert!(!book.is_silenced(BOB));
    }

    /// A member sees and ends only their own invites, an admin every
    /// one; an ended invite lets no one in.
    #[test]
    fn a_member_lists_and_revokes_their_own_invites_and_an_admin_every_one() {
        let mut book = book();
        let operator = book.member_invite();
        admit_member(&mut book, BOB, "Bob");
        let (ann, _) = book.invite(ANN, 1, false, NOW).unwrap();
        let (bob, _) = book.invite(BOB, 7, false, NOW).unwrap();
        let (expired, _) = book.invite(ANN, 1, true, NOW).unwrap();
        book.invites.get_mut(&expired).unwrap().expires = Some(NOW);
        let sorted = |mut tokens: Vec<Token>| {
            tokens.sort_by_key(|t| t.0);
            tokens
        };
        assert_eq!(listed(&book, BOB), [bob]);
        assert_eq!(
            listed(&book, ANN),
            sorted(vec![operator, ann, bob]),
            "not the expired one"
        );
        let bob_info = book.open_invites(BOB, NOW, MAX_INVITES).remove(0);
        let week = Some(NOW + 7 * DAY_MS);
        assert_eq!(
            (bob_info.by, bob_info.admin, bob_info.expires),
            (Some(BOB), false, week)
        );

        book.revoke(BOB, ann);
        assert!(book.invites.contains_key(&ann), "not Bob's");
        book.take_changed();
        book.revoke(BOB, bob);
        assert!(book.take_changed(), "kept on the disk");
        assert_eq!(
            book.admit(CY, IP, "Cy", Some(bob), NOW, false),
            Err(CloseReason::BadInvite)
        );
        book.revoke(ANN, operator);
        assert_eq!(listed(&book, ANN), [ann]);
        book.take_changed();
        book.revoke(ANN, Token([9; 16]));
        assert!(!book.take_changed(), "no such invite");
    }

    /// Admins' admin invites stop one short of `MAX_ADMIN_INVITES`, by
    /// whoever made them, so the operator's still fits. Members' links
    /// meet no cap, and the full list is `MAX_INVITES` long.
    #[test]
    fn admin_invites_leave_the_operator_a_place_and_member_links_meet_no_cap() {
        let mut book = book();
        admit_member(&mut book, BOB, "Bob");
        book.set_admin(ANN, BOB, true).unwrap();
        let made: Vec<_> = (1..MAX_ADMIN_INVITES)
            .map(|_| book.invite(ANN, 1, true, NOW).unwrap().0)
            .collect();
        for by in [ANN, BOB] {
            assert_eq!(book.invite(by, 1, true, NOW), Err(Denied::TooManyInvites));
        }
        book.admin_invite(true).unwrap();
        let admin_invites = book.invites.values().filter(|i| i.admin);
        assert_eq!(admin_invites.count(), MAX_ADMIN_INVITES);

        book.admit(CY, IP, "Cy", Some(made[0]), NOW, false).unwrap();
        assert!(book.is_admin(CY));
        assert!(!book.invites.contains_key(&made[0]), "used once, gone");
        assert!(book.invite(CY, 1, true, NOW).is_ok(), "its place is free");
        assert!(
            book.invite(ANN, 1, true, NOW + DAY_MS).is_ok(),
            "expired ones too"
        );

        let mut book = self::book();
        for n in 1..MAX_MEMBERS {
            let mut key = [5u8; 32];
            key[..8].copy_from_slice(&(n as u64).to_le_bytes());
            admit_member(&mut book, UserId(key), "m");
            book.invite(UserId(key), 1, false, NOW).unwrap();
        }
        for _ in 1..MAX_ADMIN_INVITES {
            book.invite(ANN, 1, true, NOW).unwrap();
        }
        book.admin_invite(true).unwrap();
        assert_eq!(book.open_invites(ANN, NOW, usize::MAX).len(), MAX_INVITES);
    }

    #[test]
    fn a_new_identity_beyond_the_member_cap_is_refused_and_keeps_the_invite() {
        let mut book = book();
        for n in 1..MAX_MEMBERS {
            let mut key = [0u8; 32];
            key[..8].copy_from_slice(&(n as u64).to_le_bytes());
            admit_member(&mut book, UserId(key), "m");
        }
        assert_eq!(
            book.admit(BOB, IP, "Bob", None, NOW, false),
            Err(CloseReason::NotMember),
            "uninvited stranger does not learn the member cap"
        );
        assert_eq!(
            book.admit(BOB, IP, "Bob", Some(Token([9; 16])), NOW, false),
            Err(CloseReason::BadInvite)
        );
        let (token, _) = book.invite(ANN, 1, false, NOW).unwrap();
        assert_eq!(
            book.admit(BOB, IP, "Bob", Some(token), NOW, false),
            Err(CloseReason::Full)
        );
        assert!(book.invites.contains_key(&token));
        assert_eq!(
            book.admit(ANN, IP, "Ann", None, NOW, false),
            Ok(()),
            "a member"
        );
    }

    #[test]
    fn an_open_server_lets_in_anyone_not_banned_as_a_member() {
        let mut book = book();
        assert_eq!(
            book.admit(BOB, IP, "Bob", None, NOW, false),
            Err(CloseReason::NotMember),
            "closed"
        );
        book.info.open = true;
        book.admit(BOB, IP, "Bob", None, NOW, false).unwrap();
        assert!(book.members.contains_key(&BOB) && !book.is_admin(BOB));
        let expired = Some(Token([9; 16]));
        book.admit(CY, IP, "Cy", expired, NOW, false).unwrap();
        book.ban(ANN, CY, None, IP, NOW).unwrap();
        assert_eq!(
            book.admit(CY, IP, "Cy", None, NOW, false),
            Err(CloseReason::Banned)
        );
    }

    /// A full open server refuses a new identity and keeps every member:
    /// none goes to make room. A banned identity or address hears so
    /// first.
    #[test]
    fn a_full_open_server_refuses_a_new_identity_and_keeps_its_members() {
        let mut book = book();
        book.info.open = true;
        let key = |n: usize| {
            let mut key = [9u8; 32];
            key[..8].copy_from_slice(&(n as u64).to_le_bytes());
            UserId(key)
        };
        for n in 1..MAX_MEMBERS {
            book.admit(key(n), IP, "m", None, NOW + n as u64, false)
                .unwrap();
        }
        let far: IpAddr = [203, 0, 113, 7].into();
        for target in [BanTarget::User(CY), BanTarget::ip(far)] {
            let name = String::new();
            book.bans.insert(
                target,
                Ban {
                    target,
                    name,
                    at: 0,
                },
            );
        }
        book.take_changed();
        let members = book.members.clone();
        let admit = |book: &mut Book, id, ip| book.admit(id, ip, "x", None, NOW, false);
        assert_eq!(admit(&mut book, BOB, IP), Err(CloseReason::Full));
        assert_eq!(admit(&mut book, CY, IP), Err(CloseReason::Banned));
        assert_eq!(admit(&mut book, BOB, far), Err(CloseReason::Banned));
        assert_eq!(admit(&mut book, key(1), far), Err(CloseReason::Banned));
        assert_eq!(book.members, members);
        assert!(!book.take_changed(), "nothing to keep");
        assert_eq!(admit(&mut book, key(1), IP), Ok(()), "a member comes back");
    }

    #[test]
    fn a_ban_stops_the_identity_and_the_address_until_unbanned() {
        let mut book = book();
        admit_member(&mut book, BOB, "Bob");
        admit_member(&mut book, CY, "Cy");
        let bob_ip: IpAddr = [203, 0, 113, 7].into();
        assert_eq!(
            book.ban(BOB, CY, None, IP, NOW),
            Err(Denied::NotAdmin),
            "a member"
        );
        assert_eq!(book.ban(ANN, ANN, None, IP, NOW), Err(Denied::LastAdmin));
        book.set_admin(ANN, BOB, true).unwrap();
        assert_eq!(book.ban(ANN, ANN, None, IP, NOW), Err(Denied::Yourself));
        book.set_admin(ANN, BOB, false).unwrap();
        assert_eq!(
            book.ban(ANN, BOB, Some(IP), IP, NOW),
            Err(Denied::Yourself),
            "the admin's own address"
        );
        let (own, _) = book.invite(BOB, 1, false, NOW).unwrap();
        book.ban(ANN, BOB, Some(bob_ip), IP, NOW).unwrap();
        assert!(!book.members.contains_key(&BOB));
        assert!(!book.invites.contains_key(&own), "their invites go");
        assert_eq!(book.ip_bans(), HashSet::from([BanTarget::ip(bob_ip)]));
        let mut listed = book.list_bans(ANN).unwrap();
        listed.sort_by_key(|b| matches!(b.target, BanTarget::Ip(_)));
        let ban = |target| Ban {
            target,
            name: "Bob".into(),
            at: NOW,
        };
        assert_eq!(
            listed,
            [ban(BanTarget::User(BOB)), ban(BanTarget::ip(bob_ip))]
        );
        assert_eq!(book.list_bans(CY), Err(Denied::NotAdmin));
        let (token, _) = book.invite(ANN, 1, false, NOW).unwrap();
        assert_eq!(
            book.admit(BOB, IP, "Bob", Some(token), NOW, false),
            Err(CloseReason::Banned),
            "an invite does not help"
        );
        assert_eq!(book.unban(CY, BanTarget::User(BOB)), Err(Denied::NotAdmin));
        assert_eq!(book.unban(ANN, BanTarget::User(BOB)), Ok(true));
        assert_eq!(book.unban(ANN, BanTarget::User(BOB)), Ok(false));
        assert_eq!(
            book.admit(BOB, bob_ip, "Bob", Some(token), NOW, false),
            Err(CloseReason::Banned),
            "nor from the banned address"
        );
        book.admit(BOB, IP, "Bob", Some(token), NOW, false).unwrap();
        assert_eq!(book.ip_bans().len(), 1, "the address stays banned");
    }

    #[test]
    fn bans_stop_at_their_cap() {
        let mut book = book();
        for n in 0..MAX_BANS {
            let mut key = [7u8; 32];
            key[..8].copy_from_slice(&(n as u64).to_le_bytes());
            let target = BanTarget::User(UserId(key));
            let name = String::new();
            book.bans.insert(
                target,
                Ban {
                    target,
                    name,
                    at: 0,
                },
            );
        }
        admit_member(&mut book, BOB, "Bob");
        assert_eq!(book.ban(ANN, BOB, None, IP, NOW), Err(Denied::TooManyBans));
        assert!(book.members.contains_key(&BOB));
    }

    #[test]
    fn the_admin_invite_is_shown_until_used_and_a_new_one_replaces_old_operator_invites() {
        let mut book = Book::default();
        let first = book.admin_invite(false).unwrap();
        assert_eq!(book.admin_invite(false), Some(first), "the same until used");
        // Generating a new operator invite replaces the unused operator invite.
        let replaced = book.admin_invite(true).unwrap();
        assert_ne!(replaced, first);
        assert!(!book.invites.contains_key(&first));
        assert_eq!(book.invites.len(), 1);
        book.admit(ANN, IP, "Ann", Some(replaced), NOW, false)
            .unwrap();
        assert_eq!(book.admin_invite(false), None);
        // Repeated --admin-invite restarts keep at most one unused operator
        // admin invite, and the operator's member invites.
        let member = book.member_invite();
        let rec1 = book.admin_invite(true).unwrap();
        let rec2 = book.admin_invite(true).unwrap();
        assert_ne!(rec1, rec2);
        assert!(!book.invites.contains_key(&rec1));
        assert!(book.invites.contains_key(&rec2));
        assert!(book.invites.contains_key(&member));
        let operator = book.invites.values().filter(|i| i.creator.is_none());
        assert_eq!(operator.filter(|i| i.admin).count(), 1);
        book.admit(BOB, IP, "Bob", Some(rec2), NOW, false).unwrap();
        assert!(book.is_admin(BOB));
    }

    const DICE: UserId = UserId([9; 32]);
    const DAY: u64 = EXTENSION_LINK_TIME.as_millis() as u64;

    fn wants(scopes: Scopes) -> Wants {
        Wants {
            api: 1,
            version: "0.1.0".into(),
            scopes,
            about: String::new(),
            commands: Vec::new(),
        }
    }

    /// An admin's decision on what the extension asks for now.
    fn decide(
        book: &mut Book,
        by: UserId,
        id: UserId,
        scopes: Scopes,
        enabled: bool,
        now: u64,
    ) -> Result<bool, Denied> {
        let e = book.extensions.get(&id);
        let wants = e.map_or(Scopes::NONE, |e| e.wants);
        let name = e.map_or(String::new(), |e| {
            e.new_name.clone().unwrap_or(e.name.clone())
        });
        let seen = Decision {
            scopes,
            enabled,
            wants,
            name: &name,
            shown: Scopes::ALL,
        };
        book.set_extension(by, id, seen, now)
    }

    fn named(
        book: &mut Book,
        id: UserId,
        name: &str,
        link: Option<Token>,
    ) -> Result<(), CloseReason> {
        let wants = wants(Scopes::ALL);
        book.admit_extension(id, IP, name, None, link, &wants, NOW, false)
    }

    fn register(
        book: &mut Book,
        id: UserId,
        link: Option<Token>,
        scopes: Scopes,
        now: u64,
    ) -> Result<(), CloseReason> {
        book.admit_extension(id, IP, "Dice", None, link, &wants(scopes), now, false)
    }

    /// An extension link lets one key in, once, for a day; a known
    /// extension comes back without one.
    #[test]
    fn an_extension_link_registers_one_extension_within_a_day() {
        let mut book = book();
        let (link, expires) = book.extension_link(Some(ANN), NOW).unwrap();
        assert_eq!(expires, NOW + DAY);
        let all = Scopes::ALL;
        assert_eq!(
            register(&mut book, DICE, None, all, NOW),
            Err(CloseReason::NotMember)
        );
        let late = register(&mut book, DICE, Some(link), all, NOW + DAY);
        assert_eq!(late, Err(CloseReason::BadInvite), "expired");
        register(&mut book, DICE, Some(link), all, NOW + DAY - 1).unwrap();
        let e = &book.extensions[&DICE];
        assert_eq!((e.grant, e.enabled, e.by), (Scopes::NONE, true, None));
        let again = register(&mut book, UserId([8; 32]), Some(link), all, NOW);
        assert_eq!(again, Err(CloseReason::BadInvite), "used up");
        register(&mut book, DICE, None, all, NOW).unwrap();
        assert_eq!(book.extension_link(Some(BOB), NOW), Err(Denied::NotAdmin));
    }

    /// A member's key is never an extension's, nor an extension's a
    /// member's.
    #[test]
    fn members_and_extensions_never_share_a_key() {
        let mut book = book();
        let (link, _) = book.extension_link(None, NOW).unwrap();
        let as_ann = register(&mut book, ANN, Some(link), Scopes::ALL, NOW);
        assert_eq!(as_ann, Err(CloseReason::NotMember));
        register(&mut book, DICE, Some(link), Scopes::ALL, NOW).unwrap();
        let (invite, _) = book.invite(ANN, 1, false, NOW).unwrap();
        let as_member = book.admit(DICE, IP, "Dice", Some(invite), NOW, false);
        assert_eq!(as_member, Err(CloseReason::NotMember));
        book.set_open(true);
        let open = book.admit(DICE, IP, "Dice", None, NOW, false);
        assert_eq!(open, Err(CloseReason::NotMember), "an open server too");
    }

    /// The grant never passes what the extension wants. Wider wants keep
    /// the old grant; narrower ones narrow what its link gets.
    #[test]
    fn the_grant_stays_within_what_the_extension_wants() {
        let mut book = book();
        let (link, _) = book.extension_link(Some(ANN), NOW).unwrap();
        let few = Scopes::PRESENCE | Scopes::CHAT_MENTIONS;
        register(&mut book, DICE, Some(link), few, NOW).unwrap();
        assert!(decide(&mut book, ANN, DICE, Scopes::ALL, true, NOW + 1).unwrap());
        let e = &book.extensions[&DICE];
        assert_eq!((e.grant, e.by, e.at), (few, Some(ANN), NOW + 1));
        assert!(
            !decide(&mut book, ANN, DICE, few, true, NOW + 2).unwrap(),
            "no change"
        );

        register(&mut book, DICE, None, Scopes::ALL, NOW).unwrap();
        let e = &book.extensions[&DICE];
        assert_eq!(
            (e.grant, e.wants, e.scopes()),
            (few, Scopes::ALL, few),
            "asks for more"
        );
        register(&mut book, DICE, None, Scopes::PRESENCE, NOW).unwrap();
        let e = &book.extensions[&DICE];
        assert_eq!(
            (e.grant, e.scopes()),
            (few, Scopes::PRESENCE),
            "asks for less"
        );
        register(&mut book, DICE, None, Scopes(u32::MAX), NOW).unwrap();
        assert_eq!(book.extensions[&DICE].wants, Scopes::ALL, "only known bits");
        assert_eq!(
            decide(&mut book, BOB, DICE, few, true, NOW),
            Err(Denied::NotAdmin)
        );
        assert_eq!(
            decide(&mut book, ANN, BOB, few, true, NOW),
            Err(Denied::NotMember),
            "not an extension"
        );
    }

    /// The book keeps what the extension wanted when an admin last set
    /// its grant: a narrower grant asks for nothing, and only a link that
    /// wants more than that asks again, until an admin decides once more.
    #[test]
    fn an_admin_decides_on_what_the_extension_wanted_then() {
        let mut book = book();
        let (link, _) = book.extension_link(Some(ANN), NOW).unwrap();
        let few = Scopes::PRESENCE | Scopes::CHAT_MENTIONS;
        register(&mut book, DICE, Some(link), few, NOW).unwrap();
        assert_eq!(book.extensions[&DICE].decided, Scopes::NONE);
        decide(&mut book, ANN, DICE, Scopes::PRESENCE, true, NOW).unwrap();
        let e = &book.extensions[&DICE];
        assert_eq!((e.grant, e.decided), (Scopes::PRESENCE, few), "narrowed");

        register(&mut book, DICE, None, few, NOW).unwrap();
        assert_eq!(book.extensions[&DICE].decided, few, "the same wants");
        register(&mut book, DICE, None, Scopes::ALL, NOW).unwrap();
        let e = &book.extensions[&DICE];
        assert_eq!((e.wants, e.decided), (Scopes::ALL, few), "wants more");
        let listed = book.list_extensions(|_| false);
        assert_eq!((listed[0].wants, listed[0].decided), (Scopes::ALL, few));

        // Keeping the grant as it is still decides on the new wants.
        let kept = decide(&mut book, ANN, DICE, Scopes::PRESENCE, true, NOW + 1);
        assert_eq!(kept, Ok(true));
        let e = &book.extensions[&DICE];
        assert_eq!((e.grant, e.decided), (Scopes::PRESENCE, Scopes::ALL));
        let again = decide(&mut book, ANN, DICE, Scopes::PRESENCE, true, NOW + 2);
        assert_eq!(again, Ok(false), "nothing left to decide");
    }

    /// A disabled extension is refused; a removed one needs a new link.
    #[test]
    fn a_disabled_extension_is_refused_and_a_removed_one_needs_a_new_link() {
        let mut book = book();
        let (link, _) = book.extension_link(Some(ANN), NOW).unwrap();
        register(&mut book, DICE, Some(link), Scopes::ALL, NOW).unwrap();
        decide(&mut book, ANN, DICE, Scopes::ALL, false, NOW).unwrap();
        let disabled = register(&mut book, DICE, None, Scopes::ALL, NOW);
        assert_eq!(disabled, Err(CloseReason::Disabled));
        book.remove_extension(ANN, DICE).unwrap();
        let removed = register(&mut book, DICE, None, Scopes::ALL, NOW);
        assert_eq!(removed, Err(CloseReason::NotMember));
        let (link, _) = book.extension_link(Some(ANN), NOW).unwrap();
        register(&mut book, DICE, Some(link), Scopes::ALL, NOW).unwrap();
        assert_eq!(book.extensions[&DICE].grant, Scopes::NONE, "starts over");
    }

    /// The server keeps `MAX_EXTENSIONS` extensions, and as many links.
    #[test]
    fn the_server_keeps_at_most_max_extensions() {
        let mut book = book();
        for n in 0..MAX_EXTENSIONS as u8 {
            let (link, _) = book.extension_link(Some(ANN), NOW).unwrap();
            let name = format!("Dice {n}");
            named(&mut book, UserId([100 + n; 32]), &name, Some(link)).unwrap();
        }
        let (link, _) = book.extension_link(Some(ANN), NOW).unwrap();
        let full = register(&mut book, DICE, Some(link), Scopes::ALL, NOW);
        assert_eq!(full, Err(CloseReason::Full));
        for _ in 1..MAX_EXTENSIONS {
            book.extension_link(Some(ANN), NOW).unwrap();
        }
        assert_eq!(
            book.extension_link(Some(ANN), NOW),
            Err(Denied::TooManyInvites)
        );
        book.extension_link(Some(ANN), NOW + DAY).unwrap();
    }

    /// An extension's name tells it from every member and every other
    /// extension, however its case or width differs, and holds nothing a
    /// client adds to tell people of one name apart.
    #[test]
    fn an_extension_takes_no_name_a_reader_could_mistake() {
        let mut book = book();
        admit_member(&mut book, BOB, "Bob");
        let link = |book: &mut Book| Some(book.extension_link(Some(ANN), NOW).unwrap().0);
        for taken in ["Ann", "bob", "ＢＯＢ", "Dice#3f2a", "D＃３Ｆ２Ａ", "#cafe"] {
            let l = link(&mut book);
            assert_eq!(
                named(&mut book, DICE, taken, l),
                Err(CloseReason::BadName),
                "{taken}"
            );
        }
        let l = link(&mut book);
        named(&mut book, DICE, "Dice", l).unwrap();
        let l = link(&mut book);
        let twin = named(&mut book, UserId([8; 32]), "DICE", l);
        assert_eq!(twin, Err(CloseReason::BadName), "another extension's");
        assert_eq!(
            named(&mut book, DICE, "Bob", None),
            Err(CloseReason::BadName)
        );
        named(&mut book, DICE, "Dice #1", None).unwrap();
    }

    /// A new name waits for an admin: the extension keeps the name it has,
    /// and takes the new one only when an admin decides on it.
    #[test]
    fn a_new_name_waits_for_an_admin() {
        let mut book = book();
        let (link, _) = book.extension_link(Some(ANN), NOW).unwrap();
        named(&mut book, DICE, "Dice", Some(link)).unwrap();
        named(&mut book, DICE, "Dice 2", None).unwrap();
        let e = &book.extensions[&DICE];
        assert_eq!(
            (e.name.as_str(), e.new_name.as_deref()),
            ("Dice", Some("Dice 2"))
        );
        let listed = &book.list_extensions(|_| false)[0];
        assert_eq!(
            (listed.name.as_str(), listed.new_name.as_deref()),
            ("Dice", Some("Dice 2"))
        );

        // An admin who saw an older name decides on that, and the new one
        // still waits.
        let stale = Decision {
            scopes: Scopes::NONE,
            enabled: true,
            wants: Scopes::ALL,
            name: "Dice",
            shown: Scopes::ALL,
        };
        book.set_extension(ANN, DICE, stale, NOW).unwrap();
        assert_eq!(book.extensions[&DICE].new_name.as_deref(), Some("Dice 2"));
        assert_eq!(
            decide(&mut book, ANN, DICE, Scopes::NONE, true, NOW),
            Ok(true)
        );
        let e = &book.extensions[&DICE];
        assert_eq!((e.name.as_str(), e.new_name.as_deref()), ("Dice 2", None));
        named(&mut book, DICE, "Dice 2", None).unwrap();
        assert_eq!(book.extensions[&DICE].new_name, None, "asks for no change");
    }

    /// Only an approval answers what the extension asks for. An app up to
    /// 0.1.11 names the new name and every new scope as it disables or
    /// enables it too; both still ask after that.
    #[test]
    fn disabling_and_enabling_leave_the_requests_open() {
        let mut book = book();
        let (link, _) = book.extension_link(Some(ANN), NOW).unwrap();
        let few = Scopes::PRESENCE;
        register(&mut book, DICE, Some(link), few, NOW).unwrap();
        decide(&mut book, ANN, DICE, few, true, NOW).unwrap();
        named(&mut book, DICE, "Admin", None).unwrap();
        let asks = |book: &Book| {
            let e = &book.list_extensions(|_| false)[0];
            let new = e.wants - e.decided;
            (e.name.clone(), e.new_name.clone(), e.grant, new)
        };
        let open = (
            "Dice".to_owned(),
            Some("Admin".to_owned()),
            few,
            Scopes::ALL - few,
        );
        assert_eq!(asks(&book), open);
        for enabled in [false, true] {
            assert_eq!(
                decide(&mut book, ANN, DICE, few, enabled, NOW),
                Ok(true),
                "{enabled}"
            );
            assert_eq!(asks(&book), open, "{enabled}");
        }
        // A switch turned while it is disabled answers for its own scope.
        decide(&mut book, ANN, DICE, few, false, NOW).unwrap();
        let more = few | Scopes::CHAT_WRITE;
        decide(&mut book, ANN, DICE, more, false, NOW).unwrap();
        let (name, new_name, grant, new) = asks(&book);
        assert_eq!((name, new_name), (open.0, open.1));
        assert_eq!((grant, new), (more, Scopes::ALL - more));

        decide(&mut book, ANN, DICE, more, true, NOW).unwrap();
        decide(&mut book, ANN, DICE, more, true, NOW).unwrap();
        let approved = ("Admin".to_owned(), None, more, Scopes::NONE);
        assert_eq!(asks(&book), approved, "批准 answers all");
    }

    /// An admin decides on the wants they saw: a scope the extension asked
    /// for since asks anew, and is not granted.
    #[test]
    fn an_admin_decides_on_the_wants_they_saw() {
        let mut book = book();
        let (link, _) = book.extension_link(Some(ANN), NOW).unwrap();
        let few = Scopes::PRESENCE;
        register(&mut book, DICE, Some(link), Scopes::ALL, NOW).unwrap();
        let seen = Decision {
            scopes: Scopes::ALL,
            enabled: true,
            wants: few,
            name: "Dice",
            shown: Scopes::ALL,
        };
        book.set_extension(ANN, DICE, seen, NOW).unwrap();
        let e = &book.extensions[&DICE];
        assert_eq!((e.grant, e.decided), (few, few));
        let listed = &book.list_extensions(|_| false)[0];
        assert!(!listed.decided.contains(listed.wants), "still asks");
    }

    /// An admin's app of revision 3 shows no switch for `CHAT_COMMANDS`
    /// and hands its bit back as it got it: its approval leaves that
    /// scope as it was, never granted unseen, never taken away unseen.
    #[test]
    fn an_older_app_decides_only_the_scopes_it_shows() {
        let mut book = book();
        let (link, _) = book.extension_link(Some(ANN), NOW).unwrap();
        register(&mut book, DICE, Some(link), Scopes::ALL, NOW).unwrap();
        let old = |scopes| Decision {
            scopes,
            enabled: true,
            wants: Scopes::ALL,
            name: "Dice",
            shown: Scopes::shown_at(3),
        };
        book.set_extension(ANN, DICE, old(Scopes::ALL), NOW)
            .unwrap();
        let e = &book.extensions[&DICE];
        assert!(
            !e.grant.contains(Scopes::CHAT_COMMANDS),
            "not granted unseen"
        );
        assert!(!e.decided.contains(Scopes::CHAT_COMMANDS), "still asks");
        assert!(e.grant.contains(Scopes::CHAT_WRITE), "the shown ones apply");

        decide(&mut book, ANN, DICE, Scopes::ALL, true, NOW).unwrap();
        assert!(book.extensions[&DICE].grant.contains(Scopes::CHAT_COMMANDS));
        book.set_extension(ANN, DICE, old(Scopes::PRESENCE), NOW)
            .unwrap();
        let e = &book.extensions[&DICE];
        assert!(e.grant.contains(Scopes::CHAT_COMMANDS), "not taken unseen");
        assert!(
            !e.grant.contains(Scopes::CHAT_WRITE),
            "the shown ones apply"
        );
    }

    /// An admin's app of revision 4 shows no switch for `PRESENCE_READ`:
    /// its approval neither grants it nor takes it away.
    #[test]
    fn an_app_of_revision_4_leaves_presence_read_as_it_was() {
        let mut book = book();
        let (link, _) = book.extension_link(Some(ANN), NOW).unwrap();
        register(&mut book, DICE, Some(link), Scopes::ALL, NOW).unwrap();
        let old = |scopes| Decision {
            scopes,
            enabled: true,
            wants: Scopes::ALL,
            name: "Dice",
            shown: Scopes::shown_at(4),
        };
        book.set_extension(ANN, DICE, old(Scopes::ALL), NOW)
            .unwrap();
        let e = &book.extensions[&DICE];
        assert!(
            !e.grant.contains(Scopes::PRESENCE_READ),
            "not granted unseen"
        );
        assert!(e.grant.contains(Scopes::CHAT_COMMANDS), "shown at 4");
        decide(&mut book, ANN, DICE, Scopes::ALL, true, NOW).unwrap();
        book.set_extension(ANN, DICE, old(Scopes::PRESENCE), NOW)
            .unwrap();
        let e = &book.extensions[&DICE];
        assert!(e.grant.contains(Scopes::PRESENCE_READ), "not taken unseen");
    }
}
