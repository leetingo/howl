//! Howl's icon in the macOS menu bar and the Windows tray: in a call it
//! shows this user's voice as the call bar does. Its menu: where the call
//! is, the microphone and the sound as the call bar has them, 断开连接 of
//! the call's server, or out of a call of the server in view while it is
//! connected, then the app's own items. 离开语音 stays on the call bar.

use nsh_core::prelude::Rgba;

use crate::core::{Server, ServerKey, Status};
use crate::language::Word;
use crate::live::Live;
use crate::scene::{self, MicButton, Phase, VoiceStatus};
use crate::strings;
use crate::theme::Theme;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// Where the call is, or 未在通话: a line, not a choice.
    Status(String),
    /// What a press does to the microphone, as the call bar's key does.
    Mic(MicButton),
    /// The sound is off now; a press turns it the other way.
    Sound {
        off: bool,
    },
    Disconnect(ServerKey),
    Open,
    Settings,
    Quit,
    Separator,
}

/// Howl's icon in the bar: one of the design's icons, in the bar's text
/// color (a template on macOS) or in a color of its own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Icon {
    pub name: &'static str,
    pub color: Option<Rgba>,
}

impl Icon {
    fn plain(name: &'static str) -> Icon {
        Icon { name, color: None }
    }

    fn colored(name: &'static str, color: Rgba) -> Icon {
        Icon {
            name,
            color: Some(color),
        }
    }
}

impl Item {
    pub fn label(&self) -> &str {
        match self {
            Item::Status(line) => line,
            Item::Mic(mic) => mic.label().get(),
            Item::Sound { off: true } => strings::SOUND_ON.get(),
            Item::Sound { off: false } => strings::SOUND_OFF.get(),
            Item::Disconnect(_) => strings::DISCONNECT.get(),
            Item::Open => strings::OPEN_APP.get(),
            Item::Settings => strings::SETTINGS_MENU.get(),
            Item::Quit => strings::QUIT_APP.get(),
            Item::Separator => "",
        }
    }
}

impl Live {
    /// The mic button and why the user cannot talk, by the rule every app
    /// shares.
    pub fn voice_status(&self) -> VoiceStatus {
        let silenced = self.silenced();
        self.audio
            .with(|a| (self.settings).with(|s| scene::voice_status(a, s.as_ref(), silenced)))
    }

    /// The microphone key's state: a toggle, or why the device fails.
    pub fn mic(&self) -> MicButton {
        self.voice_status().mic
    }

    /// An admin muted this user in the call.
    fn silenced(&self) -> bool {
        let call = self.call();
        let me = call.as_ref().and_then(|s| scene::me(s.room.as_ref()?));
        me.is_some_and(|m| m.silenced)
    }

    pub fn sound_off(&self) -> bool {
        self.settings
            .with(|s| s.as_ref().is_some_and(|s| s.sound_off))
    }

    pub fn tray(&self) -> Vec<Item> {
        let call = self.call().map(|s| self.shown(s));
        let mut items = vec![
            Item::Status(self.tray_status()),
            Item::Mic(self.mic()),
            Item::Sound {
                off: self.sound_off(),
            },
        ];
        let linked = |s: &Server| !matches!(s.status, Status::Off | Status::Refused(_));
        let disconnect = call.or_else(|| self.server().filter(linked));
        items.extend(disconnect.map(|s| Item::Disconnect(s.key)));
        items.extend([
            Item::Separator,
            Item::Open,
            Item::Settings,
            Item::Separator,
            Item::Quit,
        ]);
        items
    }

    /// In a call, this user's voice as the call bar shows it: a red
    /// speaker with the sound off, else a red microphone off (a failing
    /// one, or one an admin muted, too), else a microphone, green while
    /// their voice goes out.
    /// `None` out of a call: the app's own mark. The colors are the light
    /// or the dark theme's, as `dark` says: 暖纸's accent is no green.
    pub fn tray_icon(&self, dark: bool) -> Option<Icon> {
        self.call()?;
        let p = if dark { Theme::Dark } else { Theme::Light }.palette();
        Some(if self.sound_off() {
            Icon::colored("speaker-off", p.danger)
        } else if self.silenced() || self.mic() != (MicButton::Toggle { muted: false }) {
            Icon::colored("mic-off", p.danger)
        } else if self.sending() {
            Icon::colored("mic", p.accent)
        } else {
            Icon::plain("mic")
        })
    }

    /// Online, the call's channel and server; on its way, its state, as
    /// the dock's voice line says it.
    fn tray_status(&self) -> String {
        let Some(call) = self.call().map(|s| self.shown(s)) else {
            return strings::NOT_IN_CALL.get().to_owned();
        };
        let phase = Phase::of(Some(&call));
        if !phase.connected() {
            return phase
                .call_state()
                .map(Word::get)
                .unwrap_or_default()
                .to_owned();
        }
        let channel = (call.room.as_ref())
            .and_then(scene::my_channel)
            .unwrap_or_default();
        strings::bar_place(channel, &call.label)
    }
}

#[cfg(test)]
mod tests {
    use howl_client::{Member, Settings, Status};
    use nsh_core::element::Runtime;
    use nsh_core::prelude::untracked;

    use super::*;
    use crate::fixture::{self, member};

    const A: ServerKey = ServerKey([1; 32]);

    fn labels(live: &Live) -> Vec<String> {
        untracked(|| live.tray())
            .iter()
            .map(|i| i.label().to_owned())
            .collect()
    }

    #[test]
    fn the_menu_names_the_call_and_offers_leave_only_in_one() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let live = Live::default();
        live.settings.set(Some(fixture::settings()));
        assert_eq!(
            labels(&live),
            [
                "未在通话",
                "闭麦",
                "关闭声音",
                "",
                "打开 Howl",
                "设置…",
                "",
                "退出 Howl"
            ]
        );
        assert_eq!(untracked(|| live.tray_icon(false)), None);
        let in_call = |status, muted, sound_off| {
            live.settings.set(Some(Settings {
                active: Some(A),
                muted,
                sound_off,
                ..fixture::settings()
            }));
            let room = fixture::room(vec![member(1, 2)]);
            live.servers
                .set(vec![fixture::server(A, status, Some(room))]);
        };
        in_call(Status::Online, true, false);
        let items = untracked(|| live.tray());
        assert_eq!(items[0], Item::Status("游戏 · 杭州".into()));
        assert_eq!(items[1].label(), "取消闭麦");
        assert_eq!(items[3], Item::Disconnect(A));
        in_call(Status::Connecting { attempt: 0 }, true, true);
        assert_eq!(
            labels(&live)[..4],
            ["正在连接", "取消闭麦", "打开声音", "断开连接"]
        );
        // Out of voice there is no call, and 断开连接 is of the server in
        // view.
        let mut out = fixture::room(vec![member(1, 2)]);
        out.members[0].in_voice = false;
        live.servers
            .set(vec![fixture::server(A, Status::Online, Some(out))]);
        live.picked.set(Some(A));
        let items = untracked(|| live.tray());
        assert_eq!(items[0], Item::Status("未在通话".into()));
        assert_eq!(items[3], Item::Disconnect(A));
    }

    #[test]
    fn the_icon_shows_my_voice_in_a_call_and_the_mark_out_of_one() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let live = Live::default();
        let red = Theme::Light.palette().danger;
        let green = Theme::Light.palette().accent;
        let icon = |active, muted, sound_off, speaking| {
            live.settings.set(Some(Settings {
                active,
                muted,
                sound_off,
                ..fixture::settings()
            }));
            let me = Member {
                speaking,
                ..member(1, 2)
            };
            let room = fixture::room(vec![me]);
            live.servers
                .set(vec![fixture::server(A, Status::Online, Some(room))]);
            untracked(|| live.tray_icon(false))
        };
        assert_eq!(icon(None, true, true, true), None);
        assert_eq!(icon(Some(A), false, false, false), Some(Icon::plain("mic")));
        assert_eq!(
            icon(Some(A), false, false, true),
            Some(Icon::colored("mic", green))
        );
        assert_eq!(
            icon(Some(A), true, false, true),
            Some(Icon::colored("mic-off", red))
        );
        // The sound off mutes too, and shows before it.
        assert_eq!(
            icon(Some(A), true, true, false),
            Some(Icon::colored("speaker-off", red))
        );
        assert_eq!(
            icon(Some(A), false, true, true),
            Some(Icon::colored("speaker-off", red))
        );
        // An admin's mute shows as the microphone off.
        let me = Member {
            silenced: true,
            ..member(1, 2)
        };
        live.settings.set(Some(Settings {
            active: Some(A),
            ..fixture::settings()
        }));
        live.servers.set(vec![fixture::server(
            A,
            Status::Online,
            Some(fixture::room(vec![me])),
        )]);
        assert_eq!(
            untracked(|| live.tray_icon(false)),
            Some(Icon::colored("mic-off", red))
        );
        live.settings.set(Some(Settings {
            active: Some(A),
            sound_off: true,
            ..fixture::settings()
        }));
        let dark_red = Theme::Dark.palette().danger;
        assert_eq!(
            untracked(|| live.tray_icon(true)),
            Some(Icon::colored("speaker-off", dark_red))
        );
    }
}
