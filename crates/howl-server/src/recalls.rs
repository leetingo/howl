//! The newest messages recalled, which the hub keeps: what a login hears of
//! the recalls it missed, and what stops a message sent again after its
//! recall.

use std::collections::VecDeque;

use howl_proto::{KEPT_RECALLS, Posted, Recall, SayId, ServerMsg, UserId};

#[derive(Default)]
pub struct Recalls {
    /// At most `KEPT_RECALLS`, oldest recall first, each with its number and
    /// the message as the chat keeps it.
    kept: VecDeque<(u64, Posted)>,
    /// The number of the newest recall not in `kept`; 0 while it holds all.
    left_out: u64,
}

impl Recalls {
    /// Adds the recall numbered `number`, above every one added.
    pub fn add(&mut self, number: u64, posted: Posted) {
        self.kept.push_back((number, posted));
        if self.kept.len() > KEPT_RECALLS
            && let Some((number, _)) = self.kept.pop_front()
        {
            self.left_out = number;
        }
    }

    /// The message `say_id` of `from`, if it was recalled lately.
    pub fn said(&self, from: UserId, say_id: SayId) -> Option<&Posted> {
        let mut newest = self.kept.iter().rev().map(|(_, p)| p);
        newest.find(|p| p.chat.from == from && p.chat.say_id == say_id)
    }

    /// Takes from `posted`, which the disk may have read before a recall
    /// landed, what that recall took: `None` when it is itself recalled.
    pub fn settle(&self, mut posted: Posted) -> Option<Posted> {
        let recalled = |seq| self.kept.iter().any(|(_, p)| p.chat.seq == seq);
        if recalled(posted.chat.seq) {
            return None;
        }
        if let Some(quote) = &mut posted.chat.reply
            && recalled(quote.seq)
        {
            quote.said = None;
        }
        Some(posted)
    }

    /// What a login hears that knows the recalls up to the number `known`;
    /// `None` when that is all of them.
    pub fn after(&self, known: u64) -> Option<ServerMsg> {
        let newest = self.kept.back().map(|(number, _)| *number)?;
        if newest <= known {
            return None;
        }
        let cut = known < self.left_out;
        let missed = self
            .kept
            .iter()
            .filter(|(number, _)| !cut && *number > known);
        Some(ServerMsg::Recalled {
            recalls: missed.filter_map(|(_, p)| recall(p)).collect(),
            newest,
            cut,
        })
    }
}

/// What everyone hears of `posted`, once recalled.
pub fn recall(posted: &Posted) -> Option<Recall> {
    Some(Recall {
        channel: posted.channel,
        seq: posted.chat.seq,
        by: posted.chat.recalled?,
    })
}

#[cfg(test)]
mod tests {
    use howl_proto::{ChannelId, Chat, Color, RecalledBy};

    use super::*;

    fn posted(seq: u64) -> Posted {
        Posted {
            channel: ChannelId(1),
            chat: Chat {
                seq,
                from: UserId([1; 32]),
                say_id: SayId([0; 6]),
                name: "Ann".into(),
                color: Color::default(),
                at: 0,
                text: String::new(),
                mentions: Vec::new(),
                image: None,
                file: None,
                bot: false,
                command: None,
                reply: None,
                recalled: Some(RecalledBy::Author),
            },
        }
    }

    /// A login hears of each recall after the last one it knows, or, once
    /// more were made than the server keeps, that some are missing.
    #[test]
    fn a_login_that_missed_more_than_the_server_keeps_is_told_so() {
        let mut recalls = Recalls::default();
        assert_eq!(recalls.after(0), None);
        // The recall of the message n has the number 1000 + n.
        let last = 2 + KEPT_RECALLS as u64;
        for n in 1..=last {
            recalls.add(1000 + n, posted(n));
        }
        let heard = |known| match recalls.after(known)? {
            ServerMsg::Recalled {
                recalls,
                newest,
                cut,
            } => {
                assert_eq!(newest, 1000 + last);
                Some((recalls.len(), recalls.first().map(|r| r.seq), cut))
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(heard(0), Some((0, None, true)));
        assert_eq!(heard(1001), Some((0, None, true)), "the second is gone");
        assert_eq!(heard(1002), Some((KEPT_RECALLS, Some(3), false)));
        assert_eq!(heard(1000 + last - 1), Some((1, Some(last), false)));
        assert_eq!(heard(1000 + last), None);
    }
}
