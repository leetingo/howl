//! The list over the chat's field while the user writes a bot command at
//! the start of the draft: every command of the bots that hear their
//! commands now. A pick writes `/` and the name, and records the bot in
//! the draft, so a name two bots declare goes to the one picked.

use howl_client::{ExtensionInfo, Invoke, Room, hears_commands, invoked};
use nsh_core::prelude::{Memo, computed, next_frame};

use crate::drafts::Place;
use crate::images::{self, Face};
use crate::live::Live;
use crate::picker::{Field, Keyed, List, Query, byte_at, utf16_len};
use crate::task::owned;
use crate::{scene, strings};

/// The command the caret at `caret` writes in `text`: a `/` that starts
/// the text, and the name typed after it up to the caret, with no white
/// space between. A caret past the end stands at the end.
pub fn query(text: &str, caret: usize) -> Option<Query> {
    let before = &text[..byte_at(text, caret)];
    let typed = before.strip_prefix('/')?;
    (!typed.contains(char::is_whitespace)).then(|| Query {
        whole: false,
        start: 0,
        end: utf16_len(before),
        text: typed.to_owned(),
    })
}

/// The command the user still has to pick a bot for: the name `text`
/// invokes, while no bot was picked for it and two or more bots that
/// `hears_commands` declare it. The core sends such a text to none.
pub fn unpicked(text: &str, picked: Option<&Invoke>, bots: &[ExtensionInfo]) -> Option<Query> {
    let (name, _) = invoked(text)?;
    if picked.is_some_and(|p| p.name == name) {
        return None;
    }
    let declares = |b: &&ExtensionInfo| b.commands.iter().any(|c| c.name == name);
    let owners = bots.iter().filter(|b| hears_commands(b)).filter(declares);
    (owners.count() > 1).then(|| Query {
        whole: true,
        start: 0,
        end: 1 + utf16_len(name),
        text: name.to_owned(),
    })
}

/// One command the list offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The bot, and the command's name.
    pub invoke: Invoke,
    /// What the arguments look like; may be empty.
    pub args: String,
    /// What it does; may be empty.
    pub about: String,
    pub bot: String,
    /// As the members show it.
    pub suffix: Option<String>,
    pub face: Face,
}

impl Row {
    /// `/` and the name.
    pub fn title(&self) -> String {
        format!("/{}", self.invoke.name)
    }

    /// The bot's name as the members show it.
    pub fn bot_name(&self) -> String {
        scene::full_name(&self.bot, self.suffix.as_deref(), false)
    }

    /// What a screen reader says for the row: the command and its
    /// arguments, what it does, and the bot.
    pub fn spoken(&self) -> String {
        let command = match self.args.is_empty() {
            true => self.title(),
            false => format!("{} {}", self.title(), self.args),
        };
        let bot = self.bot_name();
        let about = Some(self.about.as_str()).filter(|a| !a.is_empty());
        let parts: Vec<&str> = [Some(command.as_str()), about, Some(bot.as_str())]
            .into_iter()
            .flatten()
            .collect();
        strings::spoken(&parts)
    }
}

impl Keyed for Row {
    type Key = Invoke;
    fn key(&self) -> Invoke {
        self.invoke.clone()
    }
}

/// The commands the list offers for `query`: those of each bot that
/// `hears_commands` whose name starts with it, all for an empty query.
/// Bots go by name as people sort, then by id, and each one's commands in
/// the order it declares them. A name two bots declare is a row of each.
/// The bot shows as the room lists it, if it does.
pub fn rows(room: Option<&Room>, bots: &[ExtensionInfo], query: &str) -> Vec<Row> {
    let mut hearing: Vec<&ExtensionInfo> = bots.iter().filter(|b| hears_commands(b)).collect();
    hearing.sort_by_cached_key(|b| (scene::name_key(&b.name), b.id.0));
    let mut rows = Vec::new();
    for b in hearing {
        let member = room.and_then(|r| r.members.iter().find(|m| m.id == b.id));
        let face = member.map_or_else(|| images::bot_face(b.id, &b.name), images::member_face);
        for c in b.commands.iter().filter(|c| c.name.starts_with(query)) {
            rows.push(Row {
                invoke: Invoke {
                    bot: b.id,
                    name: c.name.clone(),
                },
                args: c.args.clone(),
                about: c.about.clone(),
                bot: b.name.clone(),
                suffix: member.and_then(|m| m.suffix.clone()),
                face: face.clone(),
            });
        }
    }
    rows
}

/// The rows for `q`: `rows`, and only the name itself while it is
/// written whole and waits for a pick, so `/play` never offers
/// `/playlist` then.
pub fn offered(room: Option<&Room>, bots: &[ExtensionInfo], q: &Query) -> Vec<Row> {
    (rows(room, bots, &q.text).into_iter())
        .filter(|r| !q.whole || r.invoke.name == q.text)
        .collect()
}

/// The list as a composer holds it, for the conversation the field
/// writes in.
#[derive(Clone, Copy)]
pub struct Picker {
    live: Live,
    place: Memo<Option<Place>>,
    list: List<Row>,
}

impl Picker {
    pub(crate) fn new(live: Live, field: Field, place: Memo<Option<Place>>) -> Picker {
        let query = computed(move || {
            let at = place.get()?;
            let typed = field
                .caret()
                .and_then(|caret| live.drafts.with(|d| query(d.get(&at), caret)));
            typed.or_else(|| {
                let bots = live.extensions.with(|all| all.get(&at.server).cloned())?;
                live.drafts
                    .with(|d| unpicked(d.get(&at), d.picked(&at), &bots))
            })
        });
        let list = List::new(field, place, query, move |q: &Query, at: &Place| {
            live.extensions.with(|all| {
                let Some(bots) = all.get(&at.server) else {
                    return Vec::new();
                };
                live.servers.with(|servers| {
                    let server = servers.iter().find(|s| s.key == at.server);
                    offered(server.and_then(|s| s.room.as_ref()), bots, q)
                })
            })
        });
        Picker { live, place, list }
    }

    pub fn rows(&self) -> Vec<Row> {
        self.list.rows()
    }

    /// Whether the list shows: the field has the focus and its query
    /// finds a command, and Escape did not close it.
    pub(crate) fn shows(&self) -> bool {
        self.list.shows()
    }

    /// Whether the draft starts with a command name that two bots or more
    /// declare and the user picked none: it waits for a pick, focused or
    /// not.
    fn waits(&self) -> bool {
        let Some(at) = self.place.get_untracked() else {
            return false;
        };
        let Some(bots) = (self.live.extensions).with_untracked(|all| all.get(&at.server).cloned())
        else {
            return false;
        };
        (self.live.drafts).with_untracked(|d| unpicked(d.get(&at), d.picked(&at), &bots).is_some())
    }

    /// A send while the draft `waits` goes nowhere: the list opens again,
    /// after Escape too. Whether it held the send.
    pub(crate) fn holds(&self) -> bool {
        let waits = self.waits();
        if waits {
            // On the next frame: a list that showed now would take the
            // Return that sent as its own, and pick its first row.
            let list = self.list;
            owned(async move {
                next_frame().await;
                list.open();
            });
        }
        waits
    }

    /// Whether the row of `invoke` is the highlighted one.
    pub fn on(&self, invoke: &Invoke) -> bool {
        self.list.on(invoke)
    }

    /// Down, or Up with `-1`.
    pub fn step(&self, by: isize) {
        self.list.step(by);
    }

    /// Escape.
    pub fn close(&self) {
        self.list.close();
    }

    /// Return or Tab: picks the highlighted row.
    pub fn choose(&self) {
        if let Some(row) = self.list.highlighted() {
            self.pick(row.invoke);
        }
    }

    /// Writes the command of `invoke` at the start of the draft and
    /// records its bot, as `Drafts::command` does, and puts the caret
    /// after it.
    pub fn pick(&self, invoke: Invoke) {
        let Some(at) = self.place.get_untracked() else {
            return;
        };
        let mut caret = 0;
        self.live.drafts.update(|d| caret = d.command(at, invoke));
        self.list.field.put_caret(caret);
    }
}

#[cfg(test)]
mod tests {
    use howl_client::{Command, Member, Scopes, UserId};

    use super::*;
    use crate::fixture::{bot, extension, room};
    use crate::picker::Cursor;

    fn dice(n: u8, name: &str, commands: &[&str]) -> ExtensionInfo {
        let command = |c: &&str| Command {
            name: (*c).into(),
            args: format!("[{c}]"),
            about: format!("about {c}"),
        };
        ExtensionInfo {
            name: name.into(),
            commands: commands.iter().map(command).collect(),
            ..extension(n)
        }
    }

    /// Only a `/` that starts the text opens the list, up to the caret,
    /// and white space ends it.
    #[test]
    fn a_query_is_a_slash_at_the_start_up_to_the_caret() {
        let q = |text: &str| query(text, utf16_len(text)).map(|q| q.text);
        assert_eq!(q("/").as_deref(), Some(""));
        assert_eq!(q("/ro").as_deref(), Some("ro"));
        assert_eq!(q("a /b"), None, "not at the start");
        assert_eq!(q(" /b"), None);
        assert_eq!(q("/roll 2"), None, "past the name");
        assert_eq!(q("/roll\n"), None);
        assert_eq!(q(""), None);
        let at = query("/roll 2d20", 3).unwrap();
        assert_eq!((at.start, at.end, at.text.as_str()), (0, 3, "ro"));
        assert_eq!(query("/ro", 99).unwrap().text, "ro", "past the end");
        assert_eq!(query("/ro", 0), None, "before the /");
    }

    /// A name written whole that waits for a pick offers its owners
    /// alone, not the longer names it starts.
    #[test]
    fn a_waiting_name_offers_its_owners_alone() {
        let bots = [
            dice(2, "Alpha", &["playlist"]),
            dice(3, "Beta", &["play"]),
            dice(4, "Gamma", &["play"]),
        ];
        let q = unpicked("/play jazz", None, &bots).unwrap();
        let names: Vec<_> = (offered(None, &bots, &q).into_iter())
            .map(|r| (r.bot, r.invoke.name))
            .collect();
        assert_eq!(
            names,
            [
                ("Beta".into(), "play".into()),
                ("Gamma".into(), "play".into())
            ]
        );
        let typing = query("/play", 5).unwrap();
        assert_eq!(offered(None, &bots, &typing).len(), 3, "while typing, all");
    }

    /// Each command of a bot that hears its commands, by bot name; a name
    /// two bots declare is a row of each; the query keeps the names that
    /// start with it.
    #[test]
    fn rows_are_the_commands_of_the_bots_that_hear_them() {
        let unheard = ExtensionInfo {
            grant: Scopes::CHAT_WRITE,
            ..dice(4, "Echo", &["echo"])
        };
        let offline = ExtensionInfo {
            online: false,
            ..dice(5, "Gone", &["gone"])
        };
        let bots = [
            dice(3, "提醒", &["remind", "reminders"]),
            dice(2, "Dice", &["roll", "flip"]),
            unheard,
            offline,
            dice(6, "Dice", &["roll"]),
        ];
        let r = room(vec![Member {
            name: "Dice".into(),
            suffix: Some("#0606".into()),
            ..bot(6, 1)
        }]);
        let found = |q: &str| {
            (rows(Some(&r), &bots, q).iter())
                .map(|r| (r.invoke.bot.0[0], r.invoke.name.clone()))
                .collect::<Vec<_>>()
        };
        let all = found("");
        let names: Vec<_> = all.iter().map(|(n, c)| format!("{n}{c}")).collect();
        assert_eq!(names, ["2roll", "2flip", "6roll", "3remind", "3reminders"]);
        assert_eq!(found("r").len(), 4);
        assert_eq!(
            found("remi"),
            [(3, "remind".into()), (3, "reminders".into())]
        );
        assert_eq!(found("ROLL"), [], "names are lower case");
        assert_eq!(found("x"), []);
        assert_eq!(rows(Some(&r), &[], ""), [], "no bots: no list");
        let rows = rows(Some(&r), &bots, "roll");
        assert_eq!(
            (rows[0].args.as_str(), rows[0].about.as_str()),
            ("[roll]", "about roll")
        );
        assert_eq!(
            (rows[0].bot.as_str(), rows[0].suffix.as_deref()),
            ("Dice", None)
        );
        assert_eq!(
            rows[1].suffix.as_deref(),
            Some("#0606"),
            "as the room shows it"
        );
        assert_eq!(rows[1].spoken(), "/roll [roll]，about roll，Dice #0606");
        let bare = Row {
            args: String::new(),
            about: String::new(),
            ..rows[0].clone()
        };
        assert_eq!(bare.spoken(), "/roll，Dice");
    }

    /// A name two bots declare waits for the user's pick while none is
    /// made; one bot's needs none.
    #[test]
    fn a_shared_name_waits_for_a_pick() {
        let both = [dice(2, "A", &["roll", "flip"]), dice(6, "B", &["roll"])];
        let picked = Invoke {
            bot: UserId([6; 32]),
            name: "roll".into(),
        };
        let q = unpicked("/roll 2d20", None, &both).unwrap();
        assert_eq!((q.start, q.end, q.text.as_str()), (0, 5, "roll"));
        assert_eq!(unpicked("/roll 2d20", Some(&picked), &both), None);
        assert_eq!(unpicked("/flip", None, &both), None, "one bot");
        assert_eq!(unpicked("/roll", None, &both[..1]), None);
        assert_eq!(unpicked("hi /roll", None, &both), None);
    }

    /// The cursor keeps a row by its bot and name.
    #[test]
    fn the_cursor_keeps_a_command_by_its_bot() {
        let bots = [dice(2, "A", &["roll"]), dice(6, "B", &["roll"])];
        let all = rows(None, &bots, "");
        let mut c = Cursor::default();
        c.follow(query("/", 1).as_ref());
        c.step(&all, 1);
        assert_eq!(c.at(&all), 1);
        assert_eq!(c.at(&all[1..]), 0, "on its row");
    }
}
