use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use super::*;
use crate::rev::{MIN_PEER_REV, WIRE_REV, released};
use crate::{
    Ban, BanTarget, BlobRefusal, BlobReply, BlobReq, Candidate, ChannelId, ChannelInfo,
    ChannelRead, Chat, ChatFile, ClientMsg, CloseReason, Codec, Codecs, Color, Denied, Hash,
    InviteInfo, LaneId, LaneSetup, MemberInfo, Mention, Open, Picture, Posted, Reach, Role, SayId,
    ServerInfo, ServerMsg, ShareEnd, ShareId, ShareInfo, ShareKind, ShareRefusal, Token, User,
    UserId, VoiceId, VoiceQuality, VoiceSetup, VoiceState,
};

/// A value of each root type the links carry.
#[derive(Clone, Debug, PartialEq)]
enum Sample {
    Open(Open),
    Client(ClientMsg),
    Server(ServerMsg),
    BlobReq(BlobReq),
    BlobReply(BlobReply),
}

impl Sample {
    fn wire(&self, rev: u16) -> Result<Vec<u8>, WireError> {
        match self {
            Sample::Open(m) => to_vec(m, rev),
            Sample::Client(m) => to_vec(m, rev),
            Sample::Server(m) => to_vec(m, rev),
            Sample::BlobReq(m) => to_vec(m, rev),
            Sample::BlobReply(m) => to_vec(m, rev),
        }
    }

    /// The bytes read as a value of this sample's root.
    fn read(&self, bytes: &[u8], rev: u16) -> Result<Sample, WireError> {
        Ok(match self {
            Sample::Open(_) => Sample::Open(from_slice(bytes, rev)?),
            Sample::Client(_) => Sample::Client(from_slice(bytes, rev)?),
            Sample::Server(_) => Sample::Server(from_slice(bytes, rev)?),
            Sample::BlobReq(_) => Sample::BlobReq(from_slice(bytes, rev)?),
            Sample::BlobReply(_) => Sample::BlobReply(from_slice(bytes, rev)?),
        })
    }

    fn root(&self) -> &'static str {
        match self {
            Sample::Open(_) => "Open",
            Sample::Client(_) => "ClientMsg",
            Sample::Server(_) => "ServerMsg",
            Sample::BlobReq(_) => "BlobReq",
            Sample::BlobReply(_) => "BlobReply",
        }
    }
}

fn id(n: u8) -> UserId {
    UserId([n; 32])
}

fn hash(n: u8) -> Hash {
    Hash([n; 32])
}

fn user(n: u8) -> User {
    User {
        id: id(n),
        name: format!("用户 {n}"),
        voice: VoiceId(u32::from(n) << 20),
        channel: ChannelId(300),
        state: VoiceState {
            muted: true,
            deafened: false,
        },
        avatar: Some(hash(n)),
        admin: n.is_multiple_of(2),
        color: Color::new(n % Color::COUNT).unwrap(),
        silenced: n.is_multiple_of(3),
    }
}

fn chat(seq: u64) -> Chat {
    Chat {
        seq,
        from: id(3),
        say_id: SayId([6; 6]),
        name: "Ann".into(),
        color: Color::new(9).unwrap(),
        at: 1_765_000_000_000,
        text: "hi @Bob\nthere \u{1F600}".into(),
        mentions: vec![Mention {
            user: id(4),
            start: 3,
            end: 7,
        }],
        image: Some(Picture {
            full: hash(4),
            thumb: hash(5),
            width: 2048,
            height: 1536,
        }),
        file: Some(ChatFile {
            hash: hash(6),
            name: "a.zip".into(),
            size: 70_000,
        }),
    }
}

fn info() -> ServerInfo {
    ServerInfo {
        name: Some("杭州".into()),
        icon: None,
        channels: vec![
            ChannelInfo::new(ChannelId(1), "Lobby"),
            ChannelInfo {
                id: ChannelId(70_000),
                name: "Side".into(),
                icon: Some(hash(7)),
                quality: VoiceQuality::Highest,
            },
        ],
        relay_bitrate: 2_500_000,
        relay_ceiling: 20_000_000,
        open: true,
    }
}

fn candidates() -> Vec<SocketAddr> {
    vec![
        SocketAddr::from((Ipv4Addr::new(192, 168, 1, 2), 47910)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, 1)),
    ]
}

/// One sample at least of every variant of every root type, named for the
/// corpus.
fn samples() -> Vec<(String, Sample)> {
    use ClientMsg as C;
    use Sample::{BlobReply as Reply, BlobReq as Req, Client, Open as O, Server};
    use ServerMsg as S;
    let codecs: Codecs = [Codec::H264, Codec::Av1].into_iter().collect();
    let v6: IpAddr = "2001:db8:1:2::".parse().unwrap();
    let lane = LaneSetup {
        id: LaneId(9),
        s2w: [1; 32],
        w2s: [2; 32],
        rev: 1,
    };
    let voice = VoiceSetup {
        id: VoiceId(77),
        c2s: [3; 32],
        s2c: [4; 32],
    };
    let mut out = vec![
        O(Open::Session {
            name: "Ann".into(),
            avatar: None,
            invite: Some(Token([7; 16])),
        }),
        O(Open::Session {
            name: "Bob".into(),
            avatar: Some(hash(1)),
            invite: None,
        }),
        O(Open::Blobs),
        Client(C::Ping),
        Client(C::Move(ChannelId(1))),
        Client(C::SetState(VoiceState {
            muted: false,
            deafened: true,
        })),
        Client(C::Say {
            say_id: SayId([6; 6]),
            text: "hi @Bob".into(),
            mentions: vec![Mention {
                user: id(4),
                start: 3,
                end: 7,
            }],
            image: None,
            file: None,
        }),
        Client(C::Say {
            say_id: SayId([7; 6]),
            text: String::new(),
            mentions: vec![],
            image: chat(1).image,
            file: None,
        }),
        Client(C::Rename("Ann Lee".into())),
        Client(C::Members),
        Client(C::Invite {
            days: 30,
            admin: true,
        }),
        Client(C::Redeem(Token([8; 16]))),
        Client(C::SetAdmin {
            id: id(2),
            admin: false,
        }),
        Client(C::Remove(id(2))),
        Client(C::SetServerName("杭州".into())),
        Client(C::Share {
            id: ShareId(u64::MAX),
            kind: ShareKind::Camera,
            paused: true,
            encodes: codecs,
        }),
        Client(C::StopShare),
        Client(C::Watch {
            share: ShareId(5),
            decodes: codecs,
        }),
        Client(C::Unwatch),
        Client(C::SetAvatar(Some(hash(2)))),
        Client(C::SetServerIcon(None)),
        Client(C::SetChannelIcon {
            channel: ChannelId(300),
            icon: Some(hash(1)),
        }),
        Client(C::SetChannelQuality {
            channel: ChannelId(2),
            quality: VoiceQuality::High,
        }),
        Client(C::SetRelayBitrate(20_000_000)),
        Client(C::Relay(LaneId(u32::MAX))),
        Client(C::Unrelay(LaneId(u32::MAX))),
        Client(C::Candidates(candidates())),
        Client(C::Candidates(vec![])),
        Client(C::SetOpen(true)),
        Client(C::Ban {
            id: id(9),
            ip: true,
        }),
        Client(C::Unban(BanTarget::User(id(9)))),
        Client(C::Unban(BanTarget::Ip(v6))),
        Client(C::Unban(BanTarget::Ip(
            Ipv4Addr::new(203, 0, 113, 7).into(),
        ))),
        Client(C::Bans),
        Client(C::CreateChannel("Games".into())),
        Client(C::DeleteChannel(ChannelId(4))),
        Client(C::RenameChannel {
            channel: ChannelId(4),
            name: "Play".into(),
        }),
        Client(C::PlaceChannel {
            channel: ChannelId(4),
            before: None,
        }),
        Client(C::PlaceChannel {
            channel: ChannelId(4),
            before: Some(ChannelId(1)),
        }),
        Client(C::MoveUser {
            id: id(2),
            channel: ChannelId(1),
        }),
        Client(C::Page {
            channel: ChannelId(1),
            before: u64::MAX,
        }),
        Client(C::Silence {
            id: id(3),
            silenced: true,
        }),
        Client(C::Kick(id(3))),
        Client(C::Invites),
        Client(C::Revoke(Token([4; 16]))),
        Client(C::Read {
            channel: ChannelId(70_000),
            seq: 1_765_000_000_000,
        }),
        Client(C::Bye),
        Server(S::Unread {
            channels: vec![
                ChannelRead {
                    channel: ChannelId(1),
                    last: 42,
                    read: 40,
                },
                ChannelRead {
                    channel: ChannelId(70_000),
                    last: 0,
                    read: 0,
                },
            ],
            mentions: vec![Posted {
                channel: ChannelId(1),
                chat: chat(41),
            }],
        }),
        Server(S::Admins(2)),
        Server(S::Welcome {
            users: vec![user(1), user(2)],
            server: info(),
            voice: voice.clone(),
            more: 1,
        }),
        Server(S::Online(vec![user(3)])),
        Server(S::Joined(user(3))),
        Server(S::Left(id(3))),
        Server(S::Moved {
            id: id(3),
            channel: ChannelId(1),
            by: Some(id(1)),
        }),
        Server(S::State {
            id: id(3),
            state: VoiceState::default(),
        }),
        Server(S::Chat {
            channel: ChannelId(1),
            chat: chat(42),
        }),
        Server(S::NotSaid(SayId([6; 6]))),
        Server(S::SayBusy(SayId([7; 6]))),
        Server(S::History {
            channel: ChannelId(1),
            chats: vec![chat(1), chat(2)],
        }),
        Server(S::Pong),
        Server(S::Renamed {
            id: id(3),
            name: "Cy".into(),
        }),
        Server(S::Admin {
            id: id(3),
            admin: true,
        }),
        Server(S::Removed(id(3))),
        Server(S::Server(info())),
        Server(S::Members(vec![MemberInfo {
            id: id(4),
            name: "Dee".into(),
            admin: false,
            color: Color::new(0).unwrap(),
            seen: 1_765_000_000_000,
            silenced: true,
        }])),
        Server(S::Invite {
            token: Token([9; 16]),
            expires: 1_765_000_000_000,
            addr: Some("howl.example:7878".into()),
        }),
        Server(S::ShareStarted(share_info())),
        Server(S::ShareChanged {
            id: ShareId(u64::MAX),
            paused: true,
            full: false,
        }),
        Server(S::ShareEnded {
            id: ShareId(u64::MAX),
            end: ShareEnd::Lost,
        }),
        Server(S::Lane {
            lane: lane.clone(),
            peer: id(5),
            role: Role::Sharer { decodes: codecs },
            candidates: vec![
                Candidate {
                    at: candidates()[0],
                    reach: Reach::Lan,
                },
                Candidate {
                    at: SocketAddr::from((Ipv4Addr::new(203, 0, 113, 7), 40000)),
                    reach: Reach::V4,
                },
                Candidate {
                    at: SocketAddr::from((Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1), 1)),
                    reach: Reach::V6,
                },
            ],
        }),
        Server(S::Lane {
            lane,
            peer: id(6),
            role: Role::Watcher,
            candidates: vec![],
        }),
        Server(S::Candidates {
            lane: LaneId(9),
            candidates: vec![Candidate {
                at: candidates()[1],
                reach: Reach::Lan,
            }],
        }),
        Server(S::LaneClosed(LaneId(9))),
        Server(S::Avatar {
            id: id(5),
            avatar: None,
        }),
        Server(S::Relayed(LaneId(9))),
        Server(S::RelayFull(LaneId(9))),
        Server(S::Bans(vec![
            Ban {
                target: BanTarget::User(id(8)),
                name: "Eve".into(),
                at: 1,
            },
            Ban {
                target: BanTarget::Ip(v6),
                name: "Eve".into(),
                at: 2,
            },
        ])),
        Server(S::Page {
            channel: ChannelId(1),
            before: 3,
            chats: vec![chat(2)],
            start: true,
        }),
        Server(S::Silenced {
            id: id(3),
            silenced: false,
        }),
        Server(S::Invites(vec![
            InviteInfo {
                token: Token([4; 16]),
                by: Some(id(2)),
                admin: false,
                expires: Some(1),
            },
            InviteInfo {
                token: Token([5; 16]),
                by: None,
                admin: true,
                expires: None,
            },
        ])),
        Server(S::Shares(vec![share_info()])),
        Req(BlobReq::Get(hash(1))),
        Req(BlobReq::Put {
            hash: hash(1),
            size: 70_000,
        }),
        Req(BlobReq::Data(vec![5; 300])),
        Reply(BlobReply::Found { size: 300 }),
        Reply(BlobReply::Missing),
        Reply(BlobReply::Data(vec![6; 3])),
        Reply(BlobReply::Stored),
        Reply(BlobReply::Refused(BlobRefusal::WrongHash)),
    ];
    use CloseReason as R;
    for reason in [
        R::Replaced,
        R::BadName,
        R::Full,
        R::TooSlow,
        R::BadMessage,
        R::NotMember,
        R::BadInvite,
        R::Removed,
        R::Banned,
        R::Kicked,
    ] {
        out.push(Server(S::Closed(reason)));
    }
    use Denied as D;
    for denied in [
        D::NotAdmin,
        D::LastAdmin,
        D::NotMember,
        D::TooManyInvites,
        D::NoImage,
        D::RelayBusy,
        D::Yourself,
        D::NoAddress,
        D::TooManyBans,
        D::NoChannel,
        D::LastChannel,
        D::TooManyChannels,
        D::ChannelTaken,
        D::NotOnline,
    ] {
        out.push(Server(S::Denied(denied)));
    }
    out.push(Server(S::InviteDenied(D::TooManyInvites)));
    for refusal in [
        ShareRefusal::TooManyShares,
        ShareRefusal::TooManyWatchers(ShareId(1)),
        ShareRefusal::NotSharing(ShareId(1)),
        ShareRefusal::CannotDecode(ShareId(1)),
    ] {
        out.push(Server(S::ShareRefused(refusal)));
    }
    let mut named = Vec::new();
    for sample in out {
        let n = named
            .iter()
            .filter(|(_, s): &&(String, Sample)| s.root() == sample.root())
            .count();
        named.push((format!("{}.{n}", sample.root()), sample));
    }
    named
}

/// The indices of `root`'s variants at `rev`, from its schema.
fn variants(root: &str, rev: u16) -> BTreeSet<u32> {
    let text = schema_text(rev);
    let head = format!("{root} = enum\n");
    let body = &text[text.find(&head).expect("a root enum") + head.len()..];
    body.lines()
        .take_while(|l| l.starts_with(' '))
        .filter_map(|l| l.strip_prefix("  ")?.split(' ').next()?.parse().ok())
        .collect()
}

#[test]
fn the_samples_hold_every_variant_of_every_root() {
    let samples = samples();
    for root in ROOTS.map(|(name, _)| name) {
        let seen: BTreeSet<u32> = (samples.iter())
            .filter(|(_, s)| s.root() == root)
            .map(|(_, s)| {
                Reader {
                    buf: &s.wire(1).unwrap(),
                    rev: 1,
                }
                .variant()
                .unwrap()
            })
            .collect();
        assert_eq!(seen, variants(root, 1), "{root}");
    }
}

#[test]
fn a_color_off_the_palette_does_not_decode() {
    assert_eq!(from_slice::<Color>(&[9], 1), Ok(Color::new(9).unwrap()));
    assert_eq!(
        from_slice::<Color>(&[Color::COUNT], 1),
        Err(WireError::Bad("color off the palette"))
    );
}

/// A peer may send any address in a target; it reads as the ban of it,
/// so an unban of an address in a banned /64 finds that ban.
#[test]
fn a_ban_target_from_the_wire_reads_as_its_ban() {
    for ip in ["2001:db8:1:2:aaaa::1", "::ffff:203.0.113.7", "203.0.113.7"] {
        let ip: IpAddr = ip.parse().unwrap();
        let bytes = to_vec(&BanTarget::Ip(ip), 1).unwrap();
        assert_eq!(from_slice(&bytes, 1), Ok(BanTarget::ip(ip)), "{ip}");
    }
}

#[test]
fn bytes_past_the_value_are_refused() {
    let mut bytes = to_vec(&ClientMsg::Ping, 1).unwrap();
    bytes.push(0);
    assert_eq!(from_slice::<ClientMsg>(&bytes, 1), Err(WireError::Trailing));
    assert_eq!(from_slice::<ClientMsg>(&[], 1), Err(WireError::End));
}

type Root = (&'static str, fn(&mut Schema) -> String);

const ROOTS: [Root; 5] = [
    ("Open", <Open as Wire>::schema),
    ("ClientMsg", <ClientMsg as Wire>::schema),
    ("ServerMsg", <ServerMsg as Wire>::schema),
    ("BlobReq", <BlobReq as Wire>::schema),
    ("BlobReply", <BlobReply as Wire>::schema),
];

fn schema(rev: u16) -> Schema {
    let mut s = Schema::new(rev);
    for (_, root) in ROOTS {
        root(&mut s);
    }
    s
}

fn schema_text(rev: u16) -> String {
    schema(rev).text()
}

// ---- The lock file and the corpus ------------------------------------

/// A file of one section per revision the window holds, `rev N` and its
/// lines. A released revision never changes; `WIRE_LOCK=update` rewrites
/// the others.
struct Frozen {
    path: &'static str,
    head: &'static str,
}

const LOCK: Frozen = Frozen {
    path: concat!(env!("CARGO_MANIFEST_DIR"), "/wire.lock"),
    head: "\
# The layout of every message at each wire revision that the window holds.
# `cargo test -p howl-proto` checks it, and a released revision never
# changes. Until its release, `WIRE_LOCK=update cargo test -p howl-proto`
# rewrites the newest one.
",
};

const CORPUS: Frozen = Frozen {
    path: concat!(env!("CARGO_MANIFEST_DIR"), "/wire.corpus"),
    head: "\
# The bytes of a sample of every message variant at each wire revision
# that the window holds, in hex: revision 1 has the bytes postcard gives
# the same types. `cargo test -p howl-proto` checks them as it checks
# wire.lock.
",
};

impl Frozen {
    fn parse(&self) -> Vec<(u16, String)> {
        let text = std::fs::read_to_string(self.path).unwrap_or_default();
        let mut sections: Vec<(u16, String)> = Vec::new();
        for line in text.lines() {
            if let Some(rev) = line.strip_prefix("rev ") {
                sections.push((rev.parse().expect("a revision number"), String::new()));
            } else if let Some((_, body)) = sections.last_mut()
                && !line.is_empty()
                && !line.starts_with('#')
            {
                *body += line;
                *body += "\n";
            }
        }
        sections
    }

    /// The errors of the file against `now`, each revision's text; with
    /// `WIRE_LOCK=update` and no error, rewrites the file.
    fn check(&self, now: impl Fn(u16) -> String) -> Vec<String> {
        let update = std::env::var("WIRE_LOCK").as_deref() == Ok("update");
        let name = self.path.rsplit('/').next().unwrap();
        let old = self.parse();
        let mut errors = Vec::new();
        for (rev, _) in &old {
            if !(MIN_PEER_REV..=WIRE_REV).contains(rev) {
                errors.push(format!(
                    "{name} holds revision {rev}, outside {MIN_PEER_REV}..={WIRE_REV}: \
                     drop it, and the gates that name it"
                ));
            }
        }
        let mut sections = Vec::new();
        for rev in MIN_PEER_REV..=WIRE_REV {
            let now = now(rev);
            match old.iter().find(|(r, _)| *r == rev) {
                Some((_, body)) if *body == now => {}
                Some((_, body)) if update && !released(rev) => {}
                Some((_, body)) => errors.push(format!(
                    "{name}: revision {rev}{} changed:\n{}",
                    if released(rev) {
                        ", which a release speaks,"
                    } else {
                        " (WIRE_LOCK=update takes it)"
                    },
                    diff(body, &now)
                )),
                None if update => {}
                None => errors.push(format!(
                    "{name} has no revision {rev}: WIRE_LOCK=update writes it"
                )),
            }
            sections.push((rev, now));
        }
        if update && errors.is_empty() {
            let mut text = self.head.to_string();
            for (rev, body) in sections {
                text += &format!("\nrev {rev}\n{body}");
            }
            std::fs::write(self.path, text).unwrap();
        }
        errors
    }
}

/// The lines only one side has, by a longest common subsequence, each
/// under the type it is in.
fn diff(old: &str, new: &str) -> String {
    let (a, b): (Vec<_>, Vec<_>) = (old.lines().collect(), new.lines().collect());
    let mut l = vec![vec![0u16; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            l[i][j] = if a[i] == b[j] {
                l[i + 1][j + 1] + 1
            } else {
                l[i + 1][j].max(l[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, String::new());
    let (mut ty, mut shown) = ("", "");
    while i < a.len() || j < b.len() {
        let line;
        if i < a.len() && j < b.len() && a[i] == b[j] {
            if !a[i].starts_with(' ') {
                ty = a[i];
            }
            (i, j) = (i + 1, j + 1);
            continue;
        } else if i < a.len() && (j == b.len() || l[i + 1][j] >= l[i][j + 1]) {
            line = format!("- {}\n", a[i]);
            i += 1;
        } else {
            line = format!("+ {}\n", b[j]);
            j += 1;
        }
        if shown != ty {
            out += &format!("  {ty}\n");
            shown = ty;
        }
        out += &line;
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Each sample's bytes at `rev`, and that they read back as the sample.
/// A sample of a variant the revision lacks has none.
fn corpus_text(rev: u16) -> String {
    let mut text = String::new();
    for (name, sample) in samples() {
        match sample.wire(rev) {
            Ok(bytes) => {
                assert_eq!(sample.read(&bytes, rev), Ok(sample), "{name}");
                text += &format!("{name} {}\n", hex(&bytes));
            }
            Err(WireError::NotInRev { .. }) => {}
            Err(e) => panic!("{name}: {e}"),
        }
    }
    text
}

#[test]
fn the_wire_lock_and_corpus_hold() {
    let mut errors = LOCK.check(schema_text);
    for rev in MIN_PEER_REV..=WIRE_REV {
        errors.extend(schema(rev).gates_past(WIRE_REV));
    }
    let next = WIRE_REV + 1;
    let past = diff(&schema_text(WIRE_REV), &schema_text(next));
    if !past.is_empty() {
        errors.push(format!(
            "a gate names revision {next}, past WIRE_REV:\n{past}"
        ));
    }
    errors.extend(CORPUS.check(corpus_text));
    assert!(errors.is_empty(), "\n{}", errors.join("\n"));
    the_corpus_reads_as_the_samples();
}

#[test]
fn gates_past_catches_gates_two_revisions_ahead() {
    #[derive(Wire)]
    struct Boxed {
        #[wire(until = 3)]
        old: u8,
        #[wire(since = 3)]
        future: u8,
    }

    #[derive(Wire)]
    enum Choice {
        Always,
        #[wire(since = 3)]
        Later {
            #[wire(until = 4)]
            detail: u8,
        },
    }

    #[derive(Wire)]
    struct Root {
        boxed: Boxed,
        choice: Choice,
    }

    let mut s = Schema::new(1);
    Root::schema(&mut s);
    assert_eq!(
        s.gates_past(1),
        vec![
            "Boxed.old: #[wire(until = 3)] is past WIRE_REV 1",
            "Boxed.future: #[wire(since = 3)] is past WIRE_REV 1",
            "Choice.Later: #[wire(since = 3)] is past WIRE_REV 1",
            "Choice.Later.detail: #[wire(until = 4)] is past WIRE_REV 1",
        ]
    );
    assert_eq!(
        s.gates_past(3),
        vec!["Choice.Later.detail: #[wire(until = 4)] is past WIRE_REV 3"]
    );
    assert!(s.gates_past(4).is_empty());
}

#[test]
fn gates_past_across_window_catches_nested_type_under_removed_field() {
    #[derive(Default, Wire)]
    struct OldSub {
        #[wire(until = 4)]
        legacy: u8,
    }

    #[derive(Wire)]
    struct Root {
        #[wire(until = 2)]
        old: OldSub,
    }

    // At rev 2 alone, `old` is skipped so `OldSub` is not traversed.
    let mut s2 = Schema::new(2);
    Root::schema(&mut s2);
    assert!(s2.gates_past(2).is_empty());

    // Checking the supported window 1..=2 catches `OldSub.legacy` at rev 1.
    let mut found = Vec::new();
    for rev in 1..=2 {
        let mut s = Schema::new(rev);
        Root::schema(&mut s);
        found.extend(s.gates_past(2));
    }
    assert_eq!(
        found,
        vec!["OldSub.legacy: #[wire(until = 4)] is past WIRE_REV 2"]
    );
}

/// The corpus, read with this build's code: what the bytes of each
/// revision mean never changes. After the check, as an update rewrites
/// the file.
fn the_corpus_reads_as_the_samples() {
    let samples = samples();
    for (rev, body) in CORPUS.parse() {
        for line in body.lines() {
            let (name, bytes) = line.split_once(' ').unwrap();
            let bytes: Vec<u8> = (0..bytes.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&bytes[i..i + 2], 16).unwrap())
                .collect();
            let (_, sample) = samples.iter().find(|(n, _)| n == name).unwrap();
            assert_eq!(sample.read(&bytes, rev).as_ref(), Ok(sample), "{name}");
        }
    }
}

// ---- Mixed revisions: a test-only schema ------------------------------

/// The code a revision-1 peer runs.
mod v1 {
    use crate::wire::Wire;

    #[derive(Clone, Debug, PartialEq, Wire)]
    pub enum Msg {
        Hello(Hello),
        Bye,
    }

    #[derive(Clone, Debug, PartialEq, Wire)]
    pub struct Hello {
        pub name: String,
        pub items: Vec<Item>,
        pub legacy: u8,
    }

    #[derive(Clone, Debug, PartialEq, Wire)]
    pub enum Item {
        Text(String),
        Mark { kind: Kind },
    }

    #[derive(Clone, Debug, PartialEq, Wire)]
    pub enum Kind {
        Plain,
        Bold,
    }
}

/// The same types grown in revision 2: a field added, a field removed, a
/// message added, a nested variant added and a nested enum value added.
mod v2 {
    use crate::wire::Wire;

    #[derive(Clone, Debug, PartialEq, Wire)]
    pub enum Msg {
        Hello(Hello),
        Bye,
        #[wire(since = 2)]
        Wave(u8),
    }

    #[derive(Clone, Debug, PartialEq, Wire)]
    pub struct Hello {
        pub name: String,
        #[wire(since = 2)]
        pub avatar: Option<u32>,
        pub items: Vec<Item>,
        #[wire(until = 2)]
        pub legacy: u8,
    }

    #[derive(Clone, Debug, PartialEq, Wire)]
    pub enum Item {
        Text(String),
        Mark {
            kind: Kind,
        },
        #[wire(since = 2)]
        Image(u32),
    }

    #[derive(Clone, Debug, PartialEq, Wire)]
    pub enum Kind {
        Plain,
        Bold,
        #[wire(since = 2)]
        Italic,
    }
}

fn hello1() -> v1::Msg {
    v1::Msg::Hello(v1::Hello {
        name: "Ann".into(),
        items: vec![
            v1::Item::Text("hi".into()),
            v1::Item::Mark {
                kind: v1::Kind::Bold,
            },
        ],
        legacy: 3,
    })
}

fn hello2(avatar: Option<u32>, legacy: u8) -> v2::Msg {
    v2::Msg::Hello(v2::Hello {
        name: "Ann".into(),
        avatar,
        items: vec![
            v2::Item::Text("hi".into()),
            v2::Item::Mark {
                kind: v2::Kind::Bold,
            },
        ],
        legacy,
    })
}

#[test]
fn a_new_peer_talks_to_an_old_one_at_revision_1() {
    // New to old: the new field stays home, the removed one still goes.
    let bytes = to_vec(&hello2(Some(7), 3), 1).unwrap();
    assert_eq!(from_slice::<v1::Msg>(&bytes, 1).unwrap(), hello1());
    // Old to new: the new field takes its default.
    let bytes = to_vec(&hello1(), 1).unwrap();
    assert_eq!(from_slice::<v2::Msg>(&bytes, 1).unwrap(), hello2(None, 3));
    // The new code lays out revision 1 as the old code did.
    assert_eq!(schema_of::<v2::Msg>(1), schema_of::<v1::Msg>(1));
}

#[test]
fn new_peers_talk_at_revision_2() {
    // The removed field is off the wire, so it decodes as its default.
    let sent = hello2(Some(7), 0);
    let bytes = to_vec(&sent, 2).unwrap();
    assert_eq!(from_slice::<v2::Msg>(&bytes, 2).unwrap(), sent);
    let wave = v2::Msg::Wave(1);
    assert_eq!(
        from_slice::<v2::Msg>(&to_vec(&wave, 2).unwrap(), 2).unwrap(),
        wave
    );
    let mut grown = hello2(None, 0);
    if let v2::Msg::Hello(h) = &mut grown {
        h.items.push(v2::Item::Image(4));
        h.items.push(v2::Item::Mark {
            kind: v2::Kind::Italic,
        });
    }
    assert_eq!(
        from_slice::<v2::Msg>(&to_vec(&grown, 2).unwrap(), 2).unwrap(),
        grown
    );
}

#[test]
fn a_revision_2_value_does_not_encode_at_revision_1() {
    let refused = |ty, variant| {
        Err(WireError::NotInRev {
            ty,
            variant,
            rev: 1,
        })
    };
    assert_eq!(to_vec(&v2::Msg::Wave(1), 1), refused("Msg", "Wave"));
    let mut nested = hello2(None, 0);
    if let v2::Msg::Hello(h) = &mut nested {
        h.items.push(v2::Item::Mark {
            kind: v2::Kind::Italic,
        });
    }
    assert_eq!(to_vec(&nested, 1), refused("Kind", "Italic"));
}

#[test]
fn an_unknown_variant_names_its_type() {
    // A sender that skips the revision: the old peer can drop the frame.
    let bytes = to_vec(&v2::Msg::Wave(1), 2).unwrap();
    let unknown = WireError::UnknownVariant {
        ty: "Msg",
        index: 2,
    };
    assert_eq!(from_slice::<v1::Msg>(&bytes, 1), Err(unknown.clone()));
    assert_eq!(from_slice::<v2::Msg>(&bytes, 1), Err(unknown));
}

fn schema_of<T: Wire>(rev: u16) -> String {
    let mut s = Schema::new(rev);
    T::schema(&mut s);
    s.text()
}

#[test]
fn the_schema_shows_each_revision() {
    assert_eq!(
        schema_of::<v2::Msg>(2),
        "\
Hello = struct
  name: String
  avatar: Option<u32>
  items: Vec<Item>
Item = enum
  0 Text
    0: String
  1 Mark
    kind: Kind
  2 Image
    0: u32
Kind = enum
  0 Plain
  1 Bold
  2 Italic
Msg = enum
  0 Hello
    0: Hello
  1 Bye
  2 Wave
    0: u8
"
    );
}

fn share_info() -> ShareInfo {
    ShareInfo {
        id: ShareId(u64::MAX),
        user: id(5),
        channel: ChannelId(300),
        kind: ShareKind::Window,
        started: 1_765_000_000_000,
        paused: false,
        full: true,
    }
}
