//! The wire codec: each type's exact layout at each revision. A link
//! encodes every message at its session revision, which `Writer` and
//! `Reader` carry, so no code can lay out a message without one.
//!
//! The leaf types take postcard's layout: varints, a length before each
//! string and list, a tag byte before an option's value, and a variant's
//! index before its fields. So revision 1 has the bytes postcard gives the
//! same types, and `wire.corpus` keeps a sample of each.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

pub use howl_wire_derive::Wire;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    /// The sender's bug: it must not send this value at this revision.
    #[error("{ty}::{variant} is not on the wire in revision {rev}")]
    NotInRev {
        ty: &'static str,
        variant: &'static str,
        rev: u16,
    },
    /// A variant this side does not know at the session's revision. The
    /// receiver drops the frame and keeps the link.
    #[error("{ty} has no variant {index} in this revision")]
    UnknownVariant { ty: &'static str, index: u32 },
    #[error("the message ends early")]
    End,
    #[error("the message has bytes past its end")]
    Trailing,
    #[error("bad encoding: {0}")]
    Bad(&'static str),
}

pub struct Writer {
    buf: Vec<u8>,
    rev: u16,
}

impl Writer {
    pub fn rev(&self) -> u16 {
        self.rev
    }

    pub fn variant(&mut self, index: u32) {
        self.varint(u64::from(index));
    }

    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.buf.push(v as u8 | 0x80);
            v >>= 7;
        }
        self.buf.push(v as u8);
    }
}

pub struct Reader<'a> {
    buf: &'a [u8],
    rev: u16,
}

impl<'a> Reader<'a> {
    pub fn rev(&self) -> u16 {
        self.rev
    }

    pub fn variant(&mut self) -> Result<u32, WireError> {
        self.varint::<u32>(5)
    }

    fn byte(&mut self) -> Result<u8, WireError> {
        let (&b, rest) = self.buf.split_first().ok_or(WireError::End)?;
        self.buf = rest;
        Ok(b)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        if n > self.buf.len() {
            return Err(WireError::End);
        }
        let (head, rest) = self.buf.split_at(n);
        self.buf = rest;
        Ok(head)
    }

    /// As postcard: at most `max` bytes, and the value must fit `T`.
    fn varint<T: TryFrom<u128>>(&mut self, max: usize) -> Result<T, WireError> {
        let mut v = 0u128;
        for i in 0..max {
            let b = self.byte()?;
            v |= u128::from(b & 0x7f) << (7 * i);
            if b & 0x80 == 0 {
                return T::try_from(v).map_err(|_| WireError::Bad("varint overflow"));
            }
        }
        Err(WireError::Bad("varint too long"))
    }
}

pub fn to_vec<T: Wire>(value: &T, rev: u16) -> Result<Vec<u8>, WireError> {
    let mut w = Writer {
        buf: Vec::new(),
        rev,
    };
    value.encode(&mut w)?;
    Ok(w.buf)
}

/// The whole of `bytes` must be the value.
pub fn from_slice<T: Wire>(bytes: &[u8], rev: u16) -> Result<T, WireError> {
    let mut r = Reader { buf: bytes, rev };
    let value = T::decode(&mut r)?;
    if !r.buf.is_empty() {
        return Err(WireError::Trailing);
    }
    Ok(value)
}

/// The value at the start of `bytes`, for a layout that later builds
/// extend at its end.
pub(crate) fn from_prefix<T: Wire>(bytes: &[u8], rev: u16) -> Result<T, WireError> {
    T::decode(&mut Reader { buf: bytes, rev })
}

pub trait Wire: Sized {
    fn encode(&self, w: &mut Writer) -> Result<(), WireError>;
    /// Whether revision `rev` has every variant in the value: false exactly
    /// where `encode` gives `NotInRev`.
    fn holds(&self, _rev: u16) -> bool {
        true
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, WireError>;
    /// Defines the type in `s` at `s.rev()`, and names it.
    fn schema(s: &mut Schema) -> String;

    /// A `Vec`'s items; `u8` copies them at once.
    fn encode_seq(items: &[Self], w: &mut Writer) -> Result<(), WireError> {
        items.iter().try_for_each(|i| i.encode(w))
    }

    fn decode_seq(n: usize, r: &mut Reader<'_>) -> Result<Vec<Self>, WireError> {
        // Each item takes a byte at least, so `n` cannot reserve past the message.
        let mut items = Vec::with_capacity(n.min(r.buf.len()));
        for _ in 0..n {
            items.push(Self::decode(r)?);
        }
        Ok(items)
    }
}

/// Every type's layout at one revision, as text the lock file compares.
pub struct Schema {
    rev: u16,
    /// Name to (Rust path, text); the text is `None` while being defined.
    defs: BTreeMap<&'static str, (&'static str, Option<String>)>,
    /// Every `#[wire(since|until = N)]` gate seen, even when inactive at `rev`.
    gates: Vec<(&'static str, &'static str, &'static str, u16)>,
}

impl Schema {
    pub fn new(rev: u16) -> Self {
        Self {
            rev,
            defs: BTreeMap::new(),
            gates: Vec::new(),
        }
    }

    pub fn gate(&mut self, ty: &'static str, item: &'static str, kind: &'static str, rev: u16) {
        self.gates.push((ty, item, kind, rev));
    }

    /// Every gate whose revision exceeds `max_rev`.
    pub fn gates_past(&self, max_rev: u16) -> Vec<String> {
        self.gates
            .iter()
            .filter(|(_, _, _, rev)| *rev > max_rev)
            .map(|(ty, item, kind, rev)| {
                format!("{ty}.{item}: #[wire({kind} = {rev})] is past WIRE_REV {max_rev}")
            })
            .collect()
    }

    pub fn rev(&self) -> u16 {
        self.rev
    }

    pub fn define(
        &mut self,
        name: &'static str,
        path: &'static str,
        kind: &str,
        body: impl FnOnce(&mut Schema) -> Vec<String>,
    ) -> String {
        match self.defs.get(name) {
            Some((p, _)) => assert_eq!(*p, path, "two wire types named {name}"),
            None => {
                self.defs.insert(name, (path, None));
                let mut text = format!("{name} = {kind}\n");
                for line in body(self) {
                    text += "  ";
                    text += &line;
                    text += "\n";
                }
                self.defs.insert(name, (path, Some(text)));
            }
        }
        name.to_string()
    }

    pub fn text(&self) -> String {
        self.defs
            .values()
            .filter_map(|(_, t)| t.as_deref())
            .collect()
    }
}

macro_rules! varint {
    ($($t:ty: $max:expr),*) => {$(
        impl Wire for $t {
            fn encode(&self, w: &mut Writer) -> Result<(), WireError> {
                w.varint(u64::from(*self));
                Ok(())
            }
            fn decode(r: &mut Reader<'_>) -> Result<Self, WireError> {
                r.varint($max)
            }
            fn schema(_: &mut Schema) -> String {
                stringify!($t).to_string()
            }
        }
    )*};
}
varint!(u16: 3, u32: 5, u64: 10);

impl Wire for u8 {
    fn encode(&self, w: &mut Writer) -> Result<(), WireError> {
        w.buf.push(*self);
        Ok(())
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, WireError> {
        r.byte()
    }
    fn schema(_: &mut Schema) -> String {
        "u8".into()
    }
    fn encode_seq(items: &[Self], w: &mut Writer) -> Result<(), WireError> {
        w.buf.extend_from_slice(items);
        Ok(())
    }
    fn decode_seq(n: usize, r: &mut Reader<'_>) -> Result<Vec<Self>, WireError> {
        Ok(r.take(n)?.to_vec())
    }
}

impl Wire for bool {
    fn encode(&self, w: &mut Writer) -> Result<(), WireError> {
        w.buf.push(u8::from(*self));
        Ok(())
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, WireError> {
        match r.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(WireError::Bad("bool")),
        }
    }
    fn schema(_: &mut Schema) -> String {
        "bool".into()
    }
}

impl Wire for String {
    fn encode(&self, w: &mut Writer) -> Result<(), WireError> {
        w.varint(self.len() as u64);
        w.buf.extend_from_slice(self.as_bytes());
        Ok(())
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, WireError> {
        let n = r.varint(10)?;
        let bytes = r.take(n)?;
        let text = std::str::from_utf8(bytes).map_err(|_| WireError::Bad("utf-8"))?;
        Ok(text.to_owned())
    }
    fn schema(_: &mut Schema) -> String {
        "String".into()
    }
}

impl<T: Wire> Wire for Option<T> {
    fn encode(&self, w: &mut Writer) -> Result<(), WireError> {
        match self {
            None => {
                w.buf.push(0);
                Ok(())
            }
            Some(v) => {
                w.buf.push(1);
                v.encode(w)
            }
        }
    }
    fn holds(&self, rev: u16) -> bool {
        self.iter().all(|v| v.holds(rev))
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, WireError> {
        match r.byte()? {
            0 => Ok(None),
            1 => Ok(Some(T::decode(r)?)),
            _ => Err(WireError::Bad("option tag")),
        }
    }
    fn schema(s: &mut Schema) -> String {
        format!("Option<{}>", T::schema(s))
    }
}

impl<T: Wire> Wire for Vec<T> {
    fn encode(&self, w: &mut Writer) -> Result<(), WireError> {
        w.varint(self.len() as u64);
        T::encode_seq(self, w)
    }
    fn holds(&self, rev: u16) -> bool {
        self.iter().all(|v| v.holds(rev))
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, WireError> {
        let n = r.varint(10)?;
        T::decode_seq(n, r)
    }
    fn schema(s: &mut Schema) -> String {
        format!("Vec<{}>", T::schema(s))
    }
}

impl<const N: usize> Wire for [u8; N] {
    fn encode(&self, w: &mut Writer) -> Result<(), WireError> {
        w.buf.extend_from_slice(self);
        Ok(())
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, WireError> {
        Ok(r.take(N)?.try_into().expect("took N bytes"))
    }
    fn schema(_: &mut Schema) -> String {
        format!("[u8; {N}]")
    }
}

impl Wire for IpAddr {
    fn encode(&self, w: &mut Writer) -> Result<(), WireError> {
        match self {
            IpAddr::V4(ip) => {
                w.variant(0);
                ip.octets().encode(w)
            }
            IpAddr::V6(ip) => {
                w.variant(1);
                ip.octets().encode(w)
            }
        }
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, WireError> {
        Ok(match r.variant()? {
            0 => IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::decode(r)?)),
            1 => IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::decode(r)?)),
            index => {
                return Err(WireError::UnknownVariant {
                    ty: "IpAddr",
                    index,
                });
            }
        })
    }
    fn schema(s: &mut Schema) -> String {
        s.define("IpAddr", "std::net::IpAddr", "enum", |_| {
            ["0 V4", "  0: [u8; 4]", "1 V6", "  0: [u8; 16]"]
                .map(String::from)
                .into()
        })
    }
}

/// The V6 scope and flow are not on the wire.
impl Wire for SocketAddr {
    fn encode(&self, w: &mut Writer) -> Result<(), WireError> {
        self.ip().encode(w)?;
        self.port().encode(w)
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, WireError> {
        Ok(match IpAddr::decode(r)? {
            IpAddr::V4(ip) => SocketAddr::V4(SocketAddrV4::new(ip, u16::decode(r)?)),
            IpAddr::V6(ip) => SocketAddr::V6(SocketAddrV6::new(ip, u16::decode(r)?, 0, 0)),
        })
    }
    fn schema(s: &mut Schema) -> String {
        s.define("SocketAddr", "std::net::SocketAddr", "struct", |s| {
            vec![format!("ip: {}", IpAddr::schema(s)), "port: u16".into()]
        })
    }
}

#[cfg(test)]
mod tests;
