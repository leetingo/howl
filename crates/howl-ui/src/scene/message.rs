//! What one message offers in its menu, and what a reply shows of the
//! message it answers.

use howl_client::{
    Delivery, Excerpt, ImgState, Mentioned, Message, Quote, RecalledBy, Server, ShownSticker,
    UserId,
};

use super::Phase;
use crate::language::Word;
use crate::strings;

/// The most of a quote line, and of the bar over the field, that the
/// author's name takes, so a long one never hides the words.
pub const QUOTED_NAME_MOST: f32 = 0.5;

/// What a chat's messages offer by its server alone, the same for every
/// message of the chat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChatPowers {
    pub(crate) online: bool,
    replies: bool,
    me: Option<UserId>,
}

impl ChatPowers {
    pub fn of(server: Option<&Server>) -> ChatPowers {
        let room = server.and_then(|s| s.room.as_ref());
        ChatPowers {
            online: Phase::of(server) == Phase::Online,
            replies: room.is_some_and(|r| r.replies),
            me: room.map(|r| r.me),
        }
    }

    /// Whether 重新发送 can send `m`, a failed message: only while the
    /// server is online, and only as its author. A message of an identity
    /// this device used before an import stays failed.
    pub fn resends(self, m: &Message) -> bool {
        self.online && self.me == Some(m.author)
    }
}

/// One item of a message's menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageAction {
    /// The composer's draft answers it.
    Reply,
    /// Its text to the clipboard.
    Copy,
    /// Its sticker to 我的表情.
    KeepSticker,
    /// Takes it from everyone, as its author or as an admin.
    Recall(RecalledBy),
    /// Sends a failed one again.
    Resend,
    /// Forgets a failed one.
    Discard,
}

impl MessageAction {
    pub fn label(self) -> Word {
        match self {
            MessageAction::Reply => strings::REPLY,
            MessageAction::Copy => strings::COPY,
            MessageAction::KeepSticker => strings::KEEP_STICKER,
            MessageAction::Recall(RecalledBy::Author) => strings::RECALL,
            MessageAction::Recall(RecalledBy::Admin) | MessageAction::Discard => strings::DELETE,
            MessageAction::Resend => strings::RESEND,
        }
    }

    /// What a system menu names the item by.
    pub fn id(self) -> &'static str {
        match self {
            MessageAction::Reply => "reply",
            MessageAction::Copy => "copy",
            MessageAction::KeepSticker => "keep-sticker",
            MessageAction::Recall(_) => "recall",
            MessageAction::Resend => "resend",
            MessageAction::Discard => "discard",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            MessageAction::Reply => "reply",
            MessageAction::Copy => "copy",
            MessageAction::KeepSticker => "plus",
            MessageAction::Recall(RecalledBy::Author) => "undo",
            MessageAction::Recall(RecalledBy::Admin) | MessageAction::Discard => "trash",
            MessageAction::Resend => "rotate",
        }
    }

    pub fn is_danger(self) -> bool {
        matches!(self, MessageAction::Recall(_) | MessageAction::Discard)
    }
}

/// An item of a message's menu, and whether it can run now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageItem {
    pub action: MessageAction,
    pub enabled: bool,
}

/// The menu of `m`, in the order every app shows it, for a user whose
/// 我的表情 holds `mine`. What needs the link, or a file on its way, stays in
/// it meanwhile, and cannot run.
pub fn message_menu(powers: ChatPowers, m: &Message, mine: &[ShownSticker]) -> Vec<MessageItem> {
    let item = |action, enabled| MessageItem { action, enabled };
    let copy = (!m.text.is_empty()).then_some(item(MessageAction::Copy, true));
    if m.delivery == Delivery::Failed {
        let failed = [
            item(MessageAction::Resend, powers.resends(m)),
            item(MessageAction::Discard, true),
        ];
        return copy.into_iter().chain(failed).collect();
    }
    let reply = (powers.replies && Original::of(m).is_some())
        .then_some(item(MessageAction::Reply, powers.online));
    let here = |s: &ShownSticker| matches!(s.state, ImgState::Ready(_));
    let kept = |s: &ShownSticker| mine.iter().any(|k| k.sticker.hash == s.sticker.hash);
    let keep = (m.sticker.as_ref())
        .filter(|s| s.state != ImgState::Gone && !kept(s))
        .map(|s| item(MessageAction::KeepSticker, here(s)));
    let recall = (m.may_recall).map(|by| item(MessageAction::Recall(by), powers.online));
    [reply, copy, keep, recall].into_iter().flatten().collect()
}

/// What a message without text is, in a word: 图片, 表情, or its file's
/// name.
pub(crate) fn kind_word(picture: bool, file: Option<&str>, sticker: bool) -> Option<&str> {
    if picture {
        Some(strings::IMAGE.get())
    } else if sticker {
        Some(strings::STICKER.get())
    } else {
        file
    }
}

/// What a message shows in one line away from its chat.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Said {
    pub text: String,
    pub picture: bool,
    pub file: Option<String>,
    pub sticker: bool,
}

impl Said {
    pub fn of(m: &Mentioned) -> Said {
        Said {
            text: m.text.clone(),
            picture: m.picture,
            file: m.file.clone(),
            sticker: m.sticker,
        }
    }

    /// Its text, or without one what it is.
    pub fn words(&self) -> String {
        match self.text.as_str() {
            "" => kind_word(self.picture, self.file.as_deref(), self.sticker).unwrap_or_default(),
            text => text,
        }
        .to_owned()
    }
}

/// A message a reply answers: what its quote line, and the bar over the
/// field while the user writes one, show of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Original {
    pub seq: u64,
    said: Excerpt,
}

impl Original {
    /// `m` as a reply to it shows it; `None` for one the server does not
    /// hold: not sent yet, or recalled.
    pub fn of(m: &Message) -> Option<Original> {
        let seq = m.seq.filter(|_| m.recalled.is_none())?;
        let file = m.file.as_ref().map(|f| f.name.as_str());
        let author = (m.author, m.name.clone(), m.color);
        Some(Original {
            seq,
            said: Excerpt::new(
                author,
                &m.text,
                m.image.is_some(),
                file,
                m.sticker.is_some(),
            ),
        })
    }

    /// What the core keeps of it with a draft.
    pub(crate) fn quote(&self) -> Quote {
        Quote {
            seq: self.seq,
            said: Some(self.said.clone()),
        }
    }

    /// The original of a draft's quote, as `quote` made it.
    pub(crate) fn quoted(quote: Quote) -> Option<Original> {
        let Quote { seq, said } = quote;
        said.map(|said| Original { seq, said })
    }

    pub fn name(&self) -> &str {
        &self.said.name
    }

    /// One line of it: its text, else what it is.
    pub fn words(&self) -> String {
        let Excerpt {
            text,
            picture,
            file,
            sticker,
            ..
        } = self.said.clone();
        let said = Said {
            text,
            picture,
            file,
            sticker,
        };
        said.words()
    }

    /// 回复 its author, then what it says, as a screen reader hears it.
    pub fn spoken(&self) -> String {
        strings::said(&strings::reply_to(self.name()), &self.words())
    }
}

/// The line over a reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Quoted {
    /// A press goes to it.
    Said(Original),
    Recalled,
    /// A reply still on this device to a message this device does not
    /// hold: the server quotes it once it takes the reply.
    Unknown,
}

impl Quoted {
    pub fn of(m: &Message) -> Option<Quoted> {
        let quote = m.reply.as_ref()?;
        Some(match &quote.said {
            Some(said) => Quoted::Said(Original {
                seq: quote.seq,
                said: said.clone(),
            }),
            None if m.delivery == Delivery::Sent => Quoted::Recalled,
            None => Quoted::Unknown,
        })
    }

    /// What it says, as a screen reader hears it; `None` for nothing.
    pub fn spoken(&self) -> Option<String> {
        match self {
            Quoted::Said(original) => Some(original.spoken()),
            Quoted::Recalled => Some(strings::ORIGINAL_RECALLED.get().to_owned()),
            Quoted::Unknown => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use howl_client::{Room, ServerKey, Status};

    use super::*;
    use crate::fixture::{self, ME, member};
    use crate::language::{Lang, speak_alone};

    fn server(status: Status, replies: bool) -> Server {
        let room = Room {
            me: ME,
            replies,
            ..fixture::room(vec![member(1, 1), member(2, 1)])
        };
        fixture::server(ServerKey([7; 32]), status, Some(room))
    }

    fn said(id: i64, author: u8, text: &str) -> Message {
        Message {
            text: text.into(),
            ..fixture::message(id, author)
        }
    }

    fn menu(server: &Server, m: &Message) -> Vec<(&'static str, bool)> {
        menu_with(server, m, &[])
    }

    fn menu_with(server: &Server, m: &Message, mine: &[ShownSticker]) -> Vec<(&'static str, bool)> {
        (message_menu(ChatPowers::of(Some(server)), m, mine).into_iter())
            .map(|i| (i.action.label().get(), i.enabled))
            .collect()
    }

    /// A sticker has no text to copy. It joins 我的表情 once its file is
    /// here, and not again.
    #[test]
    fn a_sticker_offers_to_join_my_set() {
        speak_alone(Lang::Zh);
        let online = server(Status::Online, true);
        let of = |state| Message {
            sticker: Some(ShownSticker {
                state,
                ..fixture::sticker(320, 200)
            }),
            may_recall: Some(RecalledBy::Author),
            ..said(3, 1, "")
        };
        let here = of(ImgState::Ready("/s.jpg".into()));
        let keep = |enabled| [("回复", true), ("添加到我的表情", enabled), ("撤回", true)];
        assert_eq!(menu(&online, &here), keep(true));
        assert_eq!(menu(&online, &of(ImgState::Loading)), keep(false));
        let without = [("回复", true), ("撤回", true)];
        assert_eq!(menu(&online, &of(ImgState::Gone)), without);
        let mine = here.sticker.clone().into_iter().collect::<Vec<_>>();
        assert_eq!(menu_with(&online, &here, &mine), without);
    }

    /// 回复, 复制, then 撤回 for this user's own or 删除 for an admin over
    /// another's, by what the core says; without the link the first and
    /// the last wait.
    #[test]
    fn a_menu_says_what_the_core_lets_the_user_do() {
        speak_alone(Lang::Zh);
        let online = server(Status::Online, true);
        let theirs = said(1, 2, "人齐了吗？");
        let own = Message {
            may_recall: Some(RecalledBy::Author),
            ..said(2, 1, "快了")
        };
        let admins = Message {
            may_recall: Some(RecalledBy::Admin),
            ..theirs.clone()
        };
        assert_eq!(menu(&online, &theirs), [("回复", true), ("复制", true)]);
        assert_eq!(
            menu(&online, &own),
            [("回复", true), ("复制", true), ("撤回", true)]
        );
        assert_eq!(
            menu(&online, &admins),
            [("回复", true), ("复制", true), ("删除", true)]
        );
        assert_eq!(
            menu(&server(Status::Off, true), &own),
            [("回复", false), ("复制", true), ("撤回", false)]
        );
        let old = server(Status::Online, false);
        assert_eq!(menu(&old, &theirs), [("复制", true)], "an older server");
        let picture = Message {
            image: Some(fixture::picture()),
            ..said(3, 2, "")
        };
        assert_eq!(menu(&online, &picture), [("回复", true)], "no text");
    }

    #[test]
    fn a_message_the_server_does_not_hold_takes_no_reply() {
        speak_alone(Lang::Zh);
        let online = server(Status::Online, true);
        let of = |delivery, author| Message {
            seq: None,
            delivery,
            ..said(-1, author, "好")
        };
        assert_eq!(
            menu(&online, &of(Delivery::Sending, 1)),
            [("复制", true)],
            "on its way"
        );
        assert_eq!(
            menu(&online, &of(Delivery::Failed, 1)),
            [("复制", true), ("重新发送", true), ("删除", true)]
        );
        assert_eq!(
            menu(&server(Status::Off, true), &of(Delivery::Failed, 1)),
            [("复制", true), ("重新发送", false), ("删除", true)]
        );
        assert_eq!(
            menu(&online, &of(Delivery::Failed, 3))[1],
            ("重新发送", false),
            "written before an import"
        );
    }

    #[test]
    fn a_quote_says_one_line_of_its_original() {
        speak_alone(Lang::Zh);
        let quoted = |original: &Message| {
            let original = Original::of(original).unwrap();
            let reply = Message {
                reply: Some(Quote {
                    seq: original.seq,
                    said: Some(original.said),
                }),
                ..said(9, 1, "来了")
            };
            Quoted::of(&reply).unwrap()
        };
        let line = |m: &Message| match quoted(m) {
            Quoted::Said(o) => (o.seq, o.name().to_owned(), o.words()),
            other => panic!("{other:?}"),
        };
        let text = said(4, 2, "\n  今晚八点\n第二行");
        assert_eq!(line(&text), (4, "m2".into(), "今晚八点".into()));
        let picture = Message {
            image: Some(fixture::picture()),
            ..said(5, 2, "")
        };
        assert_eq!(line(&picture).2, "图片");
        let sticker = Message {
            sticker: Some(fixture::sticker(320, 200)),
            ..said(6, 2, "")
        };
        assert_eq!(line(&sticker).2, "表情");
        assert_eq!(quoted(&text).spoken().unwrap(), "回复 m2：今晚八点");
        assert_eq!(Quoted::of(&text), None, "no reply");
    }

    /// The core cannot tell a reply still on this device from one whose
    /// original was recalled: only a sent one says the original is gone.
    #[test]
    fn only_a_sent_reply_says_its_original_was_recalled() {
        let reply = |delivery| Message {
            delivery,
            reply: Some(Quote { seq: 4, said: None }),
            ..said(9, 1, "来了")
        };
        let of = |delivery| Quoted::of(&reply(delivery)).unwrap();
        assert_eq!(of(Delivery::Sent), Quoted::Recalled);
        assert_eq!(of(Delivery::Sending), Quoted::Unknown);
        assert_eq!(of(Delivery::Failed), Quoted::Unknown);
        assert_eq!(of(Delivery::Failed).spoken(), None);
    }

    #[test]
    fn a_recalled_message_takes_no_reply() {
        let gone = Message {
            recalled: Some(RecalledBy::Author),
            ..said(4, 2, "")
        };
        assert_eq!(Original::of(&gone), None);
        assert!(menu(&server(Status::Online, true), &gone).is_empty());
    }
}
