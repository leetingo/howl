//! The chat of one client against a server that keeps one list of lines,
//! in random runs of what users, the network and the server's disk do. One
//! rule holds for every order of events: no chat shown ever has a gap, and
//! each is whole once nothing is on its way.

use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, set_hook, take_hook};

use howl_proto::{PAGE, PRESENCE_LINES, PRESENCE_REV, Presence, Spot};

use super::*;

const BOB: UserId = UserId([2; 32]);

/// Each of four past faults, put back, fails ten of these or more. Twice as
/// many would take a debug build a minute on a slow machine.
const RUNS: u64 = 1000;

#[derive(Clone, Copy, Debug)]
enum Op {
    BobSays(ChannelId),
    /// Bob goes from Lobby to Side and back.
    BobMoves,
    Say,
    Resend,
    View(Option<ChannelId>),
    Join(ChannelId),
    Older,
    Read,
    /// The server takes the client's next message.
    Up,
    /// The client takes the server's next message.
    Down,
    /// The server's disk answers the oldest page asked for.
    Disk,
    Drop,
    /// As `Drop`, and Bob moves so often meanwhile that no page holds it.
    Away,
    Dial,
    Restart,
}

struct Sim {
    /// Taken only to start again with its store.
    t: Option<T>,
    /// The link that is up; `up`, `down` and `disk` are its.
    link: Option<u64>,
    up: VecDeque<ClientMsg>,
    down: VecDeque<ServerMsg>,
    disk: VecDeque<(ChannelId, u64)>,
    /// The link dialed, and the channel it asks for.
    dialed: Option<(u64, Option<ChannelId>)>,
    /// The wire revision the server speaks.
    rev: u16,
    /// The server's lines: `Chat` and, from `PRESENCE_REV` on, `Presence`.
    log: Vec<ServerMsg>,
    read: HashMap<ChannelId, u64>,
    here: ChannelId,
    /// How many messages the user wrote: each says its number.
    mine: u64,
}

/// The channel and the seq of a line, and whether it is a message.
fn at(row: &ServerMsg) -> (ChannelId, u64, bool) {
    match row {
        ServerMsg::Chat { channel, chat } => (*channel, chat.seq, true),
        ServerMsg::Presence { channel, presence } => (*channel, presence.seq, false),
        _ => unreachable!(),
    }
}

impl Sim {
    fn new(rev: u16) -> Self {
        let mut sim = Self {
            t: Some(T::new()),
            link: None,
            up: VecDeque::new(),
            down: VecDeque::new(),
            disk: VecDeque::new(),
            dialed: None,
            rev,
            log: Vec::new(),
            read: HashMap::new(),
            here: LOBBY,
            mine: 0,
        };
        sim.act(Action::Connect(A));
        sim.step(Op::Dial);
        sim
    }

    fn t(&mut self) -> &mut T {
        self.t.as_mut().unwrap()
    }

    fn act(&mut self, action: Action) {
        let out = self.t().act(action);
        self.take(out);
    }

    /// Ends a step of the client, which asked for `out`.
    fn take(&mut self, out: Vec<Out>) {
        for out in out {
            match out {
                Out::Dial { link, channel, .. } => self.dialed = Some((link, channel)),
                Out::Send(_, msg) if self.link.is_some() => self.up.push_back(msg),
                _ => {}
            }
        }
        self.no_gap();
    }

    fn event(&mut self, event: LinkEvent) {
        let link = self.link.unwrap();
        let out = self.t().event(A, link, event);
        self.take(out);
    }

    /// The seqs of the lines of `channel`, of messages alone or of both
    /// kinds.
    fn seqs(&self, channel: ChannelId, all: bool) -> impl Iterator<Item = u64> + '_ {
        let rows = self.log.iter().map(at);
        rows.filter(move |(c, _, said)| *c == channel && (all || *said))
            .map(|(_, seq, _)| seq)
    }

    fn post(&mut self, row: ServerMsg) {
        if self.link.is_some() {
            self.down.push_back(row.clone());
        }
        self.log.push(row);
    }

    fn next_seq(&self) -> u64 {
        self.log.last().map_or(0, |row| at(row).1) + 1
    }

    fn said(&mut self, channel: ChannelId, from: UserId, say_id: SayId, text: &str) {
        let seq = self.next_seq();
        let chat = howl_proto::Chat {
            say_id,
            ..chat(from, seq, text)
        };
        self.post(ServerMsg::Chat { channel, chat });
    }

    /// A move shows in both channels.
    fn moved(&mut self, user: UserId, from: ChannelId, to: ChannelId) {
        let spot = |channel| {
            let voice = true;
            Some(Spot { channel, voice })
        };
        for channel in [from, to] {
            let seq = self.next_seq();
            let presence = Presence {
                seq,
                user,
                name: "x".into(),
                color: Color::default(),
                at: seq,
                from: spot(from),
                to: spot(to),
            };
            if self.rev >= PRESENCE_REV {
                self.post(ServerMsg::Presence { channel, presence });
            }
        }
    }

    /// The newest lines before `before`, and whether they are all: they
    /// end where either kind has as many as one message holds.
    fn lines(
        &self,
        channel: ChannelId,
        before: u64,
    ) -> (Vec<howl_proto::Chat>, Vec<Presence>, bool) {
        let (mut chats, mut events) = (VecDeque::new(), VecDeque::new());
        let mut rows = self.log.iter().rev();
        let start = rows.all(|row| {
            let (of, seq, said) = at(row);
            if of != channel || seq >= before {
                return true;
            }
            let full = match said {
                true => chats.len() == PAGE,
                false => events.len() == PRESENCE_LINES,
            };
            match row.clone() {
                _ if full => {}
                ServerMsg::Chat { chat, .. } => chats.push_front(chat),
                ServerMsg::Presence { presence, .. } => events.push_front(presence),
                _ => {}
            }
            !full
        });
        (chats.into(), events.into(), start)
    }

    fn history(&mut self) {
        let channel = self.here;
        let (chats, events, _) = self.lines(channel, u64::MAX);
        self.down.push_back(ServerMsg::History {
            channel,
            chats,
            events,
        });
    }

    fn unread(&mut self) {
        let of = |channel| ChannelRead {
            channel,
            last: self.seqs(channel, false).last().unwrap_or(0),
            read: self.read.get(&channel).copied().unwrap_or(0),
            tail: self.seqs(channel, true).last().unwrap_or(0),
        };
        let channels = vec![of(LOBBY), of(SIDE)];
        let mentions = Vec::new();
        self.down
            .push_back(ServerMsg::Unread { channels, mentions });
    }

    /// The server takes `msg`.
    fn serve(&mut self, msg: ClientMsg) {
        match msg {
            ClientMsg::Move(to) => {
                let from = std::mem::replace(&mut self.here, to);
                self.down.push_back(moved_by(to, None));
                if from != to {
                    self.history();
                    self.moved(ME, from, to);
                }
            }
            ClientMsg::Page { channel, before } => self.disk.push_back((channel, before)),
            ClientMsg::Read { channel, seq } => {
                let last = self.seqs(channel, false).last().unwrap_or(0);
                let read = self.read.entry(channel).or_default();
                *read = seq.min(last).max(*read);
            }
            ClientMsg::Say {
                say_id,
                text,
                channel,
                ..
            } => {
                // One said again is kept once. The real server knows it only
                // among its channel's last `HISTORY`.
                let had = |row: &&ServerMsg| match row {
                    ServerMsg::Chat { chat, .. } => chat.say_id == say_id,
                    _ => false,
                };
                if let Some(first) = self.log.iter().find(had) {
                    return self.down.push_back(first.clone());
                }
                let channel = channel.unwrap_or(self.here);
                self.said(channel, ME, say_id, &text);
                self.read.insert(channel, self.next_seq() - 1);
            }
            _ => {}
        }
    }

    fn step(&mut self, op: Op) {
        match op {
            Op::BobSays(channel) => self.said(channel, BOB, ANY, "bob"),
            Op::BobMoves => {
                self.moved(BOB, LOBBY, SIDE);
                self.moved(BOB, SIDE, LOBBY);
            }
            Op::Say => {
                if let Some(chat) = self.t().chat(A) {
                    let text = (self.mine + 1).to_string();
                    let kept = self.t().m.say(A, chat.channel, &text, None, None);
                    self.mine += u64::from(kept.is_ok());
                    let out = self.t().step();
                    self.take(out);
                }
            }
            Op::Resend => {
                let said = self.t().chat(A).into_iter().flat_map(|c| c.messages);
                let failed = said.filter(|m| m.delivery == Delivery::Failed);
                if let Some(id) = failed.map(|m| m.id).min() {
                    let out = self.t().resend(id);
                    self.take(out);
                }
            }
            Op::View(channel) => self.act(Action::ViewChat { server: A, channel }),
            Op::Join(channel) => self.act(Action::Join { server: A, channel }),
            Op::Older => self.act(Action::Older(A)),
            Op::Read => {
                if let Some(chat) = self.t().chat(A) {
                    self.act(Action::Read {
                        server: A,
                        channel: chat.channel,
                        seq: u64::MAX,
                    });
                }
            }
            Op::Up => {
                if let Some(msg) = self.up.pop_front() {
                    self.serve(msg);
                }
            }
            Op::Down => {
                if let Some(msg) = self.down.pop_front() {
                    self.event(LinkEvent::Msg(msg));
                }
            }
            Op::Disk => {
                if let Some((channel, before)) = self.disk.pop_front() {
                    let (chats, events, start) = self.lines(channel, before);
                    self.down.push_back(ServerMsg::Page {
                        channel,
                        before,
                        chats,
                        start,
                        events,
                    });
                }
            }
            Op::Drop if self.link.is_some() => {
                self.event(LinkEvent::Lost(Failure::Dropped));
                self.hang();
            }
            Op::Drop => {}
            Op::Away => {
                self.step(Op::Drop);
                for _ in 0..=PRESENCE_LINES / 2 {
                    self.step(Op::BobMoves);
                }
            }
            Op::Dial if self.link.is_none() => self.dial(),
            Op::Dial => {}
            Op::Restart => {
                self.hang();
                self.t = self.t.take().map(|t| T::with(t.store));
                self.act(Action::Connect(A));
                self.dialed = Some((self.t().link(A), None));
                self.dial();
            }
        }
    }

    fn hang(&mut self) {
        self.link = None;
        self.up.clear();
        self.down.clear();
        self.disk.clear();
    }

    fn dial(&mut self) {
        if self.dialed.is_none() {
            let out = self.t().retry(A);
            self.take(out);
        }
        let (link, asked) = self.dialed.take().unwrap();
        self.link = Some(link);
        let asked = asked.filter(|_| self.rev >= PRESENCE_REV);
        self.here = asked.unwrap_or(LOBBY);
        let mut hello = at_rev(welcome_of(ME), self.rev);
        if let LinkEvent::Welcome { users, .. } = &mut hello {
            users[0].channel = self.here;
        }
        self.event(hello);
        self.history();
        self.unread();
    }

    /// Between the oldest line shown and the newest, none is left out and
    /// none is there twice.
    fn no_gap(&mut self) {
        let Some(chat) = self.t().chat(A) else {
            return;
        };
        let held = shown(&chat);
        if let (Some(first), Some(last)) = (held.first(), held.last()) {
            let all = self.seqs(chat.channel, true);
            let all: Vec<_> = all.filter(|s| (first..=last).contains(&s)).collect();
            assert_eq!(held, all, "a gap, or a line twice");
        }
    }

    /// Until nothing is on its way.
    fn settle(&mut self) {
        self.step(Op::Dial);
        for _ in 0..10_000 {
            if self.up.is_empty() && self.down.is_empty() && self.disk.is_empty() {
                let out = self.t().pass(READ_GAP);
                self.take(out);
                if self.up.is_empty() {
                    return;
                }
            }
            self.step(Op::Up);
            self.step(Op::Disk);
            self.step(Op::Down);
        }
        panic!("the client never stops asking");
    }

    fn whole(&mut self) {
        self.settle();
        let mut mine = Vec::new();
        for channel in [LOBBY, SIDE] {
            self.step(Op::View(Some(channel)));
            self.settle();
            // What shows with no scroll: a page, or what many presence
            // lines leave of one.
            let chat = self.t().chat(A).unwrap();
            let said: Vec<_> = self.seqs(channel, false).collect();
            let seqs: Vec<_> = chat.messages.iter().filter_map(|m| m.seq).collect();
            assert!(said.ends_with(&seqs), "{seqs:?} of {said:?}");
            let page = said.len().min(PAGE);
            assert!(seqs.len() >= page || chat.events.len() >= PRESENCE_LINES);
            let last = said.last().copied().unwrap_or(0);
            let unread = self.read.get(&channel).copied().unwrap_or(0) < last;
            let room = self.t().room(A);
            assert_eq!(room.channel(channel).unwrap().unread, unread);
            // And as the user scrolls back.
            for _ in 0..200 {
                if self.t().chat(A).unwrap().older == Older::Start {
                    break;
                }
                self.step(Op::Older);
                self.settle();
            }
            let chat = self.t().chat(A).unwrap();
            assert_eq!(chat.older, Older::Start);
            let all: Vec<_> = self.seqs(channel, true).collect();
            assert_eq!(shown(&chat), all);
            let sending = |m: &Message| m.delivery == Delivery::Sending;
            assert!(!chat.messages.iter().any(sending));
            let said = chat.messages.iter().filter(|m| m.author == ME);
            mine.extend(said.map(|m| m.text.parse::<u64>().unwrap()));
        }
        mine.sort_unstable();
        assert!(
            mine.into_iter().eq(1..=self.mine),
            "each once, sent or failed"
        );
    }
}

/// The seqs of the lines shown, of both kinds.
fn shown(chat: &Chat) -> Vec<u64> {
    let said = chat.messages.iter().filter_map(|m| m.seq);
    let mut seqs: Vec<_> = said.chain(chat.events.iter().map(|e| e.seq)).collect();
    seqs.sort_unstable();
    seqs
}

/// A random operation; `below` gives a number below its argument.
fn op(mut below: impl FnMut(u64) -> u64) -> Op {
    let channel = [LOBBY, SIDE][below(2) as usize];
    match below(40) {
        0..=6 => Op::BobSays(channel),
        7 => Op::BobMoves,
        8..=9 => Op::Say,
        10 => Op::Resend,
        11 => Op::View(None),
        12..=14 => Op::View(Some(channel)),
        15..=16 => Op::Join(channel),
        17 => Op::Older,
        18 => Op::Read,
        19..=24 => Op::Up,
        25..=33 => Op::Down,
        34..=35 => Op::Disk,
        36 => [Op::Drop, Op::Away][below(2) as usize],
        37..=38 => Op::Dial,
        _ => Op::Restart,
    }
}

fn run(rev: u16, ops: &[Op]) {
    let mut sim = Sim::new(rev);
    ops.iter().for_each(|op| sim.step(*op));
    sim.whole();
}

#[test]
fn the_chat_is_whole_whatever_order_things_come_in() {
    for seed in 1..=RUNS {
        // A xorshift generator, so each run is the same every time.
        let mut n = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut below = |most| {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            (n >> 11) % most
        };
        let rev = [WIRE_REV, WIRE_REV, PRESENCE_REV - 1][below(3) as usize];
        let len = 10 + below(110);
        let mut ops: Vec<_> = (0..len).map(|_| op(&mut below)).collect();
        let fails = |ops: &[Op]| catch_unwind(|| run(rev, ops)).is_err();
        if !fails(&ops) {
            continue;
        }
        // Leaves out what the failure does not need.
        let me = std::thread::current().id();
        let hook = take_hook();
        set_hook(Box::new(move |why| {
            if std::thread::current().id() != me {
                hook(why);
            }
        }));
        let mut i = 0;
        while i < ops.len() {
            let op = ops.remove(i);
            if !fails(&ops) {
                ops.insert(i, op);
                i += 1;
            }
        }
        drop(take_hook());
        println!("seed {seed}, revision {rev}: {ops:?}");
        run(rev, &ops);
        unreachable!("it failed before");
    }
}
