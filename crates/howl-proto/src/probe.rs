//! Address probes on the server's UDP port. A client asks where its
//! datagrams to the server come from: behind a NAT, the address and port
//! the NAT maps them to, which the client states as one of its candidates.
//! From its voice socket it asks to learn that UDP reaches the server at all.
//! A datagram whose id is 0, which no voice session or lane has, is a probe
//! or its answer. The server keeps nothing per probe.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// The bytes of a probe after its id. An answer is never larger, so a probe
/// with a forged source makes the server send no more than it got.
const PROBE_LEN: usize = 40;
const ID: [u8; 4] = [0; 4];

/// A probe, as a client sends it.
pub fn probe() -> Vec<u8> {
    vec![0; ID.len() + PROBE_LEN]
}

/// The answer to `datagram` from `from`, if it is a probe: the address, in
/// IPv4 form when an IPv4 one came in IPv6 form.
pub fn answer(datagram: &[u8], from: SocketAddr) -> Option<Vec<u8>> {
    if datagram.len() != ID.len() + PROBE_LEN || datagram[..ID.len()] != ID {
        return None;
    }
    let mut out = ID.to_vec();
    match from.ip().to_canonical() {
        IpAddr::V4(ip) => {
            out.push(4);
            out.extend_from_slice(&ip.octets());
        }
        IpAddr::V6(ip) => {
            out.push(6);
            out.extend_from_slice(&ip.octets());
        }
    }
    out.extend_from_slice(&from.port().to_be_bytes());
    Some(out)
}

/// The address in a server's answer to a probe.
pub fn parse_answer(datagram: &[u8]) -> Option<SocketAddr> {
    let rest = datagram.strip_prefix(&ID)?;
    let (&family, rest) = rest.split_first()?;
    let (ip, rest): (IpAddr, _) = match family {
        4 => {
            let (ip, rest) = rest.split_first_chunk::<4>()?;
            (Ipv4Addr::from(*ip).into(), rest)
        }
        6 => {
            let (ip, rest) = rest.split_first_chunk::<16>()?;
            (Ipv6Addr::from(*ip).into(), rest)
        }
        _ => return None,
    };
    let port: [u8; 2] = rest.try_into().ok()?;
    Some(SocketAddr::new(ip, u16::from_be_bytes(port)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(a: &str) -> SocketAddr {
        a.parse().unwrap()
    }

    #[test]
    fn an_answer_is_never_larger_than_its_probe() {
        for from in [
            "203.0.113.7:40000",
            "[2001:db8::1]:65535",
            "[::ffff:1.2.3.4]:1",
        ] {
            let answer = answer(&probe(), addr(from)).unwrap();
            assert!(answer.len() <= probe().len(), "{from}: {}", answer.len());
        }
        let mut voice = probe();
        voice[3] = 1;
        assert_eq!(answer(&voice, addr("1.2.3.4:5")), None, "id 1");
        let short = &probe()[..ID.len() + PROBE_LEN - 1];
        assert_eq!(answer(short, addr("1.2.3.4:5")), None, "short");
    }

    #[test]
    fn an_answer_names_the_address_in_its_plain_form() {
        for (from, want) in [
            ("203.0.113.7:40000", "203.0.113.7:40000"),
            ("[2001:db8::1]:65535", "[2001:db8::1]:65535"),
            ("[::ffff:203.0.113.7]:5000", "203.0.113.7:5000"),
        ] {
            let got = parse_answer(&answer(&probe(), addr(from)).unwrap());
            assert_eq!(got, Some(addr(want)), "{from}");
        }
    }
}
