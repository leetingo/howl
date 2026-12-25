//! The server's extensions as the apps show them: the rows of the 扩展
//! page and of the members page's group, the sheet that approves one, and
//! the link 添加扩展 makes. Every member sees each extension and its
//! grant; only an online admin changes them.

use howl_client::{AdminChange, Denied, Server, ServerKey, Update, UserId};
pub use howl_client::{ExtensionInfo, Scopes};
use nsh_core::prelude::*;

use crate::language::Word;
use crate::scene::{self, Confirm, Phase};
use crate::strings;

/// Each scope an admin grants, in the order the sheet and a bot's card
/// list them.
pub(crate) const SCOPES: [(Scopes, Word); 6] = [
    (Scopes::PRESENCE, strings::SCOPE_PRESENCE),
    (Scopes::CHAT_COMMANDS, strings::SCOPE_CHAT_COMMANDS),
    (Scopes::CHAT_MENTIONS, strings::SCOPE_CHAT_MENTIONS),
    (Scopes::CHAT_READ, strings::SCOPE_CHAT_READ),
    (Scopes::CHAT_WRITE, strings::SCOPE_CHAT_WRITE),
    (Scopes::PRESENCE_READ, strings::SCOPE_PRESENCE_READ),
];

/// Where an extension stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExtensionState {
    /// No admin approved it yet. One the server's operator granted shows
    /// so too, as no admin set its grant.
    Pending,
    /// An admin approved it, and its program now asks for scopes beyond
    /// what it asked for then; it runs on the grant until an admin
    /// decides again. A scope an admin left out asks for nothing.
    WantsMore,
    /// Its program brings a name an admin has not approved; it shows by
    /// the approved one until an admin decides.
    WantsName,
    Active,
    /// It keeps its grant, and the server refuses its connection.
    Disabled,
}

impl ExtensionState {
    pub fn of(e: &ExtensionInfo) -> Self {
        if !e.enabled {
            Self::Disabled
        } else if e.by.is_none() {
            Self::Pending
        } else if !e.decided.contains(e.wants) {
            Self::WantsMore
        } else if e.new_name.is_some() {
            Self::WantsName
        } else {
            Self::Active
        }
    }

    pub fn label(self) -> Word {
        match self {
            Self::Pending => strings::PENDING_APPROVAL,
            Self::WantsMore => strings::WANTS_NEW_SCOPES,
            Self::WantsName => strings::WANTS_NEW_NAME,
            Self::Active => strings::EXTENSION_ACTIVE,
            Self::Disabled => strings::EXTENSION_DISABLED,
        }
    }

    /// An admin has something to decide: its row says so by its icon.
    pub fn asks_admin(self) -> bool {
        matches!(self, Self::Pending | Self::WantsMore | Self::WantsName)
    }
}

/// One extension, as a row of the 扩展 page and of the members page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionRow {
    pub id: UserId,
    pub name: String,
    /// `v1.2`, or empty until its program first connected.
    pub version: String,
    pub state: ExtensionState,
    /// Its program is connected now.
    pub online: bool,
    /// What it says it does; may be empty.
    pub about: String,
    /// The user manages extensions: the row opens the admin's sheet, and
    /// else the bot's card.
    pub manage: bool,
}

impl ExtensionRow {
    fn of(e: &ExtensionInfo, manage: bool) -> Self {
        Self {
            id: e.id,
            name: e.name.clone(),
            version: match e.version.as_str() {
                "" => String::new(),
                v => strings::version_tag(v),
            },
            state: ExtensionState::of(e),
            online: e.online,
            about: e.about.clone(),
            manage,
        }
    }

    /// The one character its face shows.
    pub fn initial(&self) -> String {
        scene::initial(&self.name)
    }

    /// The line under the name, which a tooltip may show whole: the
    /// version, the state, and whether it is online.
    pub fn detail(&self) -> String {
        let online = self.online_word();
        strings::dotted(&[&self.version, self.state.label().get(), online.get()])
    }

    /// The line under the name in a list: an admin's `detail`; for
    /// anyone else what it does, or whether it is online while it says
    /// nothing.
    pub fn line(&self) -> String {
        match (self.manage, self.about.as_str()) {
            (true, _) => self.detail(),
            (false, "") => self.online_word().get().to_owned(),
            (false, about) => about.to_owned(),
        }
    }

    fn online_word(&self) -> Word {
        match self.online {
            true => strings::ONLINE,
            false => strings::OFFLINE,
        }
    }

    pub fn spoken(&self) -> String {
        strings::spoken(&[&self.name, strings::BOT.get(), &self.line()])
    }
}

/// The extensions in the order every list shows them: those an admin
/// has to decide on first, then active, then disabled ones, each by name
/// as people sort, and id. `manage` as `ExtensionRow::manage`.
pub fn extension_rows(list: &[ExtensionInfo], manage: bool) -> Vec<ExtensionRow> {
    let mut rows: Vec<_> = list.iter().map(|e| ExtensionRow::of(e, manage)).collect();
    rows.sort_by_cached_key(|r| {
        let rank = match r.state {
            ExtensionState::Pending | ExtensionState::WantsMore | ExtensionState::WantsName => 0,
            ExtensionState::Active => 1,
            ExtensionState::Disabled => 2,
        };
        (rank, scene::name_key(&r.name), r.id.0)
    });
    rows
}

/// What `server`'s 扩展 page, or the members page's group, shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionPage {
    pub rows: Vec<ExtensionRow>,
    /// 添加扩展: this user is an admin, online.
    pub add: bool,
}

/// The page of `server`'s extensions in `list`; `None` while the server
/// has none to show: one older than extensions (`Room::extensions`), or
/// not online.
pub fn extension_page(server: &Server, list: &[ExtensionInfo]) -> Option<ExtensionPage> {
    let room = server.room.as_ref().filter(|r| r.extensions)?;
    (Phase::of(Some(server)) == Phase::Online).then_some(())?;
    let add = scene::is_admin(room);
    Some(ExtensionPage {
        rows: extension_rows(list, add),
        add,
    })
}

/// One scope on the sheet: a switch an admin turns, which anyone else
/// reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScopeRow {
    pub scope: Scopes,
    pub label: Word,
    /// Its program asks for it now.
    pub wanted: bool,
    /// An admin granted it.
    pub granted: bool,
    /// Asked for since an admin last decided: `strings::NEW_REQUEST`.
    pub new: bool,
}

/// A button of the sheet, in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExtensionButton {
    /// Grants the scopes switched on and enables it.
    Approve,
    Disable,
    Enable,
    Remove,
}

impl ExtensionButton {
    pub fn label(self) -> Word {
        match self {
            Self::Approve => strings::APPROVE,
            Self::Disable => strings::DISABLE,
            Self::Enable => strings::ENABLE,
            Self::Remove => strings::REMOVE_EXTENSION,
        }
    }

    pub fn is_danger(self) -> bool {
        self == Self::Remove
    }

    /// What the user confirms before it runs on the extension `name`, if
    /// anything: a removal takes a new extension link to undo.
    pub fn confirm(self, name: &str) -> Option<Confirm> {
        (self == Self::Remove).then(|| Confirm {
            title: strings::confirm_remove_extension_title(name),
            description: strings::CONFIRM_REMOVE_EXTENSION_DESC,
            action: strings::REMOVE_EXTENSION,
            also: None,
            destructive: true,
        })
    }
}

/// The sheet of one extension, which approves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionSheet {
    pub row: ExtensionRow,
    /// The name its program brings, which waits for an admin:
    /// `strings::NEW_NAME`.
    pub new_name: Option<String>,
    /// Its key as the runner prints it, so an admin approves the program
    /// they mean: `strings::KEY_FINGERPRINT`.
    pub fingerprint: String,
    /// The whole key in hex, to copy: `strings::COPY_KEY`.
    pub key: String,
    /// Every scope it asks for or holds, always in the same order.
    pub scopes: Vec<ScopeRow>,
    /// Where the switches start. An admin with something to decide sees
    /// the draft they would approve: the grant with what is undecided
    /// switched on. Anyone else sees the grant, with what is new marked
    /// on its `ScopeRow`.
    pub chosen: Scopes,
    /// An online admin turns the switches and has `buttons`; anyone else
    /// reads them.
    pub manage: bool,
    /// A switch turned sends the grant at once: an extension an admin
    /// approved, with nothing new to decide. Else the switches wait for
    /// 批准.
    pub at_once: bool,
    /// Empty unless `manage`.
    pub buttons: Vec<ExtensionButton>,
    grant: Scopes,
    decided: Scopes,
    enabled: bool,
    /// What it asks for as the sheet shows it, which 批准 names, so the
    /// server records what the admin saw.
    wants: Scopes,
}

/// The sheet of the extension `id` in `list` on `server`, while the page
/// shows it.
pub fn extension_sheet(
    server: &Server,
    list: &[ExtensionInfo],
    id: UserId,
) -> Option<ExtensionSheet> {
    let page = extension_page(server, list)?;
    let e = list.iter().find(|e| e.id == id)?;
    let row = ExtensionRow::of(e, page.add);
    let undecided = e.wants - e.decided;
    let scopes = (SCOPES.into_iter())
        .filter(|(scope, _)| (e.wants | e.grant).contains(*scope))
        .map(|(scope, label)| ScopeRow {
            scope,
            label,
            wanted: e.wants.contains(scope),
            granted: e.grant.contains(scope),
            new: e.by.is_some() && undecided.contains(scope),
        })
        .collect();
    let decide = row.state.asks_admin();
    let buttons = match row.state {
        _ if !page.add => Vec::new(),
        ExtensionState::Pending => vec![ExtensionButton::Approve, ExtensionButton::Remove],
        ExtensionState::WantsMore | ExtensionState::WantsName => vec![
            ExtensionButton::Approve,
            ExtensionButton::Disable,
            ExtensionButton::Remove,
        ],
        ExtensionState::Active => vec![ExtensionButton::Disable, ExtensionButton::Remove],
        ExtensionState::Disabled => vec![ExtensionButton::Enable, ExtensionButton::Remove],
    };
    Some(ExtensionSheet {
        row,
        new_name: e.new_name.clone(),
        fingerprint: howl_client::fingerprint(&e.id.0),
        key: howl_client::hex(&e.id.0),
        scopes,
        chosen: match decide && page.add {
            true => e.grant | undecided,
            false => e.grant,
        },
        manage: page.add,
        at_once: page.add && !decide,
        buttons,
        grant: e.grant,
        decided: e.decided,
        enabled: e.enabled,
        wants: e.wants,
    })
}

impl ExtensionSheet {
    /// `chosen` with `scope` switched `on`.
    fn toggled(chosen: Scopes, scope: Scopes, on: bool) -> Scopes {
        match on {
            true => chosen | scope,
            false => chosen - scope,
        }
    }

    /// The switches once the sheet changed from `was`, on which the admin
    /// switched `draft`. While they wait for 批准, each switch the admin
    /// turned stays as they turned it, and each other one starts as this
    /// sheet starts it. A switch that went at once shows the server's
    /// grant as soon as that changes.
    fn kept(&self, was: &ExtensionSheet, draft: Scopes) -> Scopes {
        if self.at_once && self.chosen != was.chosen {
            return self.chosen;
        }
        let turned = (draft - was.chosen) | (was.chosen - draft);
        (self.chosen - turned) | (draft & turned)
    }

    /// What the server is asked for `button`, with `chosen` switched on.
    /// 批准 alone answers the new name and scopes the sheet shows.
    pub(crate) fn asks(&self, button: ExtensionButton, chosen: Scopes) -> AdminChange {
        match button {
            ExtensionButton::Approve => AdminChange::SetExtension {
                id: self.row.id,
                scopes: chosen,
                enabled: true,
                wants: self.wants,
                name: (self.new_name.as_ref()).unwrap_or(&self.row.name).clone(),
            },
            ExtensionButton::Disable => self.leaves_open(self.grant, false),
            ExtensionButton::Enable => self.leaves_open(self.grant, true),
            ExtensionButton::Remove => AdminChange::RemoveExtension(self.row.id),
        }
    }

    /// What a switch turned to `chosen` asks the server for, while it goes
    /// at once.
    pub(crate) fn switched(&self, chosen: Scopes) -> Option<AdminChange> {
        self.at_once.then(|| self.leaves_open(chosen, self.enabled))
    }

    /// The request that grants `scopes` and enables it or not, and leaves
    /// open what it asks for beyond them. It names only what is answered,
    /// as a server up to 0.1.11 takes all a request names as approved.
    fn leaves_open(&self, scopes: Scopes, enabled: bool) -> AdminChange {
        AdminChange::SetExtension {
            id: self.row.id,
            scopes,
            enabled,
            wants: self.wants & (self.decided | scopes),
            name: self.row.name.clone(),
        }
    }
}

/// The switches on an extension's page, as the user turned them on its
/// sheet: they follow each change of the sheet.
#[derive(Clone, Copy)]
pub struct ExtensionSwitches {
    chosen: Signal<Scopes>,
    /// The sheet `chosen` stands on.
    on: Signal<Option<ExtensionSheet>>,
}

impl ExtensionSwitches {
    /// The switches of the page that shows `sheet`, until that page goes.
    pub fn new(sheet: impl Fn() -> Option<ExtensionSheet> + 'static) -> Self {
        let first = untracked(&sheet);
        let chosen = signal(first.as_ref().map_or(Scopes::NONE, |s| s.chosen));
        let on = signal(first);
        effect(move || {
            let Some(now) = sheet() else {
                return;
            };
            chosen.set(on.with_untracked(|was| match was {
                Some(was) => now.kept(was, chosen.get_untracked()),
                None => now.chosen,
            }));
            on.set(Some(now));
        });
        Self { chosen, on }
    }

    pub fn chosen(self) -> Scopes {
        self.chosen.get()
    }

    /// Turns the switch of `scope`: the scopes switched on now, and the
    /// sheet they stand on.
    pub(crate) fn turn(self, scope: Scopes, on: bool) -> (Scopes, Option<ExtensionSheet>) {
        let to = ExtensionSheet::toggled(self.chosen.get_untracked(), scope, on);
        self.chosen.set(to);
        (to, self.on.get_untracked())
    }
}

/// The link 添加扩展 asked for, from the request until its sheet closes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionLinkAsk {
    pub server: ServerKey,
    pub(crate) request: u64,
    pub made: Made,
}

/// How far the link got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Made {
    Waiting,
    /// The link to show and copy, with `strings::EXTENSION_LINK_NOTE`.
    Link(String),
    /// Why the server refused it: `scene::denied_line`.
    Refused(Denied),
}

impl ExtensionLinkAsk {
    pub(crate) fn new(server: ServerKey, request: u64) -> Self {
        Self {
            server,
            request,
            made: Made::Waiting,
        }
    }

    /// Takes the core's answer to this request in `update`; whether it
    /// was that answer.
    pub fn answer(&mut self, update: &Update) -> bool {
        let Update::ExtensionLink {
            server,
            request,
            link,
        } = update
        else {
            return false;
        };
        if (*server, *request) != (self.server, self.request) || self.made != Made::Waiting {
            return false;
        }
        self.made = match link {
            Ok(invite) => Made::Link(invite.link()),
            Err(denied) => Made::Refused(*denied),
        };
        true
    }

    /// The line under the link: its note, or why there is none.
    pub fn line(&self) -> Option<Word> {
        match self.made {
            Made::Waiting => None,
            Made::Link(_) => Some(strings::EXTENSION_LINK_NOTE),
            Made::Refused(denied) => Some(scene::denied_line(denied)),
        }
    }
}

#[cfg(test)]
mod tests {
    use howl_client::{Invite, Status};

    use super::*;
    use crate::fixture::{self, member};

    const KEY: ServerKey = ServerKey([7; 32]);

    fn extension(n: u8, name: &str) -> ExtensionInfo {
        ExtensionInfo {
            id: UserId([n; 32]),
            name: name.into(),
            avatar: None,
            version: "1.2".into(),
            wants: Scopes::PRESENCE | Scopes::CHAT_MENTIONS | Scopes::CHAT_WRITE,
            grant: Scopes::NONE,
            decided: Scopes::NONE,
            enabled: true,
            online: false,
            by: None,
            at: 0,
            new_name: None,
            about: String::new(),
            commands: Vec::new(),
        }
    }

    /// Approved by an admin with `grant`, on all it asks for.
    fn approved(n: u8, name: &str, grant: Scopes) -> ExtensionInfo {
        ExtensionInfo {
            grant,
            decided: WANTS,
            by: Some(UserId([2; 32])),
            ..extension(n, name)
        }
    }

    /// Approved by an admin with `grant` when it asked for `decided`; it
    /// asks for `WANTS` now.
    fn asks_more(n: u8, name: &str, grant: Scopes, decided: Scopes) -> ExtensionInfo {
        ExtensionInfo {
            decided,
            ..approved(n, name, grant)
        }
    }

    /// 杭州 online, with this user an admin or not.
    fn server(admin: bool) -> Server {
        let me = howl_client::Member {
            admin,
            ..member(1, 1)
        };
        fixture::server(KEY, Status::Online, Some(fixture::room(vec![me])))
    }

    const WANTS: Scopes =
        Scopes(Scopes::PRESENCE.0 | Scopes::CHAT_MENTIONS.0 | Scopes::CHAT_WRITE.0);

    #[test]
    fn every_scope_has_a_switch() {
        let shown = SCOPES.iter().fold(Scopes::NONE, |all, (s, _)| all | *s);
        assert_eq!(shown, Scopes::ALL);
    }

    /// Each extension stands where its asks, an admin's last decision and
    /// its switch put it: it asks for new scopes only once an admin
    /// approved it and its program asks beyond what it asked for then. A
    /// grant an admin narrowed asks for nothing.
    #[test]
    fn an_extension_stands_where_its_asks_and_the_last_decision_put_it() {
        let state = |e: &ExtensionInfo| ExtensionState::of(e);
        assert_eq!(state(&extension(1, "a")), ExtensionState::Pending);
        let operator = ExtensionInfo {
            grant: WANTS,
            decided: WANTS,
            ..extension(1, "a")
        };
        assert_eq!(state(&operator), ExtensionState::Pending, "no admin set it");
        assert_eq!(state(&approved(1, "a", WANTS)), ExtensionState::Active);
        assert_eq!(
            state(&approved(1, "a", Scopes::PRESENCE)),
            ExtensionState::Active,
            "narrowed by an admin"
        );
        assert_eq!(
            state(&asks_more(1, "a", WANTS, Scopes::PRESENCE)),
            ExtensionState::WantsMore,
            "a grant as wide as the old asks"
        );
        assert_eq!(
            state(&asks_more(1, "a", Scopes::NONE, Scopes::PRESENCE)),
            ExtensionState::WantsMore
        );
        let narrower = ExtensionInfo {
            wants: Scopes::PRESENCE,
            ..approved(1, "a", WANTS)
        };
        assert_eq!(state(&narrower), ExtensionState::Active, "asks for less");
        let off = ExtensionInfo {
            enabled: false,
            ..approved(1, "a", Scopes::NONE)
        };
        assert_eq!(state(&off), ExtensionState::Disabled);
    }

    /// Those an admin has to decide on come first, then active, then
    /// disabled ones, each by name; a row tells its version, state and
    /// whether it is online.
    #[test]
    fn the_rows_put_what_to_decide_first() {
        let list = [
            ExtensionInfo {
                enabled: false,
                ..approved(1, "Alarm", WANTS)
            },
            approved(2, "Zed", WANTS),
            ExtensionInfo {
                online: true,
                ..approved(3, "Echo", WANTS)
            },
            asks_more(4, "Moon", Scopes::PRESENCE, Scopes::PRESENCE),
            approved(6, "Narrow", Scopes::PRESENCE),
            ExtensionInfo {
                version: String::new(),
                ..extension(5, "骰子")
            },
        ];
        let rows = extension_rows(&list, true);
        let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Moon", "骰子", "Echo", "Narrow", "Zed", "Alarm"]);
        let details: Vec<_> = rows.iter().map(ExtensionRow::detail).collect();
        assert_eq!(
            details,
            [
                "v1.2 · 请求新权限 · 离线",
                "待批准 · 离线",
                "v1.2 · 已启用 · 在线",
                "v1.2 · 已启用 · 离线",
                "v1.2 · 已启用 · 离线",
                "v1.2 · 已停用 · 离线",
            ]
        );
        assert_eq!(rows[2].spoken(), "Echo，机器人，v1.2 · 已启用 · 在线");
        assert_eq!(rows[1].initial(), "骰");
    }

    /// A member's row says what the bot does, or whether it is online
    /// while it says nothing; an admin's keeps the version and the state.
    #[test]
    fn a_members_row_says_what_the_bot_does() {
        let dice = ExtensionInfo {
            about: "掷骰子".into(),
            online: true,
            ..approved(5, "Dice", WANTS)
        };
        let quiet = approved(6, "Echo", WANTS);
        let list = [dice, quiet];
        let lines = |manage| -> Vec<String> {
            (extension_rows(&list, manage).iter())
                .map(ExtensionRow::line)
                .collect()
        };
        assert_eq!(lines(false), ["掷骰子", "离线"]);
        assert_eq!(
            lines(true),
            ["v1.2 · 已启用 · 在线", "v1.2 · 已启用 · 离线"]
        );
        let member = extension_page(&server(false), &list).unwrap();
        assert!(member.rows.iter().all(|r| !r.manage));
        assert_eq!(member.rows[0].spoken(), "Dice，机器人，掷骰子");
        let admin = extension_page(&server(true), &list).unwrap();
        assert!(admin.rows.iter().all(|r| r.manage));
    }

    /// Every member sees the page; only an online admin adds. A server
    /// before extensions, or one not online, shows none.
    #[test]
    fn every_member_sees_the_page_and_an_admin_adds() {
        let list = [extension(5, "Dice")];
        let admin = extension_page(&server(true), &list).unwrap();
        assert!(admin.add);
        assert_eq!(admin.rows.len(), 1);
        let member = extension_page(&server(false), &list).unwrap();
        assert!(!member.add);
        assert_eq!(member.rows.len(), admin.rows.len());
        let mut older = server(true);
        older.room.as_mut().unwrap().extensions = false;
        assert_eq!(extension_page(&older, &list), None);
        let off = Server {
            status: Status::Off,
            ..server(true)
        };
        assert_eq!(extension_page(&off, &list), None);
        assert_eq!(extension_page(&server(false), &[]).unwrap().rows, []);
    }

    /// A bot that asks to hear its commands shows that ask right after
    /// appearing in the bot list.
    #[test]
    fn the_sheet_lists_the_commands_scope_after_presence() {
        let e = ExtensionInfo {
            wants: Scopes::ALL,
            ..extension(5, "Dice")
        };
        let sheet = extension_sheet(&server(true), std::slice::from_ref(&e), e.id).unwrap();
        let labels: Vec<_> = sheet.scopes.iter().map(|s| s.label.get()).collect();
        assert_eq!(labels[..2], ["显示在机器人列表", "接收发给它的命令"]);
        assert_eq!(labels.len(), 6);
        assert_eq!(labels[5], "读取成员上下线和语音状态");
    }

    /// The sheet lists each scope asked for or held, marks those asked
    /// for since an admin last decided, and starts its switches at the
    /// grant with what is new switched on. Its buttons follow the state,
    /// for an admin alone, and a switch goes at once only on an extension
    /// with nothing new to decide.
    #[test]
    fn the_sheet_follows_the_state_and_the_role() {
        let sheet = |e: ExtensionInfo, admin| {
            extension_sheet(&server(admin), std::slice::from_ref(&e), e.id).unwrap()
        };
        use ExtensionButton::{Approve, Disable, Enable, Remove};

        let pending = sheet(extension(5, "Dice"), true);
        let rows: Vec<_> = (pending.scopes.iter())
            .map(|s| (s.label.get(), s.wanted, s.granted, s.new))
            .collect();
        assert_eq!(
            rows,
            [
                ("显示在机器人列表", true, false, false),
                ("读取提到它的消息", true, false, false),
                ("发消息", true, false, false),
            ]
        );
        assert_eq!(pending.chosen, WANTS);
        assert_eq!(pending.buttons, [Approve, Remove]);
        assert!(pending.manage && !pending.at_once);

        // An admin left 读取提到它的消息 out; its program then asked for
        // 发消息 too.
        let was = Scopes::PRESENCE | Scopes::CHAT_MENTIONS;
        let more = sheet(asks_more(5, "Dice", Scopes::PRESENCE, was), true);
        let new: Vec<_> = (more.scopes.iter()).map(|s| (s.granted, s.new)).collect();
        assert_eq!(new, [(true, false), (false, false), (false, true)]);
        assert_eq!(more.chosen, Scopes::PRESENCE | Scopes::CHAT_WRITE);
        assert_eq!(more.buttons, [Approve, Disable, Remove]);
        assert!(!more.at_once);

        let narrowed = sheet(approved(5, "Dice", Scopes::PRESENCE), true);
        assert!(narrowed.scopes.iter().all(|s| !s.new));
        assert_eq!(narrowed.row.state, ExtensionState::Active);
        assert_eq!(narrowed.chosen, Scopes::PRESENCE);
        assert_eq!(narrowed.buttons, [Disable, Remove]);
        assert!(narrowed.at_once);

        // A scope granted that the program no longer asks for still shows.
        let narrower = ExtensionInfo {
            wants: Scopes::PRESENCE,
            ..approved(5, "Dice", Scopes::PRESENCE | Scopes::CHAT_READ)
        };
        let active = sheet(narrower, true);
        let held: Vec<_> = (active.scopes.iter())
            .map(|s| (s.label.get(), s.wanted, s.granted))
            .collect();
        assert_eq!(
            held,
            [
                ("显示在机器人列表", true, true),
                ("读取所有消息", false, true)
            ]
        );
        assert_eq!(active.chosen, Scopes::PRESENCE | Scopes::CHAT_READ);
        assert_eq!(active.buttons, [Disable, Remove]);
        assert!(active.at_once);

        let off = ExtensionInfo {
            enabled: false,
            ..approved(5, "Dice", WANTS)
        };
        assert_eq!(sheet(off.clone(), true).buttons, [Enable, Remove]);
        let read = sheet(off, false);
        assert!(!read.manage && !read.at_once);
        assert_eq!(read.buttons, []);
        assert_eq!(read.scopes.len(), 3, "a member reads every grant");

        let list = [extension(5, "Dice")];
        assert_eq!(extension_sheet(&server(true), &list, UserId([6; 32])), None);
    }

    /// A member reads the grant itself, with what is new marked apart;
    /// only an admin's switches start at the draft they would approve.
    #[test]
    fn a_member_reads_the_grant_and_an_admin_the_draft() {
        let sheet = |e: ExtensionInfo, admin| {
            extension_sheet(&server(admin), std::slice::from_ref(&e), e.id).unwrap()
        };
        let pending = sheet(extension(5, "Dice"), false);
        assert_eq!(pending.chosen, Scopes::NONE, "nothing granted yet");
        let was = Scopes::PRESENCE | Scopes::CHAT_MENTIONS;
        let more = sheet(asks_more(5, "Dice", Scopes::PRESENCE, was), false);
        assert_eq!(more.chosen, Scopes::PRESENCE);
        let new: Vec<_> = (more.scopes.iter()).map(|s| (s.granted, s.new)).collect();
        assert_eq!(new, [(true, false), (false, false), (false, true)]);
        let draft = sheet(asks_more(5, "Dice", Scopes::PRESENCE, was), true);
        assert_eq!(draft.chosen, Scopes::PRESENCE | Scopes::CHAT_WRITE);
    }

    /// A list that changes under the sheet keeps each switch the admin
    /// turned; a scope new to the sheet starts as the sheet starts it.
    #[test]
    fn a_list_update_keeps_the_switches_the_admin_turned() {
        let sheet = |e: ExtensionInfo| {
            extension_sheet(&server(true), std::slice::from_ref(&e), e.id).unwrap()
        };
        let before = sheet(extension(5, "Dice"));
        let draft = ExtensionSheet::toggled(before.chosen, Scopes::CHAT_MENTIONS, false);
        let after = sheet(ExtensionInfo {
            wants: WANTS | Scopes::CHAT_READ,
            ..extension(5, "Dice")
        });
        assert_eq!(
            after.kept(&before, draft),
            (WANTS | Scopes::CHAT_READ) - Scopes::CHAT_MENTIONS
        );
        assert_eq!(after.kept(&before, before.chosen), after.chosen);
        assert_eq!(before.kept(&before, draft), draft, "no change");

        // A switch that went at once gives way to the grant the server
        // states.
        let active = sheet(approved(5, "Dice", WANTS));
        let off = ExtensionSheet::toggled(WANTS, Scopes::CHAT_WRITE, false);
        assert_eq!(active.kept(&active, off), off, "until the server answers");
        let answered = sheet(approved(5, "Dice", Scopes::PRESENCE));
        assert_eq!(answered.kept(&active, off), Scopes::PRESENCE);
    }

    /// A page left open shows each grant the server states: the switch an
    /// admin turned on goes off as another admin takes the scope away.
    #[test]
    fn a_switch_shows_the_grant_another_admin_changed() {
        let runtime = nsh_core::element::Runtime::default();
        let _entered = runtime.enter();
        let sheet = |grant| {
            let e = approved(5, "Dice", grant);
            extension_sheet(&server(true), std::slice::from_ref(&e), e.id)
        };
        let shown = signal(None);
        let switches = ExtensionSwitches::new(move || shown.get());
        let chosen = || untracked(|| switches.chosen());
        shown.set(sheet(Scopes::PRESENCE));
        assert_eq!(chosen(), Scopes::PRESENCE, "as the list comes");
        switches.turn(Scopes::CHAT_WRITE, true);
        let both = Scopes::PRESENCE | Scopes::CHAT_WRITE;
        assert_eq!(chosen(), both, "until the server answers");
        shown.set(sheet(both));
        assert_eq!(chosen(), both);
        shown.set(sheet(Scopes::PRESENCE));
        assert_eq!(chosen(), Scopes::PRESENCE);
    }

    /// The sheet shows the key's fingerprint as the runner prints it, and
    /// the whole key to copy, so an admin approves the program they mean.
    #[test]
    fn the_sheet_shows_the_key_the_runner_prints() {
        let e = extension(5, "Dice");
        let sheet = extension_sheet(&server(false), std::slice::from_ref(&e), e.id).unwrap();
        assert_eq!(sheet.fingerprint, "0505 0505 0505 0505");
        assert_eq!(sheet.fingerprint, howl_client::fingerprint(&e.id.0));
        assert_eq!(sheet.key, "05".repeat(32));
    }

    /// A new name waits for an admin as new scopes do, and the sheet
    /// shows it.
    #[test]
    fn a_new_name_waits_on_the_sheet() {
        let renamed = ExtensionInfo {
            new_name: Some("Dice 2".into()),
            ..approved(5, "Dice", WANTS)
        };
        assert_eq!(ExtensionState::of(&renamed), ExtensionState::WantsName);
        assert_eq!(ExtensionState::WantsName.label().get(), "请求改名");
        let list = std::slice::from_ref(&renamed);
        let sheet = extension_sheet(&server(true), list, renamed.id).unwrap();
        assert_eq!(sheet.new_name.as_deref(), Some("Dice 2"));
        assert_eq!(sheet.row.name, "Dice");
        use ExtensionButton::{Approve, Disable, Remove};
        assert_eq!(sheet.buttons, [Approve, Disable, Remove]);
        let both = ExtensionInfo {
            decided: Scopes::PRESENCE,
            ..renamed
        };
        assert_eq!(ExtensionState::of(&both), ExtensionState::WantsMore);
    }

    #[test]
    fn a_switch_turns_one_scope() {
        let chosen = Scopes::PRESENCE | Scopes::CHAT_WRITE;
        let on = ExtensionSheet::toggled(chosen, Scopes::CHAT_READ, true);
        assert_eq!(on, chosen | Scopes::CHAT_READ);
        let off = ExtensionSheet::toggled(chosen, Scopes::PRESENCE, false);
        assert_eq!(off, Scopes::CHAT_WRITE);
        assert_eq!(ExtensionSheet::toggled(off, Scopes::PRESENCE, false), off);
    }

    /// Only a removal asks first.
    #[test]
    fn only_a_removal_asks_first() {
        use ExtensionButton::{Approve, Disable, Enable, Remove};
        for button in [Approve, Disable, Enable] {
            assert_eq!(button.confirm("Dice"), None);
            assert!(!button.is_danger());
        }
        let question = Remove.confirm("Dice").unwrap();
        assert_eq!(question.title, "移除扩展“Dice”？");
        assert_eq!(question.action, strings::REMOVE_EXTENSION);
        assert!(Remove.is_danger());
    }

    /// The link asked for takes only its own answer: the link and its
    /// note, or the refusal's line.
    #[test]
    fn the_link_asked_for_takes_only_its_own_answer() {
        let invite = Invite {
            addr: "h:1".into(),
            key: KEY,
            token: Some(howl_client::Token([4; 16])),
            channel: None,
        };
        let answer = |server, request, link| Update::ExtensionLink {
            server,
            request,
            link,
        };
        let mut asked = ExtensionLinkAsk::new(KEY, 3);
        assert_eq!(asked.line(), None);
        assert!(!asked.answer(&answer(KEY, 2, Ok(invite.clone()))));
        assert!(!asked.answer(&answer(ServerKey([8; 32]), 3, Ok(invite.clone()))));
        assert_eq!(asked.made, Made::Waiting);
        assert!(asked.answer(&answer(KEY, 3, Ok(invite.clone()))));
        assert_eq!(asked.made, Made::Link(invite.link()));
        assert_eq!(asked.line(), Some(strings::EXTENSION_LINK_NOTE));
        assert!(
            !asked.answer(&answer(KEY, 3, Err(Denied::NotAdmin))),
            "once"
        );

        let mut refused = ExtensionLinkAsk::new(KEY, 4);
        assert!(refused.answer(&answer(KEY, 4, Err(Denied::TooManyInvites))));
        assert_eq!(refused.line(), Some(strings::DENIED_TOO_MANY_INVITES));
    }
}
