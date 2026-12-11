//! The invite link a person pastes to join a server: where the server
//! listens, its key, the optional invite token, and the optional channel.
//! An address alone also names a server, whose key the first handshake
//! gives.
//!
//! `howl://<host>[:<port>]/<server key base64url 43>?i=<token base64url 22>&c=<channel>`

pub use howl_client::{Invite, InviteInfo};
use howl_client::{MemberInfo, Server, ServerKey, Token, dial_addr, parse_key};

use crate::language::Word;
use crate::strings;

/// The scheme of invite links. Each app claims it from the system, so a
/// link opened outside the app opens the card that adds a server, with
/// the link in its field.
pub const SCHEME: &str = "howl";

/// One row of the list of invite links still open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InviteRow {
    /// What 撤销 ends.
    pub token: Token,
    /// 成员邀请 or 管理员邀请.
    pub kind: Word,
    /// Who made it, unless this user did, and when it expires.
    pub detail: String,
}

impl InviteRow {
    pub fn spoken(&self) -> String {
        strings::spoken(&[self.kind.get(), &self.detail])
    }
}

/// The rows of `invites` on `server` at `now`, the soonest to expire
/// first and those that never do last. A maker this user knows neither
/// online nor in `members` goes unnamed.
pub fn invite_rows(
    invites: &[InviteInfo],
    server: &Server,
    members: Option<&[MemberInfo]>,
    now: u64,
) -> Vec<InviteRow> {
    let room = server.room.as_ref();
    let name = |by| -> Option<String> {
        let online = room.and_then(|r| r.members.iter().find(|m| m.id == by));
        let known = members.and_then(|all| all.iter().find(|m| m.id == by));
        (online.map(|m| m.name.clone())).or(known.map(|m| m.name.clone()))
    };
    let mut sorted: Vec<_> = invites.iter().collect();
    sorted.sort_by_key(|i| i.expires.unwrap_or(u64::MAX));
    (sorted.into_iter())
        .map(|i| {
            let maker = match i.by {
                None => Some(strings::MADE_BY_SERVER.get().to_owned()),
                Some(by) if room.is_some_and(|r| r.me == by) => None,
                Some(by) => name(by),
            };
            let expires = match i.expires {
                Some(at) => strings::expires_in(at.saturating_sub(now)),
                None => strings::NEVER_EXPIRES.get().to_owned(),
            };
            let parts: Vec<_> = maker
                .iter()
                .map(String::as_str)
                .chain([&*expires])
                .collect();
            InviteRow {
                token: i.token,
                kind: if i.admin {
                    strings::ADMIN_INVITE
                } else {
                    strings::MEMBER_INVITE
                },
                detail: parts.join(" · "),
            }
        })
        .collect()
}

/// Why a name, an address or a link the user typed is not usable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldProblem {
    NeedName,
    /// The core would refuse the name.
    BadName,
    NeedAddress,
    BadAddress,
    BadKey,
    BadLink,
    /// A link to another server than the one whose card it is on.
    WrongServerLink,
}

impl FieldProblem {
    /// The line under the field.
    pub fn line(self) -> Word {
        match self {
            FieldProblem::NeedName => strings::NEED_NAME,
            FieldProblem::BadName => strings::REFUSED_BAD_NAME,
            FieldProblem::NeedAddress => strings::NEED_ADDRESS,
            FieldProblem::BadAddress => strings::BAD_ADDRESS,
            FieldProblem::BadKey => strings::BAD_KEY,
            FieldProblem::BadLink => strings::BAD_LINK,
            FieldProblem::WrongServerLink => strings::WRONG_SERVER_LINK,
        }
    }

    /// The line under a form that takes an invite link or an address and
    /// no key, once the user wrote something: a field yet to fill says
    /// nothing, and text that is neither reads as a bad link. `name_typed`
    /// says whether the form's own name field, if it has one, holds a
    /// name.
    pub fn link_form_line(self, name_typed: bool) -> Option<Word> {
        match self {
            FieldProblem::NeedAddress => None,
            FieldProblem::NeedName if !name_typed => None,
            FieldProblem::BadAddress => Some(strings::BAD_LINK),
            problem => Some(problem.line()),
        }
    }
}

/// The server the add form names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Named {
    /// From an invite link, or an address with its key.
    Invite(Invite),
    /// An address alone, `host:port`: the client trusts the key the first
    /// handshake gives.
    Address(String),
}

/// The welcome card's two fields: an invite link in the first, or a
/// server's address there and, if the user has it, its key in the second.
/// An address may leave out the port, which is then `DEFAULT_PORT`. Both
/// ways take only an address `Invite::parse` reads, so every saved
/// server's link reads back.
pub fn from_fields(addr: &str, key: &str) -> Result<Named, FieldProblem> {
    let addr = addr.trim();
    if addr.starts_with("howl://") {
        return (Invite::parse(addr).map(Named::Invite)).ok_or(FieldProblem::BadLink);
    }
    if addr.is_empty() {
        return Err(FieldProblem::NeedAddress);
    }
    let addr = dial_addr(addr).ok_or(FieldProblem::BadAddress)?;
    let key = key.trim();
    if key.is_empty() {
        return Ok(Named::Address(addr));
    }
    Ok(Named::Invite(Invite {
        key: ServerKey(parse_key(key).ok_or(FieldProblem::BadKey)?),
        addr,
        token: None,
        channel: None,
    }))
}

#[cfg(test)]
mod tests {
    use howl_client::Token;

    use super::*;

    const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn sample_link(addr: &str, token: Option<Token>) -> String {
        Invite {
            addr: addr.into(),
            key: ServerKey(parse_key(KEY).unwrap()),
            token,
            channel: None,
        }
        .link()
    }

    /// Unwraps an invite, as from a link or an address with a key.
    fn invite(target: Result<Named, FieldProblem>) -> Invite {
        match target {
            Ok(Named::Invite(invite)) => invite,
            other => panic!("{other:?}"),
        }
    }

    /// Each open invite shows its kind, who made it unless this user did,
    /// and when it expires, the soonest first.
    #[test]
    fn invite_rows_name_the_maker_and_the_expiry_soonest_first() {
        use howl_client::{Status, UserId};

        use crate::fixture;
        use crate::language::{Lang, speak_alone};

        const HOUR: u64 = 60 * 60 * 1000;
        let me = fixture::ME;
        let online = fixture::member(2, 1);
        let room = fixture::room(vec![fixture::member(1, 1), online.clone()]);
        let server = fixture::server(ServerKey([7; 32]), Status::Online, Some(room));
        let offline = UserId([3; 32]);
        let members = [MemberInfo {
            id: offline,
            name: "Cy".into(),
            admin: false,
            color: fixture::color(3),
            seen: 0,
            silenced: false,
        }];
        let info = |n: u8, by, admin, expires| InviteInfo {
            token: Token([n; 16]),
            by,
            admin,
            expires,
        };
        let invites = [
            info(1, None, true, None),
            info(2, Some(offline), false, Some(7 * 24 * HOUR)),
            info(3, Some(me), false, Some(30 * 60 * 1000)),
            info(4, Some(online.id), true, Some(5 * HOUR)),
        ];
        let rows = |members: Option<&[MemberInfo]>| {
            let rows = invite_rows(&invites, &server, members, 0);
            (rows.iter())
                .map(|r| (r.token.0[0], r.kind.get().to_owned(), r.detail.clone()))
                .collect::<Vec<_>>()
        };
        let row = |n, kind: &str, detail: &str| (n, kind.to_owned(), detail.to_owned());
        assert_eq!(
            rows(Some(&members)),
            [
                row(3, "成员邀请", "1 小时内过期"),
                row(4, "管理员邀请", "m2 · 5 小时后过期"),
                row(2, "成员邀请", "Cy · 7 天后过期"),
                row(1, "管理员邀请", "服务器 · 永不过期"),
            ]
        );
        assert_eq!(rows(None)[2].2, "7 天后过期", "a maker not known");
        speak_alone(Lang::En);
        let details: Vec<_> = rows(Some(&members)).into_iter().map(|r| r.2).collect();
        speak_alone(Lang::Zh);
        assert_eq!(
            details,
            [
                "Expires within an hour",
                "m2 · Expires in 5 hours",
                "Cy · Expires in 7 days",
                "Server · Never expires",
            ]
        );
    }

    #[test]
    fn the_fields_take_a_link_or_an_address_and_a_key() {
        let link = sample_link("hz.example.net:4433", Some(Token([0x0f; 16])));
        let parsed = invite(from_fields(&link, ""));
        assert_eq!(parsed.addr, "hz.example.net:4433");
        assert_eq!(parsed.token.unwrap().0[0], 0x0f);
        let typed = invite(from_fields(" 10.0.0.2:7878 ", KEY));
        assert_eq!((typed.addr.as_str(), typed.token), ("10.0.0.2:7878", None));
        assert_eq!(from_fields("", KEY), Err(FieldProblem::NeedAddress));
        assert_eq!(
            from_fields("10.0.0.2:7878", "abc"),
            Err(FieldProblem::BadKey)
        );
    }

    /// An address with no key names the server alone, and one with no
    /// port takes the default port.
    #[test]
    fn an_address_alone_names_a_server_at_the_default_port_unless_given() {
        for (typed, addr) in [
            ("10.0.0.2:4433", "10.0.0.2:4433"),
            (" voice.example.com ", "voice.example.com:7878"),
            ("杭州.example", "杭州.example:7878"),
            ("[::1]", "[::1]:7878"),
            ("[fe80::1]:65535", "[fe80::1]:65535"),
        ] {
            let target = Named::Address(addr.into());
            assert_eq!(from_fields(typed, " "), Ok(target), "{typed}");
        }
        let keyed = invite(from_fields("voice.example.com", KEY));
        assert_eq!(keyed.addr, "voice.example.com:7878");
        assert_eq!(Invite::parse(&keyed.link()), Some(keyed));
        for typed in ["::1", "host:0", "host:65536", "a b", "host:port"] {
            let problem = Err(FieldProblem::BadAddress);
            assert_eq!(from_fields(typed, ""), problem, "{typed}");
        }
    }

    /// A form with a link field and no key field says nothing of a field
    /// yet to fill, takes an address, and calls other text a bad link.
    #[test]
    fn a_link_form_takes_an_address_and_calls_other_text_a_bad_link() {
        let line = |addr, named| from_fields(addr, "").unwrap_err().link_form_line(named);
        assert_eq!(line("", true), None);
        assert!(from_fields("10.0.0.2:7878", "").is_ok());
        assert_eq!(line("bad address", true), Some(strings::BAD_LINK));
        assert_eq!(line("howl://x", true), Some(strings::BAD_LINK));
        assert_eq!(FieldProblem::NeedName.link_form_line(false), None);
        let named = FieldProblem::NeedName.link_form_line(true);
        assert_eq!(named, Some(strings::NEED_NAME));
    }

    #[test]
    fn the_fields_take_only_an_address_whose_link_reads_back() {
        let base_link = sample_link("example.com:4433", None);
        for (addr, problem) in [
            ("voice example.com", FieldProblem::BadAddress),
            ("bad-address:", FieldProblem::BadAddress),
            ("example.com:4433/", FieldProblem::BadAddress),
            ("example.com:notaport", FieldProblem::BadAddress),
            ("howl://example.com:4433/00ff", FieldProblem::BadLink),
            (&format!("{base_link}?i=short"), FieldProblem::BadLink),
        ] {
            assert_eq!(from_fields(addr, KEY), Err(problem), "{addr}");
        }
        let typed = invite(from_fields("[::1]:4433", KEY));
        assert_eq!(typed.addr, "[::1]:4433");
        assert_eq!(Invite::parse(&typed.link()), Some(typed));
        let with_token = Invite {
            token: Some(Token([0xab; 16])),
            ..invite(from_fields("杭州.example:4433", KEY))
        };
        assert_eq!(Invite::parse(&with_token.link()), Some(with_token));
        for addr in [
            "a?b:4433",
            "a#b:4433",
            "a@b:4433",
            "a%41:4433",
            "[::1/a]:4433",
            "[::1?a]:4433",
            "[::1%en0]:4433",
            "a\u{7}b:4433",
        ] {
            assert_eq!(
                from_fields(addr, KEY),
                Err(FieldProblem::BadAddress),
                "{addr:?}"
            );
        }
        for addr in [
            "杭州.example:4433",
            "10.0.0.2:1",
            "[fe80::1]:65535",
            "h_1.example:80",
        ] {
            let typed = invite(from_fields(addr, KEY));
            assert_eq!(Invite::parse(&typed.link()), Some(typed), "{addr}");
        }
    }
}
