use super::*;

/// What only an admin may do goes to an online server as asked, but for
/// a server name it would refuse; offline, nothing goes.
#[test]
fn admin_changes_go_only_to_an_online_server() {
    let mut t = T::new();
    let change = |change| Action::Admin { server: A, change };
    assert_eq!(t.act(change(AdminChange::ServerName("杭州".into()))), []);
    t.online(A, vec![user(2, 1)]);
    let bob = UserId([2; 32]);
    for (change, msg) in [
        (AdminChange::Remove(bob), ClientMsg::Remove(bob)),
        (AdminChange::Kick(bob), ClientMsg::Kick(bob)),
        (
            AdminChange::Silence {
                user: bob,
                silenced: true,
            },
            ClientMsg::Silence {
                id: bob,
                silenced: true,
            },
        ),
        (
            AdminChange::SetAdmin {
                user: bob,
                admin: true,
            },
            ClientMsg::SetAdmin {
                id: bob,
                admin: true,
            },
        ),
        (
            AdminChange::ServerName("杭州".into()),
            ClientMsg::SetServerName("杭州".into()),
        ),
    ] {
        assert_eq!(
            t.act(Action::Admin { server: A, change }),
            [Out::Send(A, msg)]
        );
    }
    assert_eq!(t.act(change(AdminChange::ServerName(" 杭州".into()))), []);
    // The server closes the link for a bitrate past its ceiling.
    let link = t.link(A);
    let ceiling = ServerInfo {
        relay_ceiling: 5_000_000,
        ..two_channels()
    };
    t.msg(A, link, ServerMsg::Server(ceiling));
    let relay = |b| change(AdminChange::RelayBitrate(b));
    assert_eq!(
        t.act(relay(5_000_000)),
        [Out::Send(A, ClientMsg::SetRelayBitrate(5_000_000))]
    );
    assert_eq!(t.act(relay(5_000_001)), []);
    assert_eq!(t.act(relay(1_000_000)), []);
    assert_eq!(
        t.act(Action::ListMembers(A)),
        [Out::Send(A, ClientMsg::Members)]
    );
}

/// Invite links always come from the server, in bounds it takes.
#[test]
fn an_invite_link_comes_from_the_server() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.m.updates();
    let ask = |days, admin| Action::CreateInvite {
        server: A,
        days,
        admin,
        request: 7,
    };
    assert_eq!(
        t.act(ask(200, false)),
        [Out::Send(
            A,
            ClientMsg::Invite {
                days: 30,
                admin: false
            }
        )]
    );
    t.msg(
        A,
        link,
        ServerMsg::Invite {
            token: Token([4; 16]),
            expires: 0,
            addr: Some("voice.example.com:7878".into()),
        },
    );
    let invite = Invite {
        addr: "voice.example.com:7878".into(),
        key: A,
        token: Some(Token([4; 16])),
        channel: None,
    };
    let answers = |t: &mut T| -> Vec<Update> {
        (t.m.updates().into_iter())
            .filter(|u| matches!(u, Update::Invite { .. } | Update::Members { .. }))
            .collect()
    };
    assert_eq!(
        answers(&mut t),
        [Update::Invite {
            server: A,
            request: 7,
            invite: Ok(invite.clone())
        }]
    );
    assert_eq!(answers(&mut t), [], "once");

    assert_eq!(
        t.act(ask(7, true)),
        [Out::Send(
            A,
            ClientMsg::Invite {
                days: 7,
                admin: true
            }
        )]
    );
    t.msg(A, link, ServerMsg::Members(Vec::new()));
    assert_eq!(
        answers(&mut t),
        [Update::Members {
            server: A,
            members: Vec::new()
        }]
    );
}

/// The server answers each invite request once, in order: each answer
/// names its request, a refusal ends its request too and shows in the
/// room, and an answer with no request waiting is ignored.
#[test]
fn each_invite_answer_names_its_request() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let ask = |admin, request| Action::CreateInvite {
        server: A,
        days: 7,
        admin,
        request,
    };
    for (admin, request) in [(true, 1), (false, 2), (false, 3), (false, 4)] {
        t.act(ask(admin, request));
    }
    t.m.updates();
    let granted = |n| ServerMsg::Invite {
        token: Token([n; 16]),
        expires: 0,
        addr: None,
    };
    t.msg(A, link, ServerMsg::InviteDenied(Denied::NotAdmin));
    t.msg(A, link, ServerMsg::Denied(Denied::LastAdmin));
    t.msg(A, link, granted(2));
    t.msg(A, link, ServerMsg::InviteDenied(Denied::TooManyInvites));
    t.msg(A, link, granted(4));
    t.msg(A, link, granted(5));
    let answers: Vec<_> = (t.m.updates().into_iter())
        .filter_map(|u| match u {
            Update::Invite {
                request, invite, ..
            } => Some((request, invite.map(|i| i.token))),
            _ => None,
        })
        .collect();
    let token = |n| Ok(Some(Token([n; 16])));
    assert_eq!(
        answers,
        [
            (1, Err(Denied::NotAdmin)),
            (2, token(2)),
            (3, Err(Denied::TooManyInvites)),
            (4, token(4)),
        ]
    );
    let notice = t.room(A).notice.unwrap();
    assert_eq!(notice.kind, NoticeKind::Denied(Denied::TooManyInvites));
}

/// An unsolicited ServerMsg::Invite (no pending request on this session) is
/// ignored so a server cannot overwrite the user's clipboard.
#[test]
fn unsolicited_server_invite_is_ignored() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.m.updates();
    t.msg(
        A,
        link,
        ServerMsg::Invite {
            token: Token([7; 16]),
            expires: 0,
            addr: None,
        },
    );
    let invites: Vec<_> =
        t.m.updates()
            .into_iter()
            .filter(|u| matches!(u, Update::Invite { .. }))
            .collect();
    assert!(
        invites.is_empty(),
        "unsolicited invite emitted: {invites:?}"
    );
}

/// Live events keep a listed member's name and role current, and one who
/// leaves was last seen then; a new member comes only with the server's
/// list, which the core asks for again after a reconnect.
#[test]
fn member_list_tracks_live_events_and_refreshes_from_the_server() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let me_admin = ServerMsg::Admin {
        id: ME,
        admin: true,
    };
    t.msg(A, link, me_admin);
    t.act(Action::ListMembers(A));
    t.m.updates();
    let bob = UserId([2; 32]);
    let cy = UserId([3; 32]);
    let info = |id, name: &str, admin, seen| howl_proto::MemberInfo {
        id,
        name: name.into(),
        color: Color::default(),
        admin,
        seen,
        silenced: false,
    };
    let ann = info(ME, "Ann", true, 1);
    t.msg(
        A,
        link,
        ServerMsg::Members(vec![ann.clone(), info(bob, "Bob", false, 2)]),
    );
    let last_members = |t: &mut T| -> Option<Vec<howl_proto::MemberInfo>> {
        t.m.updates().into_iter().rev().find_map(|u| match u {
            Update::Members { server, members } if server == A => Some(members),
            _ => None,
        })
    };
    assert_eq!(last_members(&mut t).unwrap().len(), 2);

    // A new member is not added from the event: the server's list brings
    // them.
    let mut cy_user = user(3, 1);
    cy_user.name = "Cy".into();
    let out = t.msg(A, link, ServerMsg::Joined(cy_user));
    assert!(out.contains(&Out::Send(A, ClientMsg::Members)), "{out:?}");
    assert_eq!(last_members(&mut t), None);
    let listed = vec![
        ann.clone(),
        info(bob, "Bob", false, 2),
        info(cy, "Cy", false, 7),
    ];
    t.msg(A, link, ServerMsg::Members(listed.clone()));
    assert_eq!(last_members(&mut t), Some(listed));

    // A bot is no member, so its coming asks for no list: a bot that links
    // again and again costs the members' requests nothing.
    let dice = User {
        bot: true,
        ..user(4, 1)
    };
    let out = t.msg(A, link, ServerMsg::Joined(dice));
    assert!(!out.contains(&Out::Send(A, ClientMsg::Members)), "{out:?}");

    // A known member's session changes the name and role, never `seen`.
    let mut bob_user = user(2, 1);
    bob_user.name = "Bobby".into();
    bob_user.admin = true;
    let out = t.msg(A, link, ServerMsg::Joined(bob_user));
    assert!(!out.contains(&Out::Send(A, ClientMsg::Members)), "{out:?}");
    t.msg(
        A,
        link,
        ServerMsg::Renamed {
            id: cy,
            name: "Cyrus".into(),
        },
    );
    assert_eq!(
        last_members(&mut t),
        Some(vec![
            ann,
            info(bob, "Bobby", true, 2),
            info(cy, "Cyrus", false, 7)
        ])
    );
    let left = now_ms();
    t.msg(A, link, ServerMsg::Left(bob));
    let seen: Vec<_> = (last_members(&mut t).unwrap().iter())
        .map(|m| m.seen)
        .collect();
    assert_eq!((seen[0], seen[2]), (1, 7), "no one else");
    assert!((left..=now_ms()).contains(&seen[1]), "{seen:?} at {left}");

    // Removed drops the member from the list.
    t.msg(A, link, ServerMsg::Removed(bob));
    let after_remove = last_members(&mut t).unwrap();
    assert!(!after_remove.iter().any(|m| m.id == bob));
    assert!(after_remove.iter().any(|m| m.id == cy));

    // Reconnect automatically re-requests ClientMsg::Members.
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link2 = T::dialed(&t.act(Action::NetworkChanged), A);
    let out = t.welcome(A, link2, &["Lobby"]);
    assert!(
        out.contains(&Out::Send(A, ClientMsg::Members)),
        "reconnect must re-request Members: {out:?}"
    );
}

/// Each list the front end asked for is asked for again at each new
/// session, as one open through a dropped link may have lost its answer;
/// the bans only while this user is an admin. A change of this user's
/// role asks again for the members and the invites, which the role
/// decides. Only an admin asks for the members again as one comes online
/// who is not listed.
#[test]
fn the_lists_asked_for_are_asked_again_at_each_session() {
    let mut t = T::new();
    let welcome_as = |admin| {
        let mut w = welcome(vec!["Lobby".into()], vec![]);
        if let LinkEvent::Welcome { users, .. } = &mut w {
            users.last_mut().unwrap().admin = admin;
        }
        w
    };
    let asks = |out: Vec<Out>| -> Vec<ClientMsg> {
        (out.into_iter())
            .filter_map(|o| match o {
                Out::Send(A, m @ (ClientMsg::Members | ClientMsg::Invites | ClientMsg::Bans)) => {
                    Some(m)
                }
                _ => None,
            })
            .collect()
    };
    t.act(Action::Connect(A));
    let link = t.link(A);
    assert_eq!(asks(t.event(A, link, welcome_as(true))), [], "none asked");
    t.act(Action::ListInvites(A));
    t.act(Action::ListBans(A));
    let again = |t: &mut T, link, admin| {
        t.event(A, link, LinkEvent::Lost(Failure::Dropped));
        let link = T::dialed(&t.act(Action::Connect(A)), A);
        (link, asks(t.event(A, link, welcome_as(admin))))
    };
    let (link, out) = again(&mut t, link, true);
    assert_eq!(out, [ClientMsg::Invites, ClientMsg::Bans]);
    let (link, out) = again(&mut t, link, false);
    assert_eq!(out, [ClientMsg::Invites], "no bans for a member");

    let role = |id, admin| ServerMsg::Admin { id, admin };
    assert_eq!(asks(t.msg(A, link, role(ME, true))), [ClientMsg::Invites]);
    assert_eq!(asks(t.msg(A, link, role(UserId([2; 32]), true))), []);

    t.act(Action::ListMembers(A));
    t.msg(A, link, ServerMsg::Members(Vec::new()));
    let came = |n| ServerMsg::Joined(user(n, 1));
    assert_eq!(asks(t.msg(A, link, came(3))), [ClientMsg::Members]);
    let both = [ClientMsg::Members, ClientMsg::Invites];
    assert_eq!(asks(t.msg(A, link, role(ME, false))), both);
    assert_eq!(asks(t.msg(A, link, came(4))), [], "no admin");
    assert_eq!(asks(t.msg(A, link, role(ME, true))), both);
}

/// A server removed while its list is on its way empties the list the
/// front end asked for; a server it never asked about sends nothing.
#[test]
fn removing_a_server_empties_the_member_list_asked_for() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(Action::ListMembers(A));
    let ann = howl_proto::MemberInfo {
        id: ME,
        name: "Ann".into(),
        color: Color::default(),
        admin: true,
        seen: 1,
        silenced: false,
    };
    t.msg(A, link, ServerMsg::Members(vec![ann]));
    t.m.updates();
    t.act(Action::ListMembers(A));
    t.act(Action::RemoveServer(A));
    t.act(Action::RemoveServer(B));
    let lists: Vec<_> = (t.m.updates().into_iter())
        .filter_map(|u| match u {
            Update::Members { server, members } => Some((server, members)),
            _ => None,
        })
        .collect();
    assert_eq!(lists, [(A, Vec::new())]);
}

/// The admin requests about channels go only for channels the room has,
/// and with names the server takes.
#[test]
fn channel_admin_requests_need_a_known_channel_and_a_valid_name() {
    let mut t = T::new();
    t.online(A, vec![]);
    let admin = |change| Action::Admin { server: A, change };
    let unknown = ChannelId(9);
    for change in [
        AdminChange::CreateChannel(" Games".into()),
        AdminChange::DeleteChannel(unknown),
        AdminChange::RenameChannel {
            channel: SIDE,
            name: String::new(),
        },
        AdminChange::PlaceChannel {
            channel: SIDE,
            before: Some(unknown),
        },
        AdminChange::MoveUser {
            user: ADMIN,
            channel: unknown,
        },
    ] {
        assert_eq!(t.act(admin(change.clone())), [], "{change:?}");
    }
    let sent = |change, msg| (admin(change), Out::Send(A, msg));
    for (action, out) in [
        sent(
            AdminChange::CreateChannel("Games".into()),
            ClientMsg::CreateChannel("Games".into()),
        ),
        sent(
            AdminChange::DeleteChannel(SIDE),
            ClientMsg::DeleteChannel(SIDE),
        ),
        sent(
            AdminChange::RenameChannel {
                channel: SIDE,
                name: "Play".into(),
            },
            ClientMsg::RenameChannel {
                channel: SIDE,
                name: "Play".into(),
            },
        ),
        sent(
            AdminChange::PlaceChannel {
                channel: SIDE,
                before: Some(LOBBY),
            },
            ClientMsg::PlaceChannel {
                channel: SIDE,
                before: Some(LOBBY),
            },
        ),
        sent(
            AdminChange::MoveUser {
                user: ADMIN,
                channel: SIDE,
            },
            ClientMsg::MoveUser {
                id: ADMIN,
                channel: SIDE,
            },
        ),
    ] {
        assert_eq!(t.act(action), [out]);
    }
}

/// What the user asks of the server as its link drops, as through the
/// apps' grace that still shows it online, goes once the next session
/// starts in the hold. A server ended for good keeps none of it.
#[test]
fn what_an_admin_asks_while_the_link_retries_goes_once_it_is_back() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let rename = || Action::Admin {
        server: A,
        change: AdminChange::ServerName("杭州".into()),
    };
    let token = Token([4; 16]);
    let asks = [
        rename(),
        Action::RevokeInvite { server: A, token },
        Action::CreateInvite {
            server: A,
            days: 7,
            admin: false,
            request: 9,
        },
    ];
    for ask in asks {
        assert_eq!(t.act(ask), [], "nothing goes while the link is down");
    }
    let link = T::dialed(&t.retry(A), A);
    let sent: Vec<_> = (t.welcome(A, link, &["Lobby"]).into_iter())
        .filter_map(|o| match o {
            Out::Send(A, msg) => Some(msg),
            _ => None,
        })
        .collect();
    let invite = ClientMsg::Invite {
        days: 7,
        admin: false,
    };
    for msg in [
        ClientMsg::SetServerName("杭州".into()),
        ClientMsg::Revoke(token),
        invite,
    ] {
        assert!(sent.contains(&msg), "{msg:?} in {sent:?}");
    }

    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    t.act(rename());
    t.act(Action::Disconnect(A));
    let link = T::dialed(&t.act(Action::Connect(A)), A);
    let out = t.welcome(A, link, &["Lobby"]);
    let renamed = Out::Send(A, ClientMsg::SetServerName("杭州".into()));
    assert!(!out.contains(&renamed), "a disconnect ends it: {out:?}");
}

/// A drop may take the answer to a request with it, so the next session in
/// the hold asks it again as it was, and its answer names the request. One
/// answered before the drop is not asked again.
#[test]
fn what_a_drop_left_unanswered_is_asked_again() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let invite = |days, admin, request| Action::CreateInvite {
        server: A,
        days,
        admin,
        request,
    };
    let granted = |n| ServerMsg::Invite {
        token: Token([n; 16]),
        expires: 0,
        addr: None,
    };
    t.act(invite(7, false, 1));
    t.msg(A, link, granted(1));
    t.act(invite(3, true, 2));
    t.act(Action::CreateExtensionLink {
        server: A,
        request: 3,
    });
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    t.m.updates();
    let link = T::dialed(&t.retry(A), A);
    let asked: Vec<_> = (t.welcome(A, link, &["Lobby"]).into_iter())
        .filter_map(|o| match o {
            Out::Send(A, m @ (ClientMsg::Invite { .. } | ClientMsg::ExtensionLink)) => Some(m),
            _ => None,
        })
        .collect();
    let (days, admin) = (3, true);
    let again = [ClientMsg::Invite { days, admin }, ClientMsg::ExtensionLink];
    assert_eq!(asked, again);

    t.msg(A, link, granted(2));
    let made = ServerMsg::ExtensionLink {
        token: Token([3; 16]),
        expires: 0,
        addr: None,
    };
    t.msg(A, link, made);
    let answers: Vec<_> = (t.m.updates().into_iter())
        .filter_map(|u| match u {
            Update::Invite {
                request,
                invite: Ok(link),
                ..
            }
            | Update::ExtensionLink {
                request,
                link: Ok(link),
                ..
            } => Some((request, link.token)),
            _ => None,
        })
        .collect();
    let token = |n| Some(Token([n; 16]));
    assert_eq!(answers, [(2, token(2)), (3, token(3))]);
}

/// What the user asks in a drop is kept only for the hold of that drop:
/// the apps' grace and the first retry. A retry that fails does not
/// extend it, the hold ends without another event and the room's notice
/// says the change went nowhere, and what is asked after it is not kept.
#[test]
fn what_an_admin_asks_in_a_drop_is_kept_only_for_its_hold() {
    let hold = ASKED_HOLD;
    let mut t = T::new();
    let link = t.online(A, vec![user(2, 1)]);
    let dropped = t.now;
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let rename = Action::Admin {
        server: A,
        change: AdminChange::ServerName("杭州".into()),
    };
    assert_eq!(t.act(rename), []);
    // The first retry fails; the second hangs.
    let link = T::dialed(&t.retry(A), A);
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    let link = T::dialed(&t.retry(A), A);
    assert_eq!(t.m.deadline(), Some(dropped + hold), "the hold's end");
    t.pass(dropped + hold - t.now);
    let notice = t.room(A).notice.map(|n| n.kind);
    assert_eq!(notice, Some(NoticeKind::NotDone));
    let kick = Action::Admin {
        server: A,
        change: AdminChange::Kick(UserId([2; 32])),
    };
    assert_eq!(t.act(kick), []);
    let out = t.welcome(A, link, &["Lobby"]);
    let late: Vec<_> = (out.iter())
        .filter(|o| {
            matches!(
                o,
                Out::Send(_, ClientMsg::SetServerName(_) | ClientMsg::Kick(_))
            )
        })
        .collect();
    assert!(late.is_empty(), "nothing after the hold: {late:?}");
}
