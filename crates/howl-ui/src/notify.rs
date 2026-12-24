//! When a new message shows a system notification, and what it says: a
//! live message from someone else in the channel whose chat shows, or one
//! that mentions this user in any channel, in a conversation this user
//! does not see, as the app is in the back, another of its windows has
//! the focus, or its main window shows another conversation or something
//! over it. What came while the link was down counts as live once it is
//! back, as the core marks it. 请勿打扰 shows none on this device, a
//! mention neither. A reply says whom it answers.
//! Each conversation has one notification, which its newest message
//! replaces and which goes once the user sees that conversation or the
//! message is recalled; a press opens it, once its server is online.
//! The system's permission is asked when the user turns 消息通知 on and
//! before the first notification shows, never for the launch alone. On
//! Android a call asks too, until the user answered, once its room shows
//! this user in voice, also a call the launch brings back: Android 13
//! shows a call's notification, with its keys, only with that permission.
//! A request the system could not put to the user, as Android's in the
//! back, is asked again as the app comes to the front, and its notes wait
//! until then.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use howl_client::{
    ChannelId, Message, Server, ServerKey, Settings, Status, Update, UserId, hex, parse_key,
};
use nsh_core::notifications::Notification;
pub use nsh_core::notifications::NotificationPermission as Permission;
use nsh_core::platform::{Lifecycle, Os};
use nsh_core::prelude::*;

use crate::drafts::Place;
use crate::language::Word;
use crate::task::{each_front, owned};
use crate::{scene, strings};

/// Where this user can read a conversation as the blocks come.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Looking {
    /// The app is in front and its main window has the focus; a phone's
    /// app is its one window.
    pub focused: bool,
    /// The server whose conversation that window shows, with no page,
    /// sheet or window over it.
    pub chat: Option<ServerKey>,
}

impl Looking {
    /// What this user sees now: the app's state, whether its main window
    /// has the `focused`, and the server whose `chat` it shows. Reading it
    /// in an effect follows each.
    pub(crate) fn now(focused: bool, chat: Option<ServerKey>) -> Looking {
        Looking {
            focused: lifecycle() == Lifecycle::Active && focused,
            chat,
        }
    }

    /// The server whose conversation this user reads.
    pub(crate) fn reads(self) -> Option<ServerKey> {
        self.chat.filter(|_| self.focused)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Note {
    /// The conversation's, so a newer note replaces the one before.
    pub id: String,
    /// The channel and the server.
    pub title: String,
    /// Who wrote what.
    pub body: String,
    /// The message it tells of.
    pub seq: u64,
}

/// Whether `blocks` tell that the message `seq`, in the conversation of the
/// note `id`, was recalled or may be.
fn recalled(id: &str, seq: u64, blocks: &[Update]) -> bool {
    let Some(place) = pressed(id) else {
        return false;
    };
    blocks.iter().any(|block| {
        matches!(block, Update::Recalled { server, which, .. }
            if *server == place.server && which.takes(place.channel, seq))
    })
}

/// The newest live message each conversation had, by the server's number,
/// so none notifies twice: a mention comes in its chat and on its own.
#[derive(Default)]
pub(crate) struct Notifier {
    newest: HashMap<Place, u64>,
}

impl Notifier {
    /// The notes for the messages `blocks` bring, one per conversation
    /// with its newest message, from `servers` and 消息通知 `on` as they
    /// were before.
    pub fn notes<'a>(
        &mut self,
        mut servers: &'a [Server],
        mut on: bool,
        blocks: &'a [Update],
        looking: Looking,
    ) -> Vec<Note> {
        let mut notes = Vec::new();
        for (at, block) in blocks.iter().enumerate() {
            match block {
                // Several steps of the core may come at once: a message is
                // said in one and recalled in a later one.
                Update::Recalled { .. } => {
                    notes.retain(|n: &Note| !recalled(&n.id, n.seq, &blocks[at..=at]));
                }
                Update::Servers(all) => servers = all,
                Update::Settings(settings) => on = scene::notifies(settings),
                Update::Chat {
                    server,
                    chat: Some(chat),
                } => {
                    let Some(s) = servers.iter().find(|s| s.key == *server) else {
                        continue;
                    };
                    let Some((place, me)) = mine(s, chat.channel) else {
                        continue;
                    };
                    let newest = self.newest.entry(place.clone()).or_default();
                    let Some((last, seq)) = (chat.messages.iter())
                        .filter(|m| m.live && m.author != me && m.recalled.is_none())
                        .filter_map(|m| Some((m, m.seq?)))
                        .filter(|(_, seq)| seq > newest)
                        .max_by_key(|(_, seq)| *seq)
                    else {
                        continue;
                    };
                    *newest = seq;
                    if on && looking.reads() != Some(*server) {
                        let name = scene::full_name(&last.name, last.suffix.as_deref(), false);
                        let name = marked(name, last.bot);
                        notes.push(Note {
                            id: id_of(&place),
                            title: strings::call_place(&channel_name(s, &place), &s.label),
                            body: strings::said(
                                &wrote(name, last, me),
                                &scene::message_words(last),
                            ),
                            seq,
                        });
                    }
                }
                _ => {}
            }
        }
        // After the chats, whose messages tell more than a mention holds.
        let mentions = self.mentions(servers, looking);
        if on {
            notes.extend(mentions);
        }
        notes
    }

    /// The notes for the live mentions of this user on `servers` not seen
    /// before and not read: one per conversation, with its newest.
    fn mentions(&mut self, servers: &[Server], looking: Looking) -> Vec<Note> {
        let mut notes = Vec::new();
        for s in servers {
            // Newest first, so the first of a channel leaves out the rest.
            let mentions = s.room.iter().flat_map(|r| &r.mentions);
            for m in mentions.filter(|m| m.live && !m.read) {
                let place = Place {
                    server: s.key,
                    channel: m.channel,
                };
                let newest = self.newest.entry(place.clone()).or_default();
                if m.seq <= *newest {
                    continue;
                }
                *newest = m.seq;
                if looking.reads() == Some(s.key) && seen_here(s, &place) {
                    continue;
                }
                notes.push(Note {
                    id: id_of(&place),
                    title: strings::call_place(&channel_name(s, &place), &s.label),
                    body: {
                        let name = marked(m.name.clone(), m.bot);
                        let who = match m.reply {
                            true => strings::did(&name, strings::REPLIED_TO_YOU.get()),
                            false => name,
                        };
                        strings::said(&who, &scene::Said::of(m).words())
                    },
                    seq: m.seq,
                });
            }
        }
        notes
    }
}

/// Who wrote `m`, by `name`, and whom it answers, this user, `me`, or
/// another.
fn wrote(name: String, m: &Message, me: UserId) -> String {
    match m.reply.as_ref().and_then(|q| q.said.as_ref()) {
        Some(said) if said.from == me => strings::did(&name, strings::REPLIED_TO_YOU.get()),
        Some(said) => strings::replied_to(&name, &said.name),
        None => name,
    }
}

/// `name`, marked as a bot's if `bot`: a note shows no tag of its own.
fn marked(name: String, bot: bool) -> String {
    if bot { strings::bot_name(&name) } else { name }
}

/// `channel` on `server` is the conversation its chat shows, and this
/// user there.
fn mine(server: &Server, channel: ChannelId) -> Option<(Place, UserId)> {
    let place = Place::of(server)?;
    let me = scene::me(server.room.as_ref()?)?;
    (place.channel == channel).then_some((place, me.id))
}

/// `place` is the conversation the server's window shows.
fn seen_here(server: &Server, place: &Place) -> bool {
    Place::of(server).is_some_and(|p| p == *place)
}

/// The id of the conversation this user sees on `servers`, `looking` so.
pub(crate) fn seen(servers: &[Server], looking: Looking) -> Option<String> {
    let key = looking.reads()?;
    let server = servers.iter().find(|s| s.key == key)?;
    Place::of(server).map(|p| id_of(&p))
}

fn id_of(place: &Place) -> String {
    format!("{}/{}", hex(&place.server.0), place.channel.0)
}

fn channel_name(server: &Server, place: &Place) -> String {
    let room = server.room.as_ref();
    let channel = room.and_then(|r| r.channel(place.channel));
    channel.map(|c| c.name.clone()).unwrap_or_default()
}

/// The app's notifications: the rule, and what the system shows or has
/// yet to let show. Its clones share them, on the app's thread.
#[derive(Clone)]
pub(crate) struct Notes(Rc<RefCell<Shown>>);

struct Shown {
    /// The app's, which outlives the effect that follows the focus: a
    /// request for permission is no task of that effect's, which would
    /// end with its next run.
    owner: Owner,
    /// The core's servers and settings as the app keeps them.
    servers: Signal<Vec<Server>>,
    settings: Signal<Option<Settings>>,
    rule: Notifier,
    looking: Looking,
    front: bool,
    /// Notes the system has not let show yet: one per conversation.
    waiting: Vec<Note>,
    /// The message each note this run shows tells of, by the note's id.
    shown: HashMap<String, u64>,
    /// The conversations this run saw, by their notes' ids: no note an
    /// earlier run left of them stays.
    seen: HashSet<String>,
    /// A request for the system's permission is out.
    asking: bool,
    /// The system's answer to the last request. `Default`: the system
    /// could not ask the user, so it asks as the app next comes to the
    /// front.
    answer: Signal<Option<Permission>>,
}

impl Shown {
    /// 消息通知 is on and the user is not 请勿打扰, as the core last said.
    fn on(&self) -> bool {
        self.settings
            .with_untracked(|s| s.as_ref().is_some_and(scene::notifies))
    }
}

impl Notes {
    /// Starts to follow what this user sees, `looking`, which an effect
    /// reads, so the signals it reads keep it up to date.
    pub(crate) fn start(
        (servers, settings): (Signal<Vec<Server>>, Signal<Option<Settings>>),
        looking: impl Fn() -> Looking + 'static,
    ) -> Notes {
        let notes = Notes(Rc::new(RefCell::new(Shown {
            owner: Owner::current(),
            servers,
            settings,
            rule: Notifier::default(),
            looking: Looking::default(),
            front: false,
            waiting: Vec::new(),
            shown: HashMap::new(),
            seen: HashSet::new(),
            asking: false,
            answer: signal(None),
        })));
        let this = notes.clone();
        effect(move || {
            let front = lifecycle() == Lifecycle::Active;
            let looking = looking();
            untracked(|| this.look(front, looking));
        });
        if os() == Os::Android {
            // The room, not the call alone: at launch the call holds the
            // server the core reconnects until its room comes, also when
            // this user left its voice.
            let calling = computed(move || {
                settings.with(|st| {
                    servers.with(|all| {
                        scene::call(all, st.as_ref())
                            .and_then(|s| s.room.as_ref())
                            .is_some_and(scene::in_voice)
                    })
                })
            });
            let this = notes.clone();
            effect(move || {
                if calling.get() {
                    untracked(|| this.call_began());
                }
            });
        }
        notes
    }

    /// The system's answer to the last request; none before the first.
    pub(crate) fn answer(&self) -> Signal<Option<Permission>> {
        self.0.borrow().answer
    }

    /// Asks for the permission the call's notification needs, unless the
    /// user answered already: the system would not ask again.
    fn call_began(&self) {
        let answer = self.0.borrow().answer.get_untracked();
        if matches!(answer, None | Some(Permission::Default)) {
            self.ask();
        }
    }

    /// Takes in the core's `blocks` before they land: the notes of messages
    /// recalled go, and new messages that this user does not see wait to
    /// show as notes, which [`Notes::settle`] shows once they landed.
    pub(crate) fn pass(&self, blocks: &[Update]) {
        let mut s = self.0.borrow_mut();
        s.waiting.retain(|n| !recalled(&n.id, n.seq, blocks));
        s.shown.retain(|id, seq| {
            let gone = recalled(id, *seq, blocks);
            if gone {
                close_notification(id.clone());
            }
            !gone
        });
        let (on, looking, servers) = (s.on(), s.looking, s.servers);
        let notes = servers.with_untracked(|all| s.rule.notes(all, on, blocks, looking));
        for note in notes {
            s.waiting.retain(|n| n.id != note.id);
            s.waiting.push(note);
        }
    }

    fn look(&self, front: bool, looking: Looking) {
        let mut s = self.0.borrow_mut();
        let came = front && !s.front;
        (s.front, s.looking) = (front, looking);
        drop(s);
        self.settle(came);
    }

    /// While 消息通知 is off, drops the notes waiting to show; those shown
    /// stay. Drops the note of the conversation this user sees, and closes
    /// it if it showed, or may since an earlier run. Then asks the system
    /// to let the waiting notes show: at once, or as the app comes to the
    /// front, `came`, after the system could not ask the user.
    pub(crate) fn settle(&self, came: bool) {
        let mut s = self.0.borrow_mut();
        if !s.on() {
            s.waiting.clear();
        }
        let looking = s.looking;
        if let Some(id) = s.servers.with_untracked(|all| seen(all, looking)) {
            s.waiting.retain(|n| n.id != id);
            let first = s.seen.insert(id.clone());
            if s.shown.remove(&id).is_some() || first {
                close_notification(id);
            }
        }
        let ask = if s.answer.get_untracked() == Some(Permission::Default) {
            came
        } else {
            !s.waiting.is_empty()
        };
        drop(s);
        if ask {
            self.ask();
        }
    }

    /// Asks the system to let the app show notifications, unless a
    /// request is out already, whose answer serves this one too.
    fn ask(&self) {
        let mut s = self.0.borrow_mut();
        if s.asking {
            return;
        }
        s.asking = true;
        let owner = s.owner;
        drop(s);
        let this = self.clone();
        owner.run(|| {
            owned(async move {
                let answer = request_notification_permission().await;
                this.answered(answer);
            })
        });
    }

    fn answered(&self, answer: Permission) {
        let mut s = self.0.borrow_mut();
        s.asking = false;
        let last = s.answer;
        match answer {
            Permission::Granted => {
                for note in std::mem::take(&mut s.waiting) {
                    s.shown.insert(note.id.clone(), note.seq);
                    drop(show_notification(Notification::new(
                        note.id, note.title, note.body,
                    )));
                }
            }
            // Kept for the app in front.
            Permission::Default => {}
            Permission::Denied | Permission::Unavailable => s.waiting.clear(),
        }
        drop(s);
        // Out of the borrow: the effects that follow it run now.
        last.set(Some(answer));
        // Notes that came while it asked.
        self.settle(false);
    }
}

/// Runs `open` with the conversation of each note the user presses, those
/// that started the app first.
pub fn on_press(open: impl Fn(Place) + 'static) {
    owned(async move {
        loop {
            if let Some(place) = pressed(&next_notification_press().await) {
                open(place);
            }
        }
    });
}

/// What a pressed note's conversation needs, with `servers` as the core
/// lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Open {
    /// Its server is on its way: the press waits for it, as one that
    /// started the app does.
    Wait,
    /// Its server is gone, or off: the press shows it, and no more.
    Gone,
    /// Online: `Core::open_note` opens it now.
    Now,
}

/// What opening `place` needs with `servers` listed; none listed yet is
/// the start, before the core's first list.
pub fn open(place: &Place, servers: &[Server]) -> Open {
    let Some(server) = servers.iter().find(|s| s.key == place.server) else {
        return if servers.is_empty() {
            Open::Wait
        } else {
            Open::Gone
        };
    };
    match server.status {
        Status::Online => Open::Now,
        Status::Connecting { .. } | Status::Retrying { .. } => Open::Wait,
        Status::Off | Status::Refused(_) => Open::Gone,
    }
}

/// Turns 消息通知 on or off; on asks the system to let the app show
/// notifications, and `permission` takes its answer.
pub fn set(core: &crate::core::Core, on: bool, permission: Signal<Permission>) {
    core.set_notify(on);
    if on {
        owned(async move {
            permission.set(request_notification_permission().await);
        });
    }
}

/// While the calling view is mounted, keeps `permission` at what the
/// system lets the app do, without asking the user.
pub fn check(permission: Signal<Permission>) {
    each_front(move || async move {
        permission.set(notification_permission().await);
    });
}

/// The conversation of the note `id` the user pressed.
pub fn pressed(id: &str) -> Option<Place> {
    let (key, channel) = id.split_once('/')?;
    Some(Place {
        server: ServerKey(parse_key(key)?),
        channel: howl_client::ChannelId(channel.parse().ok()?),
    })
}

/// The line under 消息通知 while it is on and the system shows no
/// notifications: the user refused them, or this build cannot show any.
pub fn permission_line(on: bool, permission: Permission) -> Option<Word> {
    match permission {
        _ if !on => None,
        Permission::Denied => Some(strings::NOTIFY_REFUSED),
        Permission::Unavailable => Some(strings::NOTIFY_UNAVAILABLE),
        Permission::Default | Permission::Granted => None,
    }
}

#[cfg(test)]
mod tests {
    use howl_client::{ChannelId, Chat, Mentioned, Message, Recalled, Status};

    use super::*;
    use crate::fixture;

    const A: ServerKey = ServerKey([1; 32]);
    const B: ServerKey = ServerKey([2; 32]);

    fn server(key: ServerKey, label: &str) -> Server {
        let room = fixture::room(vec![fixture::member(1, 2)]);
        Server {
            label: label.into(),
            ..fixture::server(key, Status::Online, Some(room))
        }
    }

    fn msg(id: i64, author: u8, live: bool, text: &str) -> Message {
        Message {
            live,
            text: text.into(),
            ..fixture::message(id, author)
        }
    }

    fn chat(server: ServerKey, messages: Vec<Message>) -> Update {
        Update::Chat {
            server,
            chat: Some(Chat {
                events: Vec::new(),
                channel: ChannelId(2),
                older: Default::default(),
                messages,
            }),
        }
    }

    const AWAY: Looking = Looking {
        focused: false,
        chat: Some(A),
    };

    /// The notes `blocks` bring to `n` on 杭州 and 上海, with 消息通知
    /// on.
    fn notes(n: &mut Notifier, blocks: &[Update], looking: Looking) -> Vec<Note> {
        let servers = [server(A, "杭州"), server(B, "上海")];
        n.notes(&servers, true, blocks, looking)
    }

    #[test]
    fn a_live_message_from_someone_else_notifies_once_with_its_place() {
        let mut n = Notifier::default();
        let history = chat(A, vec![msg(1, 2, false, "旧")]);
        assert_eq!(notes(&mut n, &[history], AWAY), [], "history");
        let own = chat(A, vec![msg(1, 2, false, "旧"), msg(2, 1, true, "我")]);
        assert_eq!(notes(&mut n, &[own], AWAY), [], "this user's own");
        let new = chat(A, vec![msg(2, 1, true, "我"), msg(3, 2, true, "你好")]);
        let note = Note {
            id: format!("{}/2", hex(&A.0)),
            title: "游戏 / 杭州".into(),
            body: "m2：你好".into(),
            seq: 3,
        };
        assert_eq!(
            notes(&mut n, std::slice::from_ref(&new), AWAY),
            std::slice::from_ref(&note)
        );
        assert_eq!(notes(&mut n, &[new], AWAY), [], "the same message again");
        // Two at once: one note, with the newest.
        let two = chat(A, vec![msg(4, 2, true, "一"), msg(5, 3, true, "二")]);
        let newest = Note {
            body: "m3：二".into(),
            seq: 5,
            ..note.clone()
        };
        assert_eq!(notes(&mut n, &[two], AWAY), [newest]);
        assert_eq!(
            pressed(&note.id),
            Some(Place {
                server: A,
                channel: howl_client::ChannelId(2)
            })
        );
        assert_eq!(pressed("杭州/游戏"), None);
    }

    /// A live mention notifies once, by its channel, the one viewed too: a
    /// mention missed there while the link was down comes with no live
    /// message. One this user read and one a login told of do not.
    #[test]
    fn a_mention_notifies_once_in_its_channel() {
        let mut n = Notifier::default();
        let mention = |channel, seq, read, live| Mentioned {
            channel: ChannelId(channel),
            seq,
            author: UserId([2; 32]),
            name: "m2".into(),
            color: howl_client::Color::default(),
            at_ms: seq,
            text: format!("@m1 {seq}"),
            read,
            live,
            bot: false,
            picture: false,
            file: None,
            sticker: false,
            reply: false,
        };
        let with = |mentions: Vec<Mentioned>| {
            let mut s = server(A, "杭州");
            s.room.as_mut().unwrap().mentions = mentions;
            Update::Servers(vec![s])
        };
        let told = with(vec![mention(1, 3, false, false), mention(1, 2, true, true)]);
        assert_eq!(notes(&mut n, &[told], AWAY), []);
        let new = with(vec![
            mention(2, 7, false, true),
            mention(1, 6, false, true),
            mention(1, 5, false, true),
            mention(1, 3, false, false),
        ]);
        let viewed = Note {
            id: format!("{}/2", hex(&A.0)),
            title: "游戏 / 杭州".into(),
            body: "m2：@m1 7".into(),
            seq: 7,
        };
        let other = Note {
            id: format!("{}/1", hex(&A.0)),
            title: "大厅 / 杭州".into(),
            body: "m2：@m1 6".into(),
            seq: 6,
        };
        assert_eq!(
            notes(&mut n, std::slice::from_ref(&new), AWAY),
            [viewed, other]
        );
        assert_eq!(notes(&mut n, &[new], AWAY), [], "the same again");

        // Its message in the chat shown notifies once with it, as the chat
        // has it, also as the two come apart.
        let said = |id| chat(A, vec![msg(id, 2, true, "嗨 @m1")]);
        assert_eq!(notes(&mut n, &[said(7)], AWAY), [], "the mention first");
        let both = [with(vec![mention(2, 8, false, true)]), said(8)];
        let bodies = |notes: Vec<Note>| notes.into_iter().map(|n| n.body).collect::<Vec<_>>();
        assert_eq!(bodies(notes(&mut n, &both, AWAY)), ["m2：嗨 @m1"]);
        assert_eq!(notes(&mut n, &both[..1], AWAY), [], "the chat first");

        let shown = Looking {
            focused: true,
            ..AWAY
        };
        let seen = with(vec![mention(2, 9, false, true)]);
        assert_eq!(notes(&mut n, &[seen], shown), [], "on screen");
    }

    /// A bot's message and a bot's mention say it is a bot: a bot may
    /// take any name no one holds, and the note shows no other mark.
    #[test]
    fn a_bots_message_and_mention_notify_with_its_mark() {
        let mut n = Notifier::default();
        let said = Message {
            bot: true,
            ..msg(1, 2, true, "4")
        };
        let note = &notes(&mut n, &[chat(A, vec![said])], AWAY)[0];
        assert_eq!(note.body, "m2（机器人）：4");
        let mention = Mentioned {
            channel: ChannelId(1),
            seq: 9,
            author: UserId([2; 32]),
            name: "m2".into(),
            color: howl_client::Color::default(),
            at_ms: 9,
            text: "@m1 4".into(),
            read: false,
            live: true,
            bot: true,
            picture: false,
            file: None,
            sticker: false,
            reply: false,
        };
        let mut s = server(A, "杭州");
        s.room.as_mut().unwrap().mentions = vec![mention];
        let note = &notes(&mut n, &[Update::Servers(vec![s])], AWAY)[0];
        assert_eq!(note.body, "m2（机器人）：@m1 4");
    }

    #[test]
    fn a_message_the_user_sees_arrive_never_notifies() {
        let mut n = Notifier::default();
        let shown = Looking {
            focused: true,
            chat: Some(A),
        };
        assert_eq!(
            notes(&mut n, &[chat(A, vec![msg(1, 2, true, "看")])], shown),
            []
        );
        let elsewhere = Looking {
            focused: true,
            chat: Some(B),
        };
        let other = notes(&mut n, &[chat(A, vec![msg(2, 2, true, "嗨")])], elsewhere);
        assert_eq!(other.len(), 1, "another conversation shows");
        let closed = Looking {
            focused: true,
            chat: None,
        };
        assert_eq!(
            notes(&mut n, &[chat(A, vec![msg(3, 2, true, "嗨")])], closed).len(),
            1
        );
        assert_eq!(
            notes(&mut n, &[chat(B, vec![msg(4, 2, true, "嗨")])], AWAY).len(),
            1
        );
    }

    #[test]
    fn with_notifications_off_nothing_shows_and_nothing_old_shows_later() {
        let mut n = Notifier::default();
        let servers = [server(A, "杭州")];
        let one = chat(A, vec![msg(1, 2, true, "一")]);
        assert_eq!(n.notes(&servers, false, &[one], AWAY), []);
        let more = chat(A, vec![msg(1, 2, true, "一"), msg(2, 2, true, "二")]);
        assert_eq!(n.notes(&servers, true, &[more], AWAY)[0].body, "m2：二");
    }

    /// 请勿打扰 shows no message, nor a mention, on this device, a bot's
    /// included; the messages that came meanwhile never show later.
    #[test]
    fn do_not_disturb_shows_no_message_and_no_mention() {
        let mut n = Notifier::default();
        let busy = |availability| {
            Update::Settings(howl_client::Settings {
                availability,
                ..fixture::settings()
            })
        };
        let mention = Mentioned {
            channel: ChannelId(1),
            seq: 4,
            author: UserId([2; 32]),
            name: "m2".into(),
            color: howl_client::Color::default(),
            at_ms: 4,
            text: "@m1".into(),
            read: false,
            live: true,
            bot: false,
            picture: false,
            file: None,
            sticker: false,
            reply: false,
        };
        let bots = Mentioned {
            seq: 5,
            bot: true,
            ..mention.clone()
        };
        let mut mentioned = server(A, "杭州");
        mentioned.room.as_mut().unwrap().mentions = vec![bots, mention];
        let said = Message {
            bot: true,
            ..msg(2, 2, true, "骰子")
        };
        let blocks = [
            busy(howl_client::Availability::Busy),
            chat(A, vec![msg(1, 2, true, "一"), said.clone()]),
            Update::Servers(vec![mentioned]),
        ];
        assert_eq!(notes(&mut n, &blocks, AWAY), []);
        let blocks = [
            busy(howl_client::Availability::Away),
            chat(A, vec![msg(1, 2, true, "一"), said, msg(3, 2, true, "二")]),
        ];
        assert_eq!(
            notes(&mut n, &blocks, AWAY)[0].body,
            "m2：二",
            "暂离 shows them"
        );
    }

    /// A reply says whom it answers: this user, or by name another.
    #[test]
    fn a_reply_notifies_as_one() {
        let mut n = Notifier::default();
        let reply = |id, to: u8| Message {
            reply: Some(howl_client::Quote {
                seq: 1,
                said: Some(howl_client::Excerpt::new(
                    (UserId([to; 32]), format!("m{to}"), Default::default()),
                    "人齐了吗？",
                    false,
                    None,
                    false,
                )),
            }),
            ..msg(id, 2, true, "快了")
        };
        let body = |n: &mut Notifier, m| notes(n, &[chat(A, vec![m])], AWAY)[0].body.clone();
        assert_eq!(body(&mut n, reply(2, 1)), "m2 回复了你：快了");
        assert_eq!(body(&mut n, reply(3, 3)), "m2 回复 m3：快了");
        let mut s = server(A, "杭州");
        s.room.as_mut().unwrap().mentions = vec![Mentioned {
            picture: false,
            file: None,
            sticker: false,
            channel: ChannelId(1),
            seq: 9,
            author: UserId([2; 32]),
            name: "m2".into(),
            color: Default::default(),
            at_ms: 9,
            text: "快了".into(),
            read: false,
            live: true,
            bot: false,
            reply: true,
        }];
        let blocks = [Update::Servers(vec![s])];
        assert_eq!(notes(&mut n, &blocks, AWAY)[0].body, "m2 回复了你：快了");
    }

    /// A note goes with its message, of whichever channel; one the core said
    /// and took back in the same blocks shows none. One said after a recall
    /// that names no message shows, as the recall is older.
    #[test]
    fn a_recalled_message_takes_its_note() {
        let mut n = Notifier::default();
        let said = |id| chat(A, vec![msg(id, 2, true, "嗨")]);
        let gone = |server, which| Update::Recalled {
            server,
            which,
            live: false,
        };
        let these = |channel, seq| Recalled::These(vec![(ChannelId(channel), seq)]);
        let note = &notes(&mut n, &[said(3)], AWAY)[0];
        let taken = |block| recalled(&note.id, note.seq, &[block]);
        assert!(taken(gone(A, these(2, 3))));
        assert!(taken(gone(A, Recalled::Any)));
        assert!(!taken(gone(A, these(2, 2))), "another message");
        assert!(!taken(gone(A, these(1, 3))), "another channel's");
        assert!(!taken(gone(B, these(2, 3))), "another server's");
        assert!(!taken(gone(B, Recalled::Any)));
        assert!(!taken(said(3)));

        let both = [said(4), gone(A, these(2, 4))];
        assert_eq!(notes(&mut n, &both, AWAY), []);
        let after = [gone(A, Recalled::Any), said(5)];
        assert_eq!(notes(&mut n, &after, AWAY)[0].seq, 5);
        let blank = Message {
            recalled: Some(howl_client::RecalledBy::Author),
            ..msg(6, 2, true, "")
        };
        assert_eq!(notes(&mut n, &[chat(A, vec![blank])], AWAY), []);
    }

    /// A picture sent alone says so, as the chat reads it out.
    #[test]
    fn a_picture_alone_notifies_as_a_picture() {
        let mut n = Notifier::default();
        let picture = Message {
            image: Some(fixture::picture()),
            ..msg(1, 2, true, "")
        };
        let note = notes(&mut n, &[chat(A, vec![picture])], AWAY);
        assert_eq!(note[0].body, "m2：图片");
    }

    /// The conversation seen is the one the focused main window shows.
    #[test]
    fn only_the_chat_of_a_focused_main_window_is_seen() {
        let servers = [server(A, "杭州")];
        let id = format!("{}/2", hex(&A.0));
        let seen = |focused, chat| seen(&servers, Looking { focused, chat });
        assert_eq!(seen(true, Some(A)), Some(id));
        assert_eq!(seen(false, Some(A)), None, "another window");
        assert_eq!(seen(true, None), None, "a sheet over it");
    }

    /// A press waits while its server is on its way, as at a cold start,
    /// opens once it is online, and is let go for a server off or gone.
    #[test]
    fn a_press_opens_once_its_server_is_online() {
        let place = Place {
            server: A,
            channel: howl_client::ChannelId(1),
        };
        let with = |status| {
            vec![Server {
                status,
                ..server(A, "杭州")
            }]
        };
        assert_eq!(open(&place, &[]), Open::Wait, "nothing listed yet");
        assert_eq!(
            open(&place, &with(Status::Connecting { attempt: 0 })),
            Open::Wait
        );
        let retrying = Status::Retrying {
            attempt: 1,
            retry_at_ms: 0,
            error: howl_client::Failure::Dropped,
        };
        assert_eq!(open(&place, &with(retrying)), Open::Wait);
        assert_eq!(open(&place, &with(Status::Online)), Open::Now);
        assert_eq!(open(&place, &with(Status::Off)), Open::Gone);
        assert_eq!(open(&place, &[server(B, "上海")]), Open::Gone, "removed");
    }

    #[test]
    fn a_line_says_why_no_notification_shows_while_the_switch_is_on() {
        let line = |on, p| permission_line(on, p);
        assert_eq!(
            line(true, Permission::Denied),
            Some(strings::NOTIFY_REFUSED)
        );
        assert_eq!(
            line(true, Permission::Unavailable),
            Some(strings::NOTIFY_UNAVAILABLE)
        );
        assert_eq!(line(false, Permission::Denied), None);
        assert_eq!(line(false, Permission::Unavailable), None);
        assert_eq!(line(true, Permission::Granted), None);
        assert_eq!(line(true, Permission::Default), None);
    }
}
