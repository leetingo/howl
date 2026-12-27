//! A bot's card, which every place that shows a bot opens: who it is,
//! what it does and how to write to it, what an admin let it read and
//! do, and who added it. It shows what the server lists to every member;
//! an online admin goes on from it to the extension's sheet.

use howl_client::{
    Color, ExtensionInfo, Invoke, MemberInfo, Scopes, Server, ServerKey, UserId, hears_commands,
};
use nsh_core::prelude::{Memo, effect, next_frame};

use crate::drafts::{Fill, Place};
use crate::extensions::SCOPES;
use crate::images::{self, Face};
use crate::language::Word;
use crate::live::{Live, core};
use crate::picker::Field;
use crate::scene::{self, Dot, Phase};
use crate::strings;
use crate::task::owned;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotCard {
    pub id: UserId,
    pub name: String,
    pub face: Face,
    /// Its program is connected now.
    pub online: bool,
    /// What it says it does; may be empty.
    pub about: String,
    /// What to write to it, while it `hears_commands`: a row fills in a
    /// command, which no other bot takes.
    pub commands: Vec<CommandRow>,
    /// What an admin lets it read and do, in the words of the admin's
    /// switches. Appearing in the bot list is left out: the card shows that.
    pub scopes: Vec<Word>,
    /// `strings::added_by`, once the name of the admin who last approved
    /// it is known.
    pub added_by: Option<String>,
    /// `strings::MANAGE_EXTENSION`, which opens the extension's sheet: the
    /// user is an admin, online.
    pub manage: bool,
}

/// One command on the card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRow {
    pub name: String,
    /// What its arguments look like, such as `[NdM]`; may be empty.
    pub args: String,
    /// What it does; may be empty.
    pub about: String,
}

impl BotCard {
    /// The dot on its avatar: 在线 while its program is connected, and
    /// none while it is not.
    pub fn dot(&self) -> Option<Dot> {
        self.online.then_some(Dot::Online)
    }
}

impl CommandRow {
    /// `/roll`.
    pub fn command(&self) -> String {
        format!("/{}", self.name)
    }

    /// `/roll [NdM]`.
    pub fn usage(&self) -> String {
        match self.args.as_str() {
            "" => self.command(),
            args => format!("{} {args}", self.command()),
        }
    }

    /// What assistive technology reads for the row, which fills the
    /// command in.
    pub fn spoken(&self) -> String {
        let fill = strings::fill_command(&self.usage());
        strings::spoken(&[&fill, &self.about])
    }
}

/// The card of the bot `id` on `server`, as `list`, the server's
/// extensions, and the room tell; `listed`, the member list once asked,
/// names an admin who is offline, if it holds them: anyone but an admin
/// gets only those online as they asked. `None` for anyone who is no bot.
pub fn bot_card(
    server: &Server,
    list: &[ExtensionInfo],
    listed: &[MemberInfo],
    id: UserId,
) -> Option<BotCard> {
    let room = server.room.as_ref();
    let member = room.and_then(|r| r.members.iter().find(|m| m.id == id));
    let extension = list.iter().find(|e| e.id == id);
    let name = match (member, extension) {
        (Some(m), _) if !m.bot => return None,
        (_, Some(e)) => e.name.clone(),
        (Some(m), None) => m.name.clone(),
        (None, None) => return None,
    };
    let face = member.map_or_else(
        || Face {
            picture: None,
            initial: scene::initial(&name),
            color: Color::of(&id.0),
        },
        images::member_face,
    );
    let granted = extension.map_or(Scopes::NONE, |e| e.grant & e.wants);
    let commands = (extension.filter(|e| hears_commands(e)))
        .map(|e| {
            (e.commands.iter())
                .map(|c| CommandRow {
                    name: c.name.clone(),
                    args: c.args.clone(),
                    about: c.about.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    let scopes = (SCOPES.into_iter())
        .filter(|(scope, _)| *scope != Scopes::PRESENCE && granted.contains(*scope))
        .map(|(_, label)| label)
        .collect();
    let by = extension.and_then(|e| e.by);
    let by_name = by.and_then(|by| {
        let live = room.and_then(|r| r.members.iter().find(|m| m.id == by));
        (live.map(|m| m.name.clone()))
            .or_else(|| listed.iter().find(|m| m.id == by).map(|m| m.name.clone()))
    });
    let manage = extension.is_some()
        && room.is_some_and(|r| r.extensions && scene::is_admin(r))
        && Phase::of(Some(server)) == Phase::Online;
    Some(BotCard {
        id,
        name,
        face,
        online: extension.map_or(member.is_some(), |e| e.online),
        about: extension.map(|e| e.about.clone()).unwrap_or_default(),
        commands,
        scopes,
        added_by: by_name.map(|n| strings::added_by(&n)),
        manage,
    })
}

impl Live {
    /// The card of the bot `id` on `server`, as the app shows that server.
    pub fn bot_card(&self, server: ServerKey, id: UserId) -> Option<BotCard> {
        let shown = (self.servers).with(|all| all.iter().find(|s| s.key == server).cloned())?;
        let list = self.extensions.with(|all| all.get(&server).cloned());
        let listed = self.members.with(|all| all.get(&server).cloned());
        bot_card(
            &shown,
            list.as_deref().unwrap_or_default(),
            listed.as_deref().unwrap_or_default(),
            id,
        )
    }

    /// A bot's card on `server` opens: it asks for the extensions, which a
    /// server before commands lists only when asked, and for the members,
    /// which name to an admin one who is offline. Each is asked again at
    /// each new session.
    pub fn bot_card_opens(self, server: ServerKey) {
        core(|c| {
            c.list_extensions(server);
            c.list_members(server);
        });
    }

    /// A command row of the card of `bot`: the draft of `at` starts with
    /// `/name ` and holds the pick of `bot`, as a pick in the `/` list
    /// does, and its composer takes the focus with the caret after it
    /// once it shows. Nothing goes until the user sends it.
    pub fn fill_command(self, at: Place, bot: UserId, name: &str) {
        let invoke = Invoke {
            bot,
            name: name.to_owned(),
        };
        let mut caret = 0;
        self.drafts.update(|d| caret = d.command(at, invoke));
        self.fill.set(Some(Fill { at, caret }));
    }
}

/// The composer's side of `Live::fill_command`: while `field`, the
/// composer's field, shows the draft of `place`, it takes the fill meant
/// for it, once.
pub(crate) fn follow_fill(live: Live, field: Field, place: Memo<Option<Place>>) {
    effect(move || {
        let Some(fill) = live.fill.get() else {
            return;
        };
        if place.get().as_ref() != Some(&fill.at) {
            return;
        }
        // A composer that shows with the fill, as a phone's chat page
        // does, mounts its field in this same commit, which drops what is
        // asked of it before it is on screen. The fill stays until then:
        // taking it would run this again and end the wait.
        let at = fill.at;
        let draft = move || live.drafts.with_untracked(|d| d.get(&at).to_owned());
        let filled = draft();
        owned(async move {
            next_frame().await;
            // Else the user typed meanwhile: the caret stands after that,
            // and the focus may have gone on from the field.
            if draft() == filled {
                field.at.focus();
                field.put_caret(fill.caret);
            }
            live.fill.set(None);
        });
    });
}

#[cfg(test)]
mod tests {
    use howl_client::{ChannelId, Command, Member, Status};

    use super::*;
    use crate::fixture::{self, member};

    const KEY: ServerKey = ServerKey([7; 32]);
    const DICE: UserId = UserId([5; 32]);
    const ADMIN: UserId = UserId([2; 32]);

    fn dice() -> ExtensionInfo {
        ExtensionInfo {
            id: DICE,
            name: "骰子".into(),
            avatar: None,
            version: "0.2.0".into(),
            wants: Scopes::PRESENCE | Scopes::CHAT_COMMANDS | Scopes::CHAT_WRITE,
            grant: Scopes::PRESENCE | Scopes::CHAT_COMMANDS | Scopes::CHAT_WRITE,
            decided: Scopes::PRESENCE | Scopes::CHAT_COMMANDS | Scopes::CHAT_WRITE,
            enabled: true,
            online: true,
            by: Some(ADMIN),
            at: 0,
            new_name: None,
            about: "掷骰子，结果发在频道里".into(),
            commands: vec![Command {
                name: "roll".into(),
                args: "[NdM]".into(),
                about: "掷骰子，默认 1d6".into(),
            }],
        }
    }

    fn bot() -> Member {
        Member {
            id: DICE,
            name: "骰子".into(),
            ..fixture::bot(5, 1)
        }
    }

    /// 杭州 online, this user an admin or not, with 阿岚 the admin
    /// online and the bot in the room.
    fn server(admin: bool) -> Server {
        let me = Member {
            admin,
            ..member(1, 1)
        };
        let alan = Member {
            name: "阿岚".into(),
            admin: true,
            ..member(2, 1)
        };
        fixture::server(
            KEY,
            Status::Online,
            Some(fixture::room(vec![me, alan, bot()])),
        )
    }

    fn card(server: &Server, e: ExtensionInfo) -> BotCard {
        bot_card(server, &[e], &[], DICE).unwrap()
    }

    /// The card tells what the bot does, its commands with their
    /// arguments, what it may do in the admin's words without appearing
    /// in the bot list, and who added it.
    #[test]
    fn the_card_tells_what_the_bot_does_and_how_to_use_it() {
        let c = card(&server(false), dice());
        assert_eq!(c.name, "骰子");
        assert_eq!(c.face.initial, "骰");
        assert!(c.online);
        assert_eq!(c.about, "掷骰子，结果发在频道里");
        let usage: Vec<_> = c.commands.iter().map(CommandRow::usage).collect();
        assert_eq!(usage, ["/roll [NdM]"]);
        assert_eq!(c.commands[0].command(), "/roll");
        assert_eq!(c.commands[0].spoken(), "填入 /roll [NdM]，掷骰子，默认 1d6");
        let scopes: Vec<_> = c.scopes.iter().map(|w| w.get()).collect();
        assert_eq!(scopes, ["接收发给它的命令", "发消息"]);
        assert_eq!(c.added_by.as_deref(), Some("由 阿岚 添加"));
        assert!(!c.manage, "a member");
        assert_eq!(c.dot(), Some(Dot::Online));
    }

    /// Only an online admin goes on to the extension's sheet.
    #[test]
    fn only_an_online_admin_manages_it() {
        assert!(card(&server(true), dice()).manage);
        assert!(!card(&server(false), dice()).manage);
        let retrying = Server {
            status: Status::Off,
            ..server(true)
        };
        assert!(!card(&retrying, dice()).manage);
        let in_room_alone = bot_card(&server(true), &[], &[], DICE).unwrap();
        assert!(!in_room_alone.manage, "no extension to open");
    }

    /// A scope shows only while it is both asked for and granted; the
    /// commands only while the bot hears them.
    #[test]
    fn the_card_shows_what_the_bot_holds_and_asks_for() {
        let narrowed = ExtensionInfo {
            grant: Scopes::PRESENCE | Scopes::CHAT_WRITE | Scopes::CHAT_READ,
            ..dice()
        };
        let c = card(&server(false), narrowed);
        assert_eq!(c.commands, [], "it may not hear them");
        let scopes: Vec<_> = c.scopes.iter().map(|w| w.get()).collect();
        assert_eq!(scopes, ["发消息"], "read all is not asked for");
        let pending = ExtensionInfo {
            grant: Scopes::NONE,
            by: None,
            ..dice()
        };
        let c = card(&server(false), pending);
        assert_eq!((c.scopes.len(), c.added_by), (0, None));
        let away = ExtensionInfo {
            online: false,
            ..dice()
        };
        let c = card(&server(false), away);
        assert_eq!(c.commands, [], "no program hears them");
        assert_eq!(c.scopes.len(), 2, "what it may do stays");
    }

    /// A bot that relays who comes and goes, out of every channel, lists
    /// that it reads it in the admin's words.
    #[test]
    fn the_card_lists_reading_presence() {
        let relay = ExtensionInfo {
            wants: Scopes::PRESENCE_READ,
            grant: Scopes::PRESENCE_READ,
            ..dice()
        };
        let c = card(&server(false), relay);
        let scopes: Vec<_> = c.scopes.iter().map(|w| w.get()).collect();
        assert_eq!(scopes, ["读取成员上下线和语音状态"]);
        assert_eq!(c.added_by.as_deref(), Some("由 阿岚 添加"));
    }

    /// A bot that says nothing and has no commands shows its name alone;
    /// one offline shows so, on its key's color.
    #[test]
    fn a_quiet_bot_shows_its_name_alone() {
        let quiet = ExtensionInfo {
            about: String::new(),
            commands: Vec::new(),
            online: false,
            ..dice()
        };
        let mut s = server(false);
        s.room.as_mut().unwrap().members.retain(|m| m.id != DICE);
        let c = card(&s, quiet);
        assert_eq!((c.about.as_str(), c.commands.len()), ("", 0));
        assert!(!c.online);
        assert_eq!(c.dot(), None, "no dot while offline");
        assert_eq!(c.face.color, Color::of(&DICE.0));
    }

    /// An admin offline is named to an admin from the full member list;
    /// without it the line waits.
    #[test]
    fn an_offline_admin_is_named_from_the_member_list() {
        let mut s = server(true);
        s.room.as_mut().unwrap().members.retain(|m| m.id != ADMIN);
        assert_eq!(card(&s, dice()).added_by, None);
        let listed = [MemberInfo {
            id: ADMIN,
            name: "阿岚".into(),
            admin: true,
            color: fixture::color(2),
            seen: 0,
            silenced: false,
        }];
        let c = bot_card(&s, &[dice()], &listed, DICE).unwrap();
        assert_eq!(c.added_by.as_deref(), Some("由 阿岚 添加"));
    }

    /// A person has no card, and an id no one knows has none.
    #[test]
    fn a_person_has_no_card() {
        let s = server(false);
        assert_eq!(bot_card(&s, &[dice()], &[], UserId([2; 32])), None);
        assert_eq!(bot_card(&s, &[], &[], UserId([9; 32])), None);
        let bot_in_room = bot_card(&s, &[], &[], DICE).unwrap();
        assert_eq!(bot_in_room.name, "骰子");
        assert!(bot_in_room.online && bot_in_room.commands.is_empty());
    }

    /// The fill goes to the draft of the place given, and waits there for
    /// its composer; nothing is sent.
    #[test]
    fn a_fill_writes_the_draft_and_waits_for_the_composer() {
        let runtime = nsh_core::element::Runtime::default();
        let _entered = runtime.enter();
        let live = Live::default();
        let at = Place {
            server: KEY,
            channel: ChannelId(1),
        };
        live.drafts.update(|d| d.write(at, "hi"));
        live.fill_command(at, DICE, "roll");
        let draft = live.drafts.with_untracked(|d| d.get(&at).to_owned());
        assert_eq!(draft, "/roll hi");
        assert_eq!(live.fill.get_untracked(), Some(Fill { at, caret: 6 }));
    }
}
