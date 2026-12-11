//! What each member has read: the newest message they read in each
//! channel, and the messages after it that mention them, which a login
//! hears of in `ServerMsg::Unread`. The hub owns it, read from the database
//! at the start, so a login reads no disk.

use std::collections::{HashMap, VecDeque};

use howl_proto::{ChannelId, ChannelRead, Posted, ServerMsg, UNREAD_MENTIONS, UserId};

#[derive(Default)]
pub struct Reads {
    /// By member and channel: the seq of the newest message read. A
    /// channel without one has none read.
    marks: HashMap<UserId, HashMap<ChannelId, u64>>,
    /// By member: the newest `UNREAD_MENTIONS` messages that mention them
    /// and that they have not read, oldest first.
    mentioned: HashMap<UserId, VecDeque<Posted>>,
}

impl Reads {
    pub fn new(
        marks: HashMap<UserId, HashMap<ChannelId, u64>>,
        mentioned: HashMap<UserId, VecDeque<Posted>>,
    ) -> Self {
        Self { marks, mentioned }
    }

    pub fn mark_of(&self, user: UserId, channel: ChannelId) -> u64 {
        let marks = self.marks.get(&user);
        marks.and_then(|m| m.get(&channel)).copied().unwrap_or(0)
    }

    /// `user` has read `channel` up to `seq`. Whether that is newer than
    /// what they had read, and so must be kept.
    pub fn mark(&mut self, user: UserId, channel: ChannelId, seq: u64) -> bool {
        let mark = self
            .marks
            .entry(user)
            .or_default()
            .entry(channel)
            .or_default();
        if seq <= *mark {
            return false;
        }
        *mark = seq;
        if let Some(mentioned) = self.mentioned.get_mut(&user) {
            mentioned.retain(|p| p.channel != channel || p.chat.seq > seq);
        }
        true
    }

    /// A new message: each member it mentions but its author has it to
    /// read.
    pub fn said(&mut self, posted: &Posted) {
        let mut named: Vec<_> = posted.chat.mentions.iter().map(|m| m.user).collect();
        named.sort_unstable_by_key(|u| u.0);
        named.dedup();
        for user in named.into_iter().filter(|u| *u != posted.chat.from) {
            let mentioned = self.mentioned.entry(user).or_default();
            if mentioned.len() == UNREAD_MENTIONS {
                mentioned.pop_front();
            }
            mentioned.push_back(posted.clone());
        }
    }

    /// What a login of `user` hears: `channels`, each with the seq of its
    /// newest message, as they read them, and the mentions they have not.
    pub fn unread(&self, user: UserId, channels: &[(ChannelId, u64)]) -> ServerMsg {
        let channels = (channels.iter())
            .map(|&(channel, last)| ChannelRead {
                channel,
                last,
                read: self.mark_of(user, channel),
            })
            .collect();
        let mentions = self.mentioned.get(&user).into_iter().flatten();
        ServerMsg::Unread {
            channels,
            mentions: mentions.cloned().collect(),
        }
    }

    /// Forgets those who are no members and the channels gone.
    pub fn retain(
        &mut self,
        member: impl Fn(&UserId) -> bool,
        channel: impl Fn(ChannelId) -> bool,
    ) {
        self.marks.retain(|u, _| member(u));
        self.mentioned.retain(|u, _| member(u));
        for marks in self.marks.values_mut() {
            marks.retain(|c, _| channel(*c));
        }
        for mentioned in self.mentioned.values_mut() {
            mentioned.retain(|p| channel(p.channel));
        }
    }
}

#[cfg(test)]
mod tests {
    use howl_proto::{Chat, Color, Mention, SayId};

    use super::*;

    const LOBBY: ChannelId = ChannelId(1);
    const SIDE: ChannelId = ChannelId(2);

    fn posted(channel: ChannelId, seq: u64, from: u8, named: &[u8]) -> Posted {
        let mentions = (named.iter())
            .map(|n| Mention {
                user: UserId([*n; 32]),
                start: 0,
                end: 2,
            })
            .collect();
        Posted {
            channel,
            chat: Chat {
                seq,
                from: UserId([from; 32]),
                say_id: SayId([0; 6]),
                name: "a".into(),
                color: Color::default(),
                at: 0,
                text: "@a".into(),
                mentions,
                image: None,
                file: None,
            },
        }
    }

    /// A mention waits until its channel is read past it; the author's own
    /// never does, and only the newest `UNREAD_MENTIONS` wait.
    #[test]
    fn mentions_wait_until_read_and_only_the_newest_do() {
        let ann = UserId([1; 32]);
        let mut reads = Reads::default();
        reads.said(&posted(LOBBY, 5, 2, &[1, 1, 2]));
        reads.said(&posted(SIDE, 6, 2, &[1]));
        let unread = |reads: &Reads| match reads.unread(ann, &[(LOBBY, 6), (SIDE, 6)]) {
            ServerMsg::Unread { mentions, .. } => mentions.iter().map(|p| p.chat.seq).collect(),
            _ => Vec::new(),
        };
        assert_eq!(unread(&reads), [5, 6], "once each, the author's own none");
        assert!(reads.mark(ann, LOBBY, 5));
        assert!(!reads.mark(ann, LOBBY, 4), "never back");
        assert_eq!(unread(&reads), [6]);
        for seq in 10..10 + UNREAD_MENTIONS as u64 {
            reads.said(&posted(LOBBY, seq, 2, &[1]));
        }
        assert_eq!(unread(&reads).len(), UNREAD_MENTIONS);
        assert_eq!(unread(&reads)[0], 10, "the oldest went");
        reads.retain(|_| true, |c| c != LOBBY);
        assert_eq!(unread(&reads), Vec::<u64>::new());
    }
}
