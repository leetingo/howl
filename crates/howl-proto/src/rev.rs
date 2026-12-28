//! Wire revisions: what this build speaks, what it still reads, and the
//! hello each side puts in the handshake, so that a peer outside the
//! window learns which side is too old.

use std::fmt;

use crate::wire::{self, Wire};

/// The revision this build writes. A release that changes any layout takes
/// the next number; between releases it stays.
pub const WIRE_REV: u16 = 10;
/// The oldest revision this build still speaks. The window test below
/// bounds it by `RELEASES`.
pub const MIN_PEER_REV: u16 = 1;

/// `rev`, the first revision of a feature that some peer may still lack.
/// Once `MIN_PEER_REV` reaches it the build stops here: the code for peers
/// without the feature is dead.
pub(crate) const fn gate(rev: u16) -> u16 {
    assert!(
        rev > MIN_PEER_REV,
        "every peer has this feature: delete the constant and the code for older peers"
    );
    rev
}

/// A release's number. Howl numbers its releases `major.minor.patch`, with
/// no suffix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Wire)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl Version {
    /// Parses a strict `major.minor.patch` release version with no leading
    /// zeros or suffixes.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let major = parse_part(parts.next()?)?;
        let minor = parse_part(parts.next()?)?;
        let patch = parse_part(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

fn parse_part(part: &str) -> Option<u16> {
    if part.is_empty() || (part.len() > 1 && part.starts_with('0')) {
        return None;
    }
    if !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

/// This build's version.
pub const VERSION: Version = Version {
    major: number(env!("CARGO_PKG_VERSION_MAJOR")),
    minor: number(env!("CARGO_PKG_VERSION_MINOR")),
    patch: number(env!("CARGO_PKG_VERSION_PATCH")),
};

const fn number(digits: &str) -> u16 {
    let digits = digits.as_bytes();
    let mut n = 0u16;
    let mut i = 0;
    while i < digits.len() {
        assert!(digits[i].is_ascii_digit(), "a version part is a number");
        n = n * 10 + (digits[i] - b'0') as u16;
        i += 1;
    }
    n
}

/// Every release, oldest first: its version, wire revision and date. The
/// version bump PR of each release adds its entry; the window test and the
/// lock file read it.
pub const RELEASES: &[Release] = &[
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 0,
        },
        rev: 1,
        date: (2026, 12, 11),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 1,
        },
        rev: 1,
        date: (2026, 12, 13),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 2,
        },
        rev: 1,
        date: (2026, 12, 14),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 3,
        },
        rev: 1,
        date: (2026, 12, 14),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 4,
        },
        rev: 2,
        date: (2026, 12, 17),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 5,
        },
        rev: 3,
        date: (2026, 12, 19),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 6,
        },
        rev: 4,
        date: (2026, 12, 21),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 7,
        },
        rev: 5,
        date: (2026, 12, 21),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 8,
        },
        rev: 5,
        date: (2026, 12, 22),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 9,
        },
        rev: 6,
        date: (2026, 12, 22),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 10,
        },
        rev: 7,
        date: (2026, 12, 22),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 11,
        },
        rev: 7,
        date: (2026, 12, 23),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 12,
        },
        rev: 8,
        date: (2026, 12, 24),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 13,
        },
        rev: 9,
        date: (2026, 12, 24),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 14,
        },
        rev: 9,
        date: (2026, 12, 24),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 15,
        },
        rev: 9,
        date: (2026, 12, 25),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 16,
        },
        rev: 9,
        date: (2026, 12, 26),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 17,
        },
        rev: 10,
        date: (2026, 12, 26),
    },
    Release {
        version: Version {
            major: 0,
            minor: 1,
            patch: 18,
        },
        rev: 10,
        date: (2026, 12, 28),
    },
];

#[derive(Clone, Copy, Debug)]
pub struct Release {
    pub version: Version,
    pub rev: u16,
    pub date: (u16, u8, u8),
}

/// The version of the first release of `rev`, as the UI names it.
pub fn version_of(rev: u16) -> Option<Version> {
    RELEASES.iter().find(|r| r.rev == rev).map(|r| r.version)
}

/// Whether a release went out with `rev`, so its layout never changes.
#[cfg(test)]
pub(crate) fn released(rev: u16) -> bool {
    RELEASES.iter().any(|r| r.rev == rev)
}

/// What a side says of itself in the handshake. Its layout is frozen: a
/// later build may only append fields, and every build ignores the bytes
/// after the fields it knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Wire)]
pub struct Hello {
    pub rev: u16,
    pub min_rev: u16,
    pub version: Version,
    /// The first release of `min_rev`, so that a peer older than every
    /// release it knows can still name the version it needs.
    pub min_version: Version,
}

/// The longest hello a build sends. A frozen bound, so an old peer reads
/// the hello of every later build.
pub const MAX_HELLO: usize = 512;

/// The frozen layout has no gates, so any revision encodes it alike.
const HELLO_LAYOUT: u16 = 1;

impl Hello {
    pub fn ours() -> Self {
        Self {
            rev: WIRE_REV,
            min_rev: MIN_PEER_REV,
            version: VERSION,
            min_version: version_of(MIN_PEER_REV).unwrap_or(VERSION),
        }
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        wire::to_vec(self, HELLO_LAYOUT).expect("a hello encodes")
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        wire::from_prefix(bytes, HELLO_LAYOUT).ok()
    }
}

/// Which side of a link is outside the other's window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutOfWindow {
    /// This build is older than the peer reads.
    WeAreTooOld { peer: Hello },
    /// The peer is older than this build reads.
    PeerTooOld { peer: Hello },
}

/// The session revision with `peer`, or which side is too old. Both sides
/// run it on the other's hello, so they agree or one refuses.
pub fn negotiate(ours: &Hello, peer: Hello) -> Result<u16, OutOfWindow> {
    if peer.rev < ours.min_rev {
        Err(OutOfWindow::PeerTooOld { peer })
    } else if ours.rev < peer.min_rev {
        Err(OutOfWindow::WeAreTooOld { peer })
    } else {
        Ok(ours.rev.min(peer.rev))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(minor: u16) -> Version {
        Version {
            major: 0,
            minor,
            patch: 0,
        }
    }

    fn hello(rev: u16, min_rev: u16) -> Hello {
        Hello {
            rev,
            min_rev,
            version: version(rev),
            min_version: version(min_rev),
        }
    }

    #[test]
    fn both_sides_agree_or_one_refuses() {
        let builds = [(1, 1), (2, 1), (3, 1), (4, 2), (6, 4)];
        for (a, a_min) in builds {
            for (b, b_min) in builds {
                let (x, y) = (hello(a, a_min), hello(b, b_min));
                match (negotiate(&x, y), negotiate(&y, x)) {
                    (Ok(r), Ok(s)) => {
                        assert_eq!(r, s);
                        assert_eq!(r, a.min(b));
                    }
                    (Err(OutOfWindow::PeerTooOld { .. }), Err(OutOfWindow::WeAreTooOld { .. }))
                    | (Err(OutOfWindow::WeAreTooOld { .. }), Err(OutOfWindow::PeerTooOld { .. })) =>
                        {}
                    other => panic!("{a}/{a_min} with {b}/{b_min}: {other:?}"),
                }
            }
        }
    }

    /// The hello of release 0.1.0, byte for byte: every later build must
    /// read it, and 0.1.0 must read theirs.
    #[test]
    fn the_hello_layout_is_frozen() {
        let h = Hello {
            rev: 1,
            min_rev: 1,
            version: version(1),
            min_version: version(1),
        };
        let frozen = [1, 1, 0, 1, 0, 0, 1, 0];
        assert_eq!(h.encode(), frozen);
        let mut later = frozen.to_vec();
        later.extend_from_slice(&[9, 9, 9]);
        assert_eq!(Hello::decode(&later), Some(h));
        assert_eq!(Hello::decode(&frozen[..7]), None);
        assert!(Hello::ours().encode().len() <= MAX_HELLO);
    }

    #[test]
    fn this_build_names_its_version() {
        assert_eq!(VERSION.to_string(), env!("CARGO_PKG_VERSION"));
    }

    /// The floor keeps the last 3 releases and every release of the 3
    /// months before the newest one, whichever reaches further back.
    #[test]
    fn the_floor_keeps_the_support_window() {
        let Some(newest) = RELEASES.last() else {
            assert_eq!((WIRE_REV, MIN_PEER_REV), (1, 1), "nothing released yet");
            return;
        };
        let months = |(y, m, _): (u16, u8, u8)| i32::from(y) * 12 + i32::from(m);
        let kept = RELEASES
            .iter()
            .enumerate()
            .filter(|(i, r)| RELEASES.len() - i <= 3 || months(newest.date) - months(r.date) <= 3);
        for (_, r) in kept {
            assert!(MIN_PEER_REV <= r.rev, "the floor drops {} early", r.version);
        }
        assert!(
            WIRE_REV == newest.rev || WIRE_REV == newest.rev + 1,
            "WIRE_REV rises at most once between releases"
        );
        assert_eq!(newest.version, VERSION, "the version PR adds its release");
        assert!(version_of(MIN_PEER_REV).is_some());
        assert!(RELEASES.is_sorted_by_key(|r| (r.version, r.rev, r.date)));
    }
}
