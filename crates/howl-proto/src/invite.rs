//! The invite link a person pastes or opens to join a server: where the
//! server listens, its key, the optional invite token, and the optional
//! target channel. The server names itself in `Welcome`, so a link carries
//! no name, and a field the parser does not know is ignored.
//!
//! `howl://<host>[:<port>]/<server key base64url 43>?i=<token base64url 22>&c=<channel>`

use data_encoding::BASE64URL_NOPAD;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

use crate::key::{ServerKey, decode_exact};
use crate::msg::Token;

/// The port assumed when a `howl://` link omits `:<port>`.
pub const DEFAULT_PORT: u16 = 7878;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    /// Dialable `host:port` (or `[ipv6]:port`); default port `7878` is filled in on parse.
    pub addr: String,
    pub key: ServerKey,
    pub token: Option<Token>,
    /// Channel name to enter after joining (`c` query field); first channel when missing.
    pub channel: Option<String>,
}

impl Invite {
    /// Surrounding spaces are ignored, as pasted text often has them.
    /// The server key must be 43 base64url characters (32 bytes, unpadded).
    /// When `i` is present, it must be 22 base64url characters (16 bytes, unpadded).
    pub fn parse(link: &str) -> Option<Invite> {
        let rest = link.trim().strip_prefix("howl://")?;
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let (authority, key_raw) = path.split_once('/')?;
        let key = decode_exact(&BASE64URL_NOPAD, key_raw.trim_end_matches('/'))?;
        let addr = dial_addr(authority)?;
        let field = |name: &str| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
        };
        let token = match field("i") {
            Some(raw) => Some(Token(decode_exact(&BASE64URL_NOPAD, raw)?)),
            None => None,
        };
        let channel = field("c")
            .and_then(decode)
            .filter(|c| !c.contains(char::is_control))
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty());
        Some(Invite {
            addr,
            key: ServerKey(key),
            token,
            channel,
        })
    }

    /// Formats the canonical `howl://` link that `parse` reads back.
    /// Omits `:<port>` when the port is `DEFAULT_PORT`.
    pub fn link(&self) -> String {
        let authority = match split_authority(&self.addr) {
            Some((host, DEFAULT_PORT)) if self.addr.starts_with('[') => format!("[{host}]"),
            Some((host, DEFAULT_PORT)) => host.to_owned(),
            _ => self.addr.clone(),
        };
        let key = BASE64URL_NOPAD.encode(&self.key.0);
        let mut params = Vec::with_capacity(2);
        if let Some(t) = self.token {
            params.push(format!("i={}", BASE64URL_NOPAD.encode(&t.0)));
        }
        if let Some(c) = &self.channel
            && !c.is_empty()
        {
            params.push(format!("c={}", encode(c)));
        }
        if params.is_empty() {
            format!("howl://{authority}/{key}")
        } else {
            format!("howl://{authority}/{key}?{}", params.join("&"))
        }
    }
}

/// The address `text` names, in the one form a client dials and keeps:
/// `host:port`, or `[ipv6]:port`, the host in lower case and the port as
/// a number, `DEFAULT_PORT` when `text` names none. Surrounding spaces are
/// ignored. `None` unless a client can dial it.
pub fn dial_addr(text: &str) -> Option<String> {
    let (host, port) = split_authority(text.trim())?;
    let host = host.to_ascii_lowercase();
    Some(if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    })
}

/// The host of `host:port`, as a server's label: brackets off an IPv6
/// address. `None` unless a client can dial it: a host, and a port from 1
/// to 65535.
pub fn host_of(addr: &str) -> Option<&str> {
    let (host, port) = addr.rsplit_once(':')?;
    parse_port(port)?;
    validate_host(host)
}

/// Splits `<host>[:<port>]` (including `[<ipv6>][:<port>]`), defaulting to `DEFAULT_PORT`.
fn split_authority(authority: &str) -> Option<(&str, u16)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (v6, tail) = rest.split_once(']')?;
        let host = validate_v6(v6)?;
        let port = match tail {
            "" => DEFAULT_PORT,
            t => parse_port(t.strip_prefix(':')?)?,
        };
        return Some((host, port));
    }
    if let Some((host, port)) = authority.rsplit_once(':') {
        let port = parse_port(port)?;
        let host = validate_plain_host(host)?;
        return Some((host, port));
    }
    Some((validate_plain_host(authority)?, DEFAULT_PORT))
}

fn parse_port(port: &str) -> Option<u16> {
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok().filter(|&p| p != 0)
}

fn validate_host(host: &str) -> Option<&str> {
    match host.strip_prefix('[') {
        Some(v6) => validate_v6(v6.strip_suffix(']')?),
        None => validate_plain_host(host),
    }
}

fn validate_v6(v6: &str) -> Option<&str> {
    let ok = v6.contains(':')
        && v6
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b".:".contains(&b));
    ok.then_some(v6)
}

fn validate_plain_host(host: &str) -> Option<&str> {
    // What would end the host, or the link, early never reads back.
    if host.is_empty()
        || host.contains(['[', ']', ':', '/', '?', '#', '@', '%'])
        || host.contains(|c: char| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(host)
}

/// The bytes a link keeps as they are: RFC 3986's unreserved set.
const ESCAPED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn encode(text: &str) -> String {
    utf8_percent_encode(text, ESCAPED).to_string()
}

fn decode(text: &str) -> Option<String> {
    // percent-encoding keeps a broken escape as text; a field with one is
    // unreadable, as the link is broken.
    let broken = text.split('%').skip(1).any(|after| {
        !(after.as_bytes().get(..2)).is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
    });
    if broken {
        return None;
    }
    let text = text.replace('+', " ");
    percent_decode_str(&text)
        .decode_utf8()
        .ok()
        .map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_BYTES: [u8; 32] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff, 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
        0xee, 0xff,
    ];
    const TOKEN_BYTES: [u8; 16] = [
        0x0f, 0x1e, 0x2d, 0x3c, 0x4b, 0x5a, 0x69, 0x78, 0x87, 0x96, 0xa5, 0xb4, 0xc3, 0xd2, 0xe1,
        0xf0,
    ];

    fn key_b64() -> String {
        BASE64URL_NOPAD.encode(&KEY_BYTES)
    }

    fn token_b64() -> String {
        BASE64URL_NOPAD.encode(&TOKEN_BYTES)
    }

    #[test]
    fn proposal_example_link_parses_and_round_trips_verbatim() {
        let example = "howl://voice.example.com/nK4hqnRHc7tWENXK2VuPPELckRnTHROzBAxZ23L57gQ?i=9gDlfyTVvW0iwujuJRGPMw&c=Lobby";
        let invite = Invite::parse(example).unwrap();
        assert_eq!(invite.addr, "voice.example.com:7878");
        assert_eq!(invite.channel.as_deref(), Some("Lobby"));
        assert!(invite.token.is_some());
        assert_eq!(invite.link(), example);
        assert_eq!(Invite::parse(&invite.link()), Some(invite));
    }

    #[test]
    fn a_link_gives_address_key_token_and_channel() {
        let link = format!(
            " howl://hz.example.net:4433/{}?i={}&c=%E6%B8%B8%E6%88%8F \n",
            key_b64(),
            token_b64()
        );
        let invite = Invite::parse(&link).unwrap();
        assert_eq!(invite.addr, "hz.example.net:4433");
        assert_eq!(invite.channel.as_deref(), Some("游戏"));
        assert_eq!(invite.key.0, KEY_BYTES);
        assert_eq!(invite.token, Some(Token(TOKEN_BYTES)));
        assert_eq!(Invite::parse(&invite.link()), Some(invite));
    }

    #[test]
    fn default_port_is_assumed_when_omitted_and_omitted_when_formatted() {
        let key = key_b64();
        let plain = Invite::parse(&format!("howl://voice.example.com/{key}")).unwrap();
        assert_eq!(plain.addr, "voice.example.com:7878");
        assert!(
            plain
                .link()
                .starts_with(&format!("howl://voice.example.com/{key}"))
        );
        assert!(!plain.link().contains(":7878"));

        let v6 = Invite::parse(&format!("howl://[::1]/{key}")).unwrap();
        assert_eq!(v6.addr, "[::1]:7878");
        assert!(v6.link().starts_with(&format!("howl://[::1]/{key}")));
        assert_eq!(Invite::parse(&v6.link()), Some(v6));
    }

    /// One server spelled two ways reads as one address, from a link or
    /// typed alone.
    #[test]
    fn an_address_has_one_form() {
        for typed in ["Example.COM", " example.com:7878 ", "example.com:07878"] {
            assert_eq!(
                dial_addr(typed).as_deref(),
                Some("example.com:7878"),
                "{typed}"
            );
        }
        assert_eq!(
            dial_addr("[2001:DB8::1]:443").as_deref(),
            Some("[2001:db8::1]:443")
        );
        assert_eq!(
            dial_addr("[2001:db8::1]").as_deref(),
            Some("[2001:db8::1]:7878")
        );
        assert_eq!(dial_addr("example.com:0"), None);
        assert_eq!(dial_addr("a b"), None);
        let link = format!("howl://Example.com:07878/{}", key_b64());
        assert_eq!(Invite::parse(&link).unwrap().addr, "example.com:7878");
    }

    #[test]
    fn ipv6_custom_port_and_round_trip() {
        let key = key_b64();
        let mut invite = Invite::parse(&format!("howl://[::1]:4433/{key}")).unwrap();
        assert_eq!(invite.addr, "[::1]:4433");
        assert_eq!(invite.token, None);
        assert_eq!(invite.channel, None);
        assert_eq!(Invite::parse(&invite.link()), Some(invite.clone()));
        invite.token = Some(Token([0xab; 16]));
        invite.channel = Some("大厅".into());
        assert_eq!(Invite::parse(&invite.link()), Some(invite));
    }

    #[test]
    fn fields_may_come_in_any_order_and_bad_tokens_or_non_canonical_b64_are_refused() {
        let key = key_b64();
        let tok = token_b64();
        let link = format!("howl://h.example:1/{key}?c=Side&i={tok}");
        let invite = Invite::parse(&link).unwrap();
        assert_eq!(
            (invite.channel.as_deref(), invite.token),
            (Some("Side"), Some(Token(TOKEN_BYTES)))
        );
        // Non-canonical trailing bits in 22-char token (last char 'B' has low bits 0001 != 0).
        let mut bad_tail = tok.clone();
        bad_tail.pop();
        bad_tail.push('B');
        let mut plus_tok = tok.clone();
        plus_tok.replace_range(0..1, "+");
        for token in ["", "short", &format!("{tok}="), &plus_tok, &bad_tail] {
            let link = format!("howl://h.example:1/{key}?i={token}");
            assert_eq!(Invite::parse(&link), None, "{token}");
        }
        // Non-canonical trailing bits in 43-char key (last char 'B' has low bits 01 != 0).
        let mut bad_key = key.clone();
        bad_key.pop();
        bad_key.push('B');
        assert_eq!(
            Invite::parse(&format!("howl://h.example:1/{bad_key}")),
            None
        );

        // Lookalike query keys are ignored.
        let lookalike = format!("howl://h.example:1/{key}?id={tok}&ch=Side");
        let invite = Invite::parse(&lookalike).unwrap();
        assert_eq!((invite.token, invite.channel), (None, None));
    }

    /// A link with a name field `n`, readable or not, still joins; the
    /// name goes.
    #[test]
    fn a_name_in_a_link_is_ignored() {
        let key = key_b64();
        let tok = token_b64();
        let bare = format!("howl://example.net:4433/{key}?i={tok}&c=Side");
        let invite = Invite::parse(&bare).unwrap();
        for named in [
            format!("{bare}&n=192.168.1.2"),
            format!("howl://example.net:4433/{key}?n=%E6%9D%AD&i={tok}&c=Side"),
            format!("{bare}&n=%E6"),
        ] {
            assert_eq!(Invite::parse(&named).as_ref(), Some(&invite), "{named}");
        }
        assert_eq!(invite.link(), bare);
    }

    #[test]
    fn anything_else_is_no_invite() {
        let key = key_b64();
        for link in [
            "https://example.net/i/abc".to_owned(),
            format!("howl://:4433/{key}"),
            format!("howl://example.net:/{key}"),
            format!("howl://example.net:no/{key}"),
            format!("howl://example.net:65536/{key}"),
            format!("howl://example.net:0/{key}"),
            format!("howl://example.net:+80/{key}"),
            format!("howl://::1:4433/{key}"),
            format!("howl://[::1]:/{key}"),
            "howl://example.net:4433/00ff".to_owned(),
            format!("howl://example.net:4433/{}", "aa".repeat(32)),
        ] {
            assert_eq!(Invite::parse(&link), None, "{link}");
        }
    }

    #[test]
    fn a_channel_takes_two_hex_digits_per_byte_and_no_control_character() {
        let key = key_b64();
        let channel = |encoded: &str| {
            Invite::parse(&format!("howl://h.example:1/{key}?c={encoded}")).map(|i| i.channel)
        };
        assert_eq!(channel("%41b"), Some(Some("Ab".into())));
        assert_eq!(channel("a+b%2B"), Some(Some("a b+".into())));
        assert_eq!(channel("%20%E6%9D%AD%20"), Some(Some("杭".into())));
        assert_eq!(channel("%+a"), Some(None), "no sign as a digit");
        assert_eq!(channel("a%zzb"), Some(None), "no other digit");
        assert_eq!(channel("a%0Ab"), Some(None), "no line break");
        assert_eq!(
            channel("%20Side%0A"),
            Some(None),
            "no line break at the end"
        );
        assert_eq!(channel("a%4"), Some(None));
    }
}
