//! Who may log in and who may run the server: the members, the invites
//! still open, and what every user sees of the server. The hub owns one
//! `Book`, read from the database at the start, so no admission reads the
//! disk; after a change the hub queues a copy of the whole book for it.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

use howl_proto::{
    Ban, BanTarget, ChannelId, CloseReason, Color, Denied, INVITE_DAYS, InviteInfo,
    MAX_ADMIN_INVITES, MAX_BANS, MAX_MEMBERS, MemberInfo, ServerInfo, Token, UserId,
};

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
        let invite = token.filter(|t| self.invites.get(t).is_some_and(|i| i.live(now)));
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

    /// Every member, online or not, which any member may see.
    pub fn list(&self) -> Vec<MemberInfo> {
        (self.members.iter())
            .map(|(id, m)| MemberInfo {
                id: *id,
                name: m.name.clone(),
                admin: m.admin,
                color: m.color,
                seen: m.seen,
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
        }
        self.changed = true;
        Ok(true)
    }

    /// Removes `id` and the invites they made, so none of them brings
    /// them back.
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
        self.changed = true;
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
        let listed = book.list();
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
    fn a_removed_member_needs_a_new_invite_and_their_own_ones_are_gone() {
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
        assert!(book.list().iter().any(|m| m.silenced));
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
}
