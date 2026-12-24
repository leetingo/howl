use super::*;

/// A step reports each block whose value changed, once, and nothing else.
#[test]
fn a_step_reports_only_the_blocks_that_changed() {
    let mut t = T::new();
    t.m.updates();
    let link = t.online(A, vec![user(2, 1)]);
    t.m.updates();
    let kinds = |t: &mut T| -> Vec<&'static str> {
        (t.m.updates().iter())
            .map(|u| match u {
                Update::Settings(_) => "settings",
                Update::Servers(_) => "servers",
                Update::Chat { .. } => "chat",
                Update::Stickers { .. } => "stickers",
                Update::Audio(_) => "audio",
                Update::Talk(_) => "talk",
                Update::Meter(_) => "meter",
                Update::Invite { .. }
                | Update::Members { .. }
                | Update::Recalled { .. }
                | Update::Drafts(_)
                | Update::Added { .. }
                | Update::Bans { .. }
                | Update::Invites { .. }
                | Update::Extensions { .. }
                | Update::ExtensionLink { .. }
                | Update::BadImage(_)
                | Update::Fetched { .. }
                | Update::Stats { .. } => "answer",
            })
            .collect()
    };
    t.msg(A, link, heard(1, chat(UserId([2; 32]), 1, "hi")));
    assert_eq!(
        kinds(&mut t),
        ["servers", "chat"],
        "the channel turns unread"
    );
    t.msg(A, link, heard(1, chat(UserId([2; 32]), 2, "again")));
    assert_eq!(kinds(&mut t), ["chat"]);
    t.event(A, link, LinkEvent::Rtt(Duration::from_millis(20)));
    assert_eq!(kinds(&mut t), ["servers"], "each ping adds to the link");
    t.act(Action::Disconnect(B));
    assert_eq!(kinds(&mut t), Vec::<&str>::new());
    t.act(Action::Join {
        server: A,
        channel: ChannelId(2),
    });
    assert_eq!(
        kinds(&mut t),
        ["settings", "servers", "chat"],
        "the move shows on its way; the mic waits for it"
    );
    let moved = ServerMsg::Moved {
        id: ME,
        channel: ChannelId(2),
        by: None,
    };
    t.msg(A, link, moved);
    assert_eq!(
        kinds(&mut t),
        ["settings", "servers"],
        "the chat shows already"
    );
}

/// The settings name this user and the server their voice reaches.
#[test]
fn the_settings_say_who_this_user_is_and_where_the_mic_goes() {
    let mut t = T::new();
    assert_eq!((t.settings().me, t.settings().talking_to), (ME, None));
    let link = t.online(A, vec![]);
    assert_eq!(t.settings().talking_to, Some(A));
    t.act(Action::SetMuted(true));
    assert_eq!(t.settings().talking_to, None);
    t.act(Action::SetMuted(false));
    let held = |muted| ServerMsg::State {
        id: ME,
        state: VoiceState {
            off: false,
            muted,
            deafened: false,
        },
    };
    t.msg(A, link, held(true));
    t.msg(A, link, held(false));
    assert_eq!(t.settings().talking_to, Some(A));
}
