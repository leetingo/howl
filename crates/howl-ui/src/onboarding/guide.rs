mod spotlight;

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use nsh_core::element::{ElementRef, Scroll, ScrollEvent, SignalEquals, signal_with};
use nsh_core::prelude::*;

use super::{Layout, Welcome};
use crate::core::{FieldProblem, checked_name};
use crate::language::Word;
use crate::live::Live;
use crate::strings;
use crate::task::owned;
use crate::theme;

const PENDING: &str = "onboarding-pending";

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Welcome,
    Settings,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Name,
    Invite,
    Key,
    Continue,
    Mute,
    Join,
    Dock,
    /// 语音 in the phone's list of settings.
    VoiceRow,
    Voice,
    Permission,
    Notifications,
    Look,
    Identity,
    General,
    Language,
    Update,
    /// Room the surface keeps for the guide's caption and holds no
    /// control in: the welcome's artwork, or a page's `Guide::room`.
    Room,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Step {
    pub target: Target,
    pub title: Word,
    pub detail: Word,
    pub progress: (usize, usize),
    pub action: Option<Word>,
}

#[derive(Clone, Copy)]
pub struct Guide {
    stage: Signal<Stage>,
    needs_mic: Memo<bool>,
    pub(super) next_tip: Signal<Option<(f32, f32)>>,
    pub(super) tip: Stored<Option<(f32, f32)>>,
    anchors: Signal<HashMap<Target, ElementRef>>,
}

impl Guide {
    /// Only a pending tour can resume on an existing profile.
    pub fn new(dir: &Path, live: Live) -> Self {
        let first = !dir.join(howl_client::IDENTITY_FILE).exists() || dir.join(PENDING).is_file();
        let guide = Self {
            stage: signal(if first { Stage::Welcome } else { Stage::Done }),
            needs_mic: computed(move || live.voice_settings().allow_mic),
            tip: stored(None),
            next_tip: signal(None),
            anchors: signal_with(HashMap::new(), SignalEquals::Never),
        };
        if first {
            effect(move || {
                if guide.welcome() && live.phase().connected() {
                    guide.next_tip.set(None);
                    guide.stage.set(Stage::Settings);
                }
            });
        }
        guide
    }

    /// Wait for the core to open the profile before writing to its directory.
    pub fn started(self, dir: &Path) {
        if self.stage.get_untracked() == Stage::Done {
            return;
        }
        let pending = dir.join(PENDING);
        let _ = std::fs::File::create_new(&pending);
        effect(move || {
            if self.stage.get() == Stage::Done {
                let _ = std::fs::remove_file(&pending);
            }
        });
    }

    pub(super) fn welcome(self) -> bool {
        self.stage.get() == Stage::Welcome
    }

    pub fn settings(self) -> bool {
        self.stage.get() == Stage::Settings
    }

    pub fn finish(self) {
        self.stage.set(Stage::Done);
    }

    pub fn leave_settings(self) {
        if self.stage.get_untracked() == Stage::Settings {
            self.finish();
        }
    }

    pub fn anchor(self, target: Target) -> impl FnOnce(View) -> View {
        move |view| {
            if self.stage.get_untracked() == Stage::Done {
                return view;
            }
            let at = element_ref();
            view.element_ref(&at).on_layout(move |_: &Bounds<Points>| {
                self.anchors.update(|all| {
                    all.insert(target, at);
                });
            })
        }
    }

    pub(super) fn at(self, target: Target) -> Option<ElementRef> {
        self.anchors.with(|all| all.get(&target).copied())
    }

    /// The height of `room`.
    pub const ROOM: f32 = theme::PHONE.touch + theme::SPACE_6 * 2.0;

    /// The row a page keeps for the guide while a step shows on it, with
    /// no control in it. The guide's buttons go in it, so every control
    /// stays pressable during the tour. Only one room may show at a time:
    /// the guide measures the one laid out last.
    pub fn room(self) -> View {
        view()
            .flex_none()
            .h(px(Self::ROOM))
            .map(self.anchor(Target::Room))
    }

    pub fn follow(self, scroll: Scroll) -> Scroll {
        if self.stage.get_untracked() == Stage::Done {
            return scroll;
        }
        // The navigation header can move the viewport without changing the row's own layout.
        let refresh = move || self.anchors.update(|_| {});
        scroll
            .on_layout(move |_: &Bounds<Points>| refresh())
            .on_scroll(move |_: &ScrollEvent| refresh())
    }

    /// The visible page determines the next destination, even after manual navigation.
    pub fn tour<P: Copy + Eq + 'static, const N: usize>(
        self,
        layout: Layout,
        pages: [(P, Target); N],
        current: impl Fn() -> Option<P> + Copy + 'static,
        show: impl Fn(Option<P>) + Copy + 'static,
    ) -> impl IntoElement {
        let entrances = pages
            .iter()
            .take_while(|(_, t)| matches!(t, Target::Dock | Target::VoiceRow))
            .count();
        let index = move || {
            self.settings()
                .then(current)
                .flatten()
                .and_then(|page| pages.iter().position(|(p, ..)| *p == page))
        };
        spotlight::layer(
            self,
            layout,
            move || {
                let i = index()?;
                let mut target = pages[i].1;
                if target == Target::Voice && layout == Layout::Phone && self.needs_mic.get() {
                    target = Target::Permission;
                }
                let (title, detail) = match target {
                    Target::Dock if layout == Layout::Desktop => {
                        (strings::GUIDE_SETTINGS, strings::GUIDE_SETTINGS_ENTRY)
                    }
                    Target::Dock => (strings::GUIDE_GEAR, strings::GUIDE_SETTINGS_ENTRY),
                    Target::VoiceRow => (strings::GUIDE_OPEN_VOICE, strings::GUIDE_VOICE_ENTRY),
                    Target::Voice => (
                        strings::GUIDE_VOICE_TITLE,
                        if layout == Layout::Phone {
                            strings::GUIDE_PHONE_VOICE
                        } else {
                            strings::GUIDE_VOICE
                        },
                    ),
                    Target::Permission => {
                        (strings::GUIDE_PERMISSION_TITLE, strings::GUIDE_PERMISSION)
                    }
                    Target::Notifications => (strings::NOTIFICATIONS, strings::GUIDE_NOTIFICATIONS),
                    Target::Look => (strings::LOOK, strings::GUIDE_LOOK),
                    Target::Identity => (strings::PROFILE, strings::GUIDE_IDENTITY),
                    Target::General => (strings::GENERAL, strings::GUIDE_GENERAL),
                    Target::Language => (strings::LANGUAGE, strings::GUIDE_LANGUAGE),
                    Target::Update => (strings::UPDATE, strings::GUIDE_UPDATE),
                    _ => return None,
                };
                Some(Step {
                    target,
                    title,
                    detail,
                    progress: ((i + 1).saturating_sub(entrances), N - entrances),
                    action: (i >= entrances).then_some(if i + 1 < N {
                        strings::GUIDE_NEXT
                    } else {
                        strings::DONE
                    }),
                })
            },
            move |_| {
                if let Some(i) = index() {
                    let next = pages.get(i + 1).map(|(p, _)| *p);
                    if next.is_none() {
                        self.finish();
                    }
                    show(next);
                }
            },
        )
    }
}

impl Welcome {
    fn step(self) -> Option<Step> {
        if !self.guide.welcome() || self.waiting() {
            return None;
        }
        let editing = self.editing.get();
        let named = !self.composing.get() && checked_name(&self.name()).is_ok();
        let (target, title, detail, i) = if editing == Some(Target::Name)
            || (!named && editing.is_none())
        {
            (
                Target::Name,
                strings::GUIDE_NAME,
                if self.invited() {
                    strings::WELCOME_INVITE
                } else {
                    strings::GUIDE_NAME_DETAIL
                },
                1,
            )
        } else if editing == Some(Target::Key) || self.problem.get() == Some(FieldProblem::BadKey) {
            (
                Target::Key,
                strings::GUIDE_KEY,
                strings::GUIDE_KEY_DETAIL,
                2,
            )
        } else if editing == Some(Target::Invite)
            || self.problem.get().is_some()
            || self.error().is_some()
        {
            (
                Target::Invite,
                strings::GUIDE_INVITE,
                strings::GUIDE_INVITE_DETAIL,
                2,
            )
        } else if !self.mute_seen.get() && !self.muted() {
            (
                Target::Mute,
                strings::GUIDE_MUTE,
                strings::GUIDE_MUTE_DETAIL,
                3,
            )
        } else {
            (
                Target::Join,
                strings::GUIDE_JOIN,
                if self.muted() {
                    strings::GUIDE_MUTED
                } else {
                    strings::GUIDE_LIVE
                },
                4,
            )
        };
        Some(Step {
            target,
            title,
            detail: self.error().unwrap_or(detail),
            progress: (i, 4),
            action: match target {
                Target::Mute => Some(strings::GUIDE_KEEP_MIC),
                Target::Name if named => Some(strings::GUIDE_CONTINUE),
                Target::Invite | Target::Key
                    if self.ready() || self.problem.get() == Some(FieldProblem::NeedName) =>
                {
                    Some(strings::GUIDE_CONTINUE)
                }
                _ => None,
            },
        })
    }

    /// Whether a step of the welcome's tour shows.
    pub fn guiding(self) -> bool {
        self.step().is_some()
    }

    pub fn tour(self, layout: Layout) -> impl IntoElement {
        effect(move || {
            // Keep the field lit while typing. Another keystroke cancels the pending gesture.
            self.guide.next_tip.set(None);
            if reduce_motion()
                || self.step().and_then(|s| s.action) != Some(strings::GUIDE_CONTINUE)
            {
                return;
            }
            self.fields.addr.with(|_| ());
            self.fields.key.with(|_| ());
            let Some(at) = self.guide.at(Target::Continue) else {
                return;
            };
            owned(async move {
                timer(Duration::from_millis(theme::DURATION_TYPING as u64)).await;
                if let Some(m) = at.measure().await {
                    self.guide.next_tip.set(Some((
                        m.page.x.0 + m.frame.size.width.0 - theme::SPACE_6,
                        m.page.y.0 + m.frame.size.height.0 * 0.60,
                    )));
                }
            });
        });
        spotlight::layer(
            self.guide,
            layout,
            move || self.step(),
            move |target| {
                if target == Target::Mute {
                    self.mute_seen.set(true);
                } else {
                    // The step shows for the refusal too: the user goes on
                    // with the address as it is.
                    if matches!(target, Target::Invite | Target::Key) {
                        super::forget_refusal(self.live, self.fields);
                    }
                    self.end_edit();
                    dismiss_keyboard();
                }
            },
        )
    }
}
