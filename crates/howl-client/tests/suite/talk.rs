//! Push to talk through the client's loop: the listener's reports reach
//! the core, and the core's answers reach the media and the listener.

use crate::common::{TestServer, Told, User};
use howl_client::trigger::{Access, Key, Report, Trigger};
use howl_client::{Action, Transmit};

#[test]
fn the_talk_key_reaches_the_media_through_the_loop() {
    let server = TestServer::start(&["Lobby"]);
    let dir = tempfile::tempdir().unwrap();
    let mut ann = User::start(dir.path(), "Ann", &[&server]);
    ann.until("the voice gate", |u| {
        u.media.device(|d| d.talk == Some(None))
    });
    ann.act(Action::SetTransmit(Transmit::Key));
    ann.until("the key, up", |u| {
        u.media.device(|d| d.talk == Some(Some(false)))
    });
    assert!(ann.media.key(Report::Access(Access::Ready)));
    ann.until("ready", |u| u.talk.access == Some(Access::Ready));
    // A press talks only while the microphone sends somewhere.
    ann.act(Action::Connect(server.key()));
    ann.until("talking to the server", |u| {
        u.settings.as_ref().and_then(|s| s.talking_to) == Some(server.key())
    });
    assert!(ann.media.key(Report::Down));
    ann.until("the key, down", |u| {
        u.media.device(|d| d.talk == Some(Some(true)))
    });
    assert!(ann.media.key(Report::Up));
    ann.until("the key, up again", |u| {
        u.media.device(|d| d.talk == Some(Some(false)))
    });

    ann.act(Action::CaptureTalkKey(true));
    ann.until("capture asked", |u| u.talk.capturing);
    let told = ann.media.device(|d| d.told.lock().unwrap().clone());
    let Some(Told::Capture(Some(request))) = told.last().copied() else {
        panic!("no capture: {told:?}");
    };
    let f13 = Trigger::Key(Key::from_usage(0x68).unwrap());
    let trigger = f13;
    assert!(ann.media.key(Report::Captured { request, trigger }));
    ann.until("F13 bound", |u| {
        u.settings.as_ref().and_then(|s| s.talk_key) == Some(f13)
    });
    ann.until("the listener bound F13", |u| {
        u.media
            .device(|d| d.told.lock().unwrap().last() == Some(&Told::Bind(Some(f13))))
    });
}
