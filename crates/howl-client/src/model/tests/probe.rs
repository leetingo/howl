use super::*;

/// An address alone is saved only under the key its handshake proved,
/// then joined with the mic; a failed handshake saves nothing.
#[test]
fn an_added_address_is_saved_under_the_key_it_proved() {
    let mut t = T::new();
    let c = ServerKey([0xc; 32]);
    let add = |request, addr: &str| Action::AddAddress {
        addr: addr.into(),
        channel: Some("Side".into()),
        name: None,
        request,
    };
    let out = t.act(add(1, "C.example"));
    let probe = Out::Probe {
        request: 1,
        addr: "c.example:7878".into(),
    };
    assert!(out.contains(&probe), "{out:?}");
    t.act(add(2, "d.example:7878"));
    t.act(add(3, "no port"));
    t.m.probed(2, Err(Failure::Timeout));
    t.m.probed(9, Ok(B));
    t.m.probed(1, Ok(c));
    let out = t.step();
    assert_eq!(T::dialed(&out, c), t.link(c));
    let added = |t: &mut T| -> Vec<(u64, Result<ServerKey, Failure>)> {
        (t.m.updates().into_iter())
            .filter_map(|u| match u {
                Update::Added { request, server } => Some((request, server)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        added(&mut t),
        [
            (3, Err(Failure::Unreachable)),
            (2, Err(Failure::Timeout)),
            (1, Ok(c)),
        ]
    );
    let keys: Vec<_> = (t.servers().iter())
        .map(|s| (s.key, s.addr.clone()))
        .collect();
    assert_eq!(keys.len(), 3);
    assert_eq!(keys[2], (c, "c.example:7878".into()));
    assert_eq!(t.active(), Some(c));
    t.m.probed(1, Ok(c));
    assert_eq!(added(&mut t), []);
}

/// A name typed with an address goes where the server the handshake
/// proved takes its name from: its own name, which the global name drops,
/// else the global one.
#[test]
fn a_name_given_with_an_address_goes_to_the_server_its_key_names() {
    let mut t = T::new();
    t.act(Action::SetServerName {
        server: A,
        name: Some("小林".into()),
    });
    let global = t.settings().name;
    let add = |request, name: &str| Action::AddAddress {
        addr: "another.name.example".into(),
        channel: None,
        name: Some(name.into()),
        request,
    };
    let own =
        |t: &mut T, key| (t.servers().iter().find(|s| s.key == key)).and_then(|s| s.name.clone());
    t.act(add(1, "阿林"));
    t.m.probed(1, Ok(A));
    assert_eq!(own(&mut t, A).as_deref(), Some("阿林"));
    assert_eq!(t.settings().name, global, "the global name stays");
    t.act(add(2, &global));
    t.m.probed(2, Ok(A));
    assert_eq!(own(&mut t, A), None, "the global name again");
    t.act(add(3, "老林"));
    t.m.probed(3, Ok(B));
    assert_eq!(t.settings().name, "老林");
    assert_eq!(own(&mut t, B), None);
}

/// 重新信任 keeps the server, its chat and its line until its address
/// answers: a failed handshake changes nothing, and one that proves
/// another key replaces the server in its place in the list, joined with
/// the mic.
#[test]
fn trusting_again_keeps_the_server_until_the_address_answers() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.event(A, link, LinkEvent::KeyChanged);
    let refused = Status::Refused(Refusal::KeyChanged);
    let addr = t.server(A).addr.clone();
    let added = |t: &mut T| -> Vec<(u64, Result<ServerKey, Failure>)> {
        (t.m.updates().into_iter())
            .filter_map(|u| match u {
                Update::Added { request, server } => Some((request, server)),
                _ => None,
            })
            .collect()
    };

    let out = t.act(Action::TrustAgain {
        server: A,
        name: None,
        request: 1,
    });
    let probe = Out::Probe {
        request: 1,
        addr: addr.clone(),
    };
    assert!(out.contains(&probe), "{out:?}");
    assert_eq!(t.server(A).status, refused, "kept while it runs");
    t.m.probed(1, Err(Failure::Timeout));
    assert_eq!(added(&mut t), [(1, Err(Failure::Timeout))]);
    assert_eq!(t.server(A).status, refused, "kept after a failure");
    assert!(t.servers().iter().any(|s| s.key == A));

    let c = ServerKey([0xc; 32]);
    t.act(Action::TrustAgain {
        server: A,
        name: None,
        request: 2,
    });
    t.m.probed(2, Ok(c));
    let out = t.step();
    assert_eq!(added(&mut t), [(2, Ok(c))]);
    let keys: Vec<_> = (t.servers().iter())
        .map(|s| (s.key, s.addr.clone()))
        .collect();
    assert_eq!(keys.first(), Some(&(c, addr)), "A's place, before B");
    assert!(!keys.iter().any(|(k, _)| *k == A), "{keys:?}");
    let kept: Vec<_> = (t.store.load(ME).unwrap().servers.iter())
        .map(|s| s.key)
        .collect();
    assert_eq!(kept, [c, B], "the store keeps the place");
    assert!(
        out.iter()
            .any(|o| matches!(o, Out::Dial { server, .. } if *server == c))
    );
    assert_eq!(t.active(), Some(c));
}

/// The user keeps the name and the avatar they had on a server trusted
/// again: they join with both, which the next start still has, and the
/// avatar's file stays though no other server shows it.
#[test]
fn trusting_again_keeps_this_servers_own_name_and_avatar() {
    let mut t = T::new();
    let link = t.online(A, vec![]);
    t.act(Action::SetServerName {
        server: A,
        name: Some("小林".into()),
    });
    let out = t.act(set_avatar(Some(A)));
    t.made(&out, Ok(face(5)));
    t.blob(A, link, BlobEvent::Stored(hash(5)));
    assert_eq!(t.server(A).avatar.map(|i| i.hash), Some(hash(5)));
    // The server shows it, so it is one of the faces its loss lets go.
    let shown = ServerMsg::Avatar {
        id: ME,
        avatar: Some(hash(5)),
    };
    t.msg(A, link, shown);
    t.event(A, link, LinkEvent::KeyChanged);
    t.deleted();

    t.act(Action::TrustAgain {
        server: A,
        name: None,
        request: 1,
    });
    t.m.probed(1, Ok(C));
    let out = t.step();
    let joined = out.iter().find_map(|o| match o {
        Out::Dial { name, avatar, .. } => Some((name.as_str(), *avatar)),
        _ => None,
    });
    assert_eq!(joined, Some(("小林", Some(hash(5)))));
    assert_eq!(t.deleted(), []);
    let kept = t.store.load(ME).unwrap().servers;
    let kept = kept.iter().find(|s| s.key == C).unwrap();
    let kept = (kept.name.as_deref(), kept.avatar);
    assert_eq!(kept, (Some("小林"), Some(hash(5))));
}

/// A name typed on the card of the server trusted again is the one the user
/// joins with, in place of the name they had there.
#[test]
fn trusting_again_joins_under_the_name_typed() {
    let mut t = T::new();
    let global = t.settings().name;
    let link = t.online(A, vec![]);
    t.act(Action::SetServerName {
        server: A,
        name: Some("小林".into()),
    });
    t.event(A, link, LinkEvent::KeyChanged);
    t.act(Action::TrustAgain {
        server: A,
        name: Some("老林".into()),
        request: 1,
    });
    assert_eq!(t.server(A).name.as_deref(), Some("小林"), "not before");
    t.m.probed(1, Ok(C));
    let out = t.step();
    let joined = out.iter().find_map(|o| match o {
        Out::Dial { name, .. } => Some(name.as_str()),
        _ => None,
    });
    assert_eq!(joined, Some("老林"));
    assert_eq!(t.server(C).name.as_deref(), Some("老林"));
    assert_eq!(t.settings().name, global);
}
