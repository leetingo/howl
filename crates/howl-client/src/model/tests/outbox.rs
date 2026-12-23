use super::*;

#[test]
fn an_avatar_goes_with_each_login_and_up_once_the_server_lacks_it() {
    let mut t = T::new();
    let out = t.act(set_avatar(None));
    assert!(matches!(
        &out[..],
        [Out::Make {
            shape: Shape::Avatar,
            ..
        }]
    ));
    assert_eq!(t.made(&out, Ok(face(1))).0, None);
    let avatar = Img {
        hash: hash(1),
        state: ready(&t, 1),
    };
    assert_eq!(t.settings().avatar, Some(avatar));

    let out = t.act(Action::Connect(A));
    assert!(
        out.iter()
            .any(|o| matches!(o, Out::Dial { avatar, .. } if *avatar == Some(hash(1))))
    );
    // The Welcome lists Ann with none: the server lacks the blob.
    let a = T::dialed(&out, A);
    let out = t.event(A, a, welcome(vec!["Lobby".into()], vec![]));
    assert!(out.contains(&Out::Put(A, hash(1))));
    assert_eq!(t.blob(A, a, BlobEvent::Stored(hash(1))), [set(Some(1))]);

    // A server that has the blob takes it at the login.
    let b = T::dialed(&t.act(Action::Connect(B)), B);
    let welcome = LinkEvent::Welcome {
        users: vec![User {
            name: "Ann".into(),
            avatar: Some(hash(1)),
            ..user(1, 1)
        }],
        server: ServerInfo {
            channels: vec![ChannelInfo::new(LOBBY, "Lobby")],
            ..ServerInfo::default()
        },
        version: VERSION,
        rev: WIRE_REV,
    };
    let out = t.event(B, b, welcome);
    assert!(
        !out.iter()
            .any(|o| matches!(o, Out::Put(..) | Out::Send(_, ClientMsg::SetAvatar(_))))
    );

    // This server's own avatar goes in its place, and is the setting once
    // stored; without it, the global one comes back, stored again.
    let out = t.act(set_avatar(Some(A)));
    assert_eq!(t.made(&out, Ok(face(2))).1, [Out::Put(A, hash(2))]);
    assert_eq!(t.server(A).avatar, None, "not stored yet");
    assert_eq!(t.blob(A, a, BlobEvent::Stored(hash(2))), [set(Some(2))]);
    let own = t.server(A).avatar.map(|i| i.hash);
    assert_eq!(own, Some(hash(2)));
    let back = t.act(Action::SetAvatar {
        server: Some(A),
        image: None,
    });
    assert_eq!(back, [Out::Put(A, hash(1))]);
    assert_eq!(t.blob(A, a, BlobEvent::Stored(hash(1))), [set(Some(1))]);
    let none = t.act(Action::SetAvatar {
        server: None,
        image: None,
    });
    let to_b = Out::Send(B, ClientMsg::SetAvatar(None));
    assert_eq!(none, [set(None), to_b]);
}

#[test]
fn a_picture_goes_once_both_blobs_are_stored_and_text_goes_at_once() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let p = picture(1);
    let (kept, out) = t.show(p);
    assert_eq!(kept, Some(Ok(())));
    assert_eq!(out, [Out::Put(A, p.full), Out::Put(A, p.thumb)]);
    let shown = t.image(A, 0);
    assert_eq!((shown.width, shown.height), (1600, 1200));
    assert_eq!(shown.thumb.state, ready(&t, 101), "the core made it");
    let say = |text: &str, image| {
        let text = text.into();
        let file = None;
        Out::Send(
            A,
            ClientMsg::Say {
                channel: Some(LOBBY),
                say_id: ANY,
                text,
                mentions: Vec::new(),
                image,
                file,
                command: None,
                reply: None,
                sticker: None,
            },
        )
    };
    let (kept, after) = t.say("after");
    let after_echo = echo(&after, 5);
    assert_eq!((kept, masked(after)), (true, vec![say("after", None)]));
    assert_eq!(t.blob(A, link, BlobEvent::Stored(p.full)), []);
    // A picture needs no text, but text alone does.
    let q = picture(2);
    let (_, out) = t.show(q);
    assert_eq!(out, [Out::Put(A, q.full), Out::Put(A, q.thumb)]);
    assert_eq!(t.m.say(A, LOBBY, "", None, None), Err(NotSent::Empty));
    // The second picture's blobs are stored first, but it waits for the
    // first picture.
    t.blob(A, link, BlobEvent::Stored(q.full));
    assert_eq!(t.blob(A, link, BlobEvent::Stored(q.thumb)), []);
    let out = t.blob(A, link, BlobEvent::Stored(p.thumb));
    let pictures = echoes(&out, 6);
    assert_eq!(masked(out), [say("", Some(p)), say("", Some(q))]);
    t.msg(A, link, heard(1, after_echo));
    for chat in pictures {
        t.msg(A, link, heard(1, chat));
    }
    let sent = Delivery::Sent;
    assert_eq!(t.said(A), [s("after", sent), s("", sent), s("", sent)]);
}

/// The server may let a blob go once a message named it, so each message
/// uploads its blobs again, even after a failed upload.
#[test]
fn each_message_uploads_its_blobs_again() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let p = picture(1);
    t.show(p);
    t.blob(A, link, BlobEvent::Stored(p.full));
    t.blob(A, link, BlobEvent::Stored(p.thumb));
    let (_, out) = t.show(p);
    assert_eq!(out, [Out::Put(A, p.full), Out::Put(A, p.thumb)]);
    t.blob(A, link, BlobEvent::Unstored(p.full));
    t.blob(A, link, BlobEvent::Stored(p.thumb));
    let (_, out) = t.show(p);
    assert_eq!(out, [Out::Put(A, p.full), Out::Put(A, p.thumb)]);
}

#[test]
fn a_picture_whose_upload_failed_fails_and_lets_the_next_message_go() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let (p, q) = (picture(1), picture(2));
    t.show(p);
    t.show(q);
    t.blob(A, link, BlobEvent::Stored(q.full));
    t.blob(A, link, BlobEvent::Stored(q.thumb));
    let out = t.blob(A, link, BlobEvent::Unstored(p.full));
    let next = ClientMsg::Say {
        channel: Some(LOBBY),
        say_id: ANY,
        text: String::new(),
        mentions: Vec::new(),
        image: Some(q),
        file: None,
        command: None,
        reply: None,
        sticker: None,
    };
    assert_eq!(masked(out), [Out::Send(A, next)]);
    assert_eq!(t.said(A)[0], s("", Delivery::Failed));
    // A resend tries the upload again.
    let id = t.chat(A).unwrap().messages[0].id;
    let out = t.resend(id);
    assert!(out.contains(&Out::Put(A, p.full)));
    // Pictures still on their way fail with the link.
    t.event(A, link, LinkEvent::Lost(Failure::Dropped));
    assert!(t.said(A).iter().all(|l| l.1 == Delivery::Failed));
}

/// On a server before wire revision 3, a picture goes only to the channel
/// it was said in: one whose upload ends after the user moved fails there,
/// to be sent again from there.
#[test]
fn a_picture_does_not_follow_the_user_to_another_channel() {
    let mut t = T::new();
    let link = t.online_at(A, vec![], 2);
    let p = picture(1);
    t.show(p);
    t.join(link, 2);
    t.blob(A, link, BlobEvent::Stored(p.full));
    let out = t.blob(A, link, BlobEvent::Stored(p.thumb));
    assert!(!out.iter().any(|o| matches!(o, Out::Send(..))), "{out:?}");
    t.join(link, 1);
    assert_eq!(t.said(A), [s("", Delivery::Failed)]);
    let id = t.chat(A).unwrap().messages[0].id;
    t.resend(id);
    t.blob(A, link, BlobEvent::Stored(p.full));
    let out = t.blob(A, link, BlobEvent::Stored(p.thumb));
    let say = ClientMsg::Say {
        channel: Some(LOBBY),
        say_id: ANY,
        text: String::new(),
        mentions: Vec::new(),
        image: Some(p),
        file: None,
        command: None,
        reply: None,
        sticker: None,
    };
    assert_eq!(masked(out), [Out::Send(A, say)]);
}

/// A server that lost a blob between its upload and the message denies
/// the message: the image goes once more, then is not saved.
#[test]
fn an_image_setting_denied_for_its_blob_goes_once_more() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let out = t.act(server_icon(Some(vec![1])));
    t.made(&out, Ok(face(1)));
    let icon = || Out::Send(A, ClientMsg::SetServerIcon(Some(hash(1))));
    assert_eq!(t.blob(A, link, BlobEvent::Stored(hash(1))), [icon()]);
    let denied = ServerMsg::Denied(Denied::NoImage);
    assert_eq!(t.msg(A, link, denied.clone()), [Out::Put(A, hash(1))]);
    assert_eq!(t.blob(A, link, BlobEvent::Stored(hash(1))), [icon()]);
    assert_eq!(t.room(A).notice, None);
    assert_eq!(t.msg(A, link, denied), []);
    assert_eq!(t.bad_images(), [ImageError::NotSaved]);
}

/// A failed file goes again only within the server's limit as it is now:
/// one over a limit lowered since stays failed, goes nowhere, and the
/// answer names the limit, as for a new file.
#[test]
fn a_resent_file_over_the_servers_limit_now_stays_failed() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    let out = t.ask();
    let file = Made::File(hash(7), Content::Bytes(vec![1; 1000]));
    assert_eq!(t.made(&out, Ok(file)).0, Some(Ok(())));
    t.blob(A, link, BlobEvent::Unstored(hash(7)));
    assert_eq!(t.said(A), [s("", Delivery::Failed)]);
    let info = ServerInfo {
        max_file: Some(500),
        ..two_channels()
    };
    t.msg(A, link, ServerMsg::Server(info));
    let id = t.chat(A).unwrap().messages[0].id;
    assert_eq!(t.m.resend(id), Err(NotSent::TooLarge { max: 500 }));
    assert_eq!(t.step(), [], "nothing goes");
    assert_eq!(t.said(A), [s("", Delivery::Failed)]);
}
