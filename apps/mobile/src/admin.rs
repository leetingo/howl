//! What a member may ask of the server and its people, by howl-ui's
//! rules: the server menu, the actions on a person with the question a
//! removal asks first, the menu a long press on a person opens, a
//! channel's name, and why the server refused the last request.

use howl_ui::core::{ChannelId, Denied, FieldProblem, Server, ServerKey, UserId};
use howl_ui::language::Word;
use howl_ui::live::{self, core};
use howl_ui::scene::{self, Answer, Confirm, PersonAction};
use howl_ui::strings;
use howl_ui::task::outlive;
use nsh_base::{AlertDialogInput, MenuButtonItem};
use nsh_core::prelude::*;

use crate::state::{Sheet, State};

/// One item of the server menu. The card's invite key copies a member's
/// link, so the menu does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    AdminInvite,
    Invites,
    Settings,
    Members,
    Disconnect,
    Remove,
}

impl Choice {
    /// What the platform's menu reports when it is chosen.
    pub fn id(self) -> &'static str {
        match self {
            Choice::AdminInvite => "admin-invite",
            Choice::Invites => "invites",
            Choice::Settings => "settings",
            Choice::Members => "members",
            Choice::Disconnect => "disconnect",
            Choice::Remove => "remove-server",
        }
    }

    pub fn label(self) -> Word {
        match self {
            Choice::AdminInvite => strings::COPY_ADMIN_INVITE,
            Choice::Invites => strings::OPEN_INVITES,
            Choice::Settings => strings::SERVER_SETTINGS,
            Choice::Members => strings::MEMBERS,
            Choice::Disconnect => strings::DISCONNECT,
            Choice::Remove => strings::REMOVE_SERVER,
        }
    }
}

/// The server menu of `server`, in order; empty while it is not online.
pub fn choices(server: Option<&Server>) -> Vec<Choice> {
    let menu = scene::server_menu(server);
    [
        (menu.copy_admin_invite, Choice::AdminInvite),
        (menu.invites, Choice::Invites),
        (menu.server_settings, Choice::Settings),
        (menu.members, Choice::Members),
        (menu.disconnect, Choice::Disconnect),
        (menu.remove, Choice::Remove),
    ]
    .into_iter()
    .filter_map(|(offered, c)| offered.then_some(c))
    .collect()
}

/// The menu's items of `choices`.
pub fn items(choices: Vec<Choice>) -> Vec<MenuButtonItem> {
    (choices.into_iter())
        .map(|c| MenuButtonItem::new(c.id(), c.label().get()).destructive(c == Choice::Remove))
        .collect()
}

/// Runs the item of the shown server's menu whose id is `id`, while the
/// menu still offers it: a menu keeps the items it opened with.
pub fn choose(state: State, id: &str) {
    let Some(server) = untracked(|| state.live.server()) else {
        return;
    };
    let Some(choice) = choices(Some(&server)).into_iter().find(|c| c.id() == id) else {
        return;
    };
    match choice {
        Choice::AdminInvite => copy_invite(state, server.key, true),
        Choice::Invites => {
            state.live.invites_open(server.key);
            state.sheet.set(Some(Sheet::Invites(server.key)));
        }
        Choice::Settings => {
            core(|c| c.list_members(server.key));
            core(|c| c.list_extensions(server.key));
            state.sheet.set(Some(Sheet::ServerSettings(server.key)));
        }
        Choice::Members => {
            core(|c| c.list_members(server.key));
            core(|c| c.list_extensions(server.key));
            state.sheet.set(Some(Sheet::Members(server.key)));
        }
        Choice::Disconnect => state.disconnect(server.key),
        Choice::Remove => live::remove_server(&server, ask),
    }
}

/// Asks for a member's invite link of the shown server to copy, while
/// the server offers one.
pub fn copy_member_invite(state: State) {
    let Some(server) = untracked(|| state.live.server()) else {
        return;
    };
    if scene::server_menu(Some(&server)).copy_invite {
        copy_invite(state, server.key, false);
    }
}

/// Asks for an invite link of `server` to copy: an admin's if `admin`.
fn copy_invite(state: State, server: ServerKey, admin: bool) {
    let asked = core(|c| c.copy_invite(server, admin));
    state.live.invite.set(asked);
}

/// What the platform's menu reports when `action` is chosen.
pub fn action_id(action: PersonAction) -> &'static str {
    match action {
        PersonAction::GrantAdmin => "grant",
        PersonAction::RevokeAdmin => "revoke",
        PersonAction::Silence => "silence",
        PersonAction::Unsilence => "unsilence",
        PersonAction::Kick => "kick",
        PersonAction::Remove => "remove",
        PersonAction::Ban { .. } => "ban",
    }
}

/// A question before an action, as the system's alert; it resolves to
/// the button the user pressed.
pub fn ask(confirm: Confirm) -> impl Future<Output = Answer> + 'static {
    let mut alert = nsh_base::alert_dialog()
        .title(confirm.title)
        .description(confirm.description.get())
        .cancel(Answer::CANCEL_ID, strings::CANCEL.get());
    alert = match confirm.destructive {
        true => alert.destructive(Answer::ACTION_ID, confirm.action.get()),
        false => alert.action(Answer::ACTION_ID, confirm.action.get()),
    };
    if let Some(also) = confirm.also {
        alert = alert.destructive(Answer::ALSO_ID, also.get());
    }
    let answer = alert.show();
    async move { Answer::from_action_id(answer.await.ok().and_then(|r| r.action).as_deref()) }
}

/// Asks for a channel's name in the system's alert, `title` over it,
/// `start` in its field and `action` on its button, and gives it to
/// `send`. A name the core refuses asks again, with the name kept and why
/// under the title; the server's own refusal comes as the room's notice.
pub fn ask_name(
    title: Word,
    action: Word,
    start: String,
    send: impl Fn(&str) -> Option<Result<(), FieldProblem>> + 'static,
) {
    outlive(async move {
        let mut typed = start;
        let mut why: Option<Word> = None;
        loop {
            let field = AlertDialogInput::new()
                .default_value(typed.clone())
                .placeholder(strings::CHANNEL_NAME.get())
                .select_text_on_focus(true)
                .required(true);
            let mut alert = nsh_base::alert_dialog()
                .title(title.get())
                .input(field)
                .cancel("cancel", strings::CANCEL.get())
                .action("name", action.get());
            if let Some(why) = why {
                alert = alert.description(why.get());
            }
            let Ok(answer) = alert.show().await else {
                return;
            };
            if answer.action.as_deref() != Some("name") {
                return;
            }
            typed = answer.value.map(|v| v.to_string()).unwrap_or_default();
            match send(&typed) {
                Some(Err(problem)) => why = Some(problem.line()),
                _ => return,
            }
        }
    });
}

/// What this user may do to `user` on `server` as an admin, while both
/// are there.
pub fn admin_actions(state: State, server: ServerKey, user: UserId) -> Vec<PersonAction> {
    let shown = state.live.server().filter(|s| s.key == server);
    match (shown, state.member_on(server, user)) {
        (Some(s), Some(m)) => scene::person_menu(&s, user, m.admin, m.silenced),
        _ => Vec::new(),
    }
}

/// What a long press on `user` offers this user as an admin of the shown
/// server: 移动到 with the channels `scene::move_targets` gives, then the
/// actions of `scene::person_menu`. Empty for anyone else.
fn held_items(state: State, user: UserId) -> Vec<MenuButtonItem> {
    let Some(server) = state.live.server() else {
        return Vec::new();
    };
    let targets = scene::move_targets(&server, user);
    let moves = (!targets.is_empty()).then(|| {
        let to = targets
            .into_iter()
            .map(|c| MenuButtonItem::new(move_id(c.id), c.name));
        MenuButtonItem::submenu(strings::MOVE_TO.get(), to)
    });
    let actions = admin_actions(state, server.key, user)
        .into_iter()
        .map(|a| MenuButtonItem::new(action_id(a), a.label().get()).destructive(a.is_danger()));
    moves.into_iter().chain(actions).collect()
}

fn move_id(channel: ChannelId) -> String {
    format!("move-{}", channel.0)
}

/// `trigger`, a person's row or card, with the system's menu of
/// `held_items` on a long press; none while it is empty.
pub fn held(state: State, user: UserId, trigger: View) -> impl IntoElement {
    let items = move || held_items(state, user);
    let name = move || {
        (state.member(user))
            .map(|m| scene::full_name(&m.name, m.suffix.as_deref(), false))
            .unwrap_or_default()
    };
    nsh_base::context_menu()
        .items(items)
        .disabled(move || items().is_empty())
        .title(move || Some(SharedString::from(name())))
        .on_select(move |id: &SharedString| held_chosen(state, user, id))
        .trigger(trigger)
}

/// Runs the item `id` of `held_items`, while the menu still offers it.
fn held_chosen(state: State, user: UserId, id: &str) {
    let Some(server) = untracked(|| state.live.server()) else {
        return;
    };
    let targets = || scene::move_targets(&server, user).into_iter();
    if let Some(to) = targets().find(|c| move_id(c.id) == id) {
        core(|c| c.move_user(server.key, user, to.id));
        return;
    }
    let actions = untracked(|| admin_actions(state, server.key, user));
    let Some(action) = actions.into_iter().find(|a| action_id(*a) == id) else {
        return;
    };
    let Some(m) = state.member_on(server.key, user) else {
        return;
    };
    let who = (m.name.as_str(), m.suffix.as_deref());
    state
        .live
        .person_action(server.key, user, who, action, || {}, ask);
}

/// Why the shown server refused this user's last request, for the
/// notice's while.
pub fn denied(state: State) -> Option<Denied> {
    scene::denied(&state.live.server()?)
}
