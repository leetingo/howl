//! Both apps keep the first invitation editable until the user chooses to join.

mod art;
mod form;
mod guide;

use nsh_core::prelude::*;

use crate::core::{Card, FieldProblem, check_join, checked_name};
use crate::invite::{self, Named};
use crate::language::Word;
use crate::live::{Live, core};
use crate::strings;
use crate::task::owned;

pub use art::launch;
pub use form::Layout;
pub use guide::{Guide, Target};

/// The desktop keeps drafts in the window so closing it to the tray loses no input.
#[derive(Clone, Copy)]
pub struct JoinDraft {
    /// Until edited, the name follows the user's settings.
    pub name: Signal<Option<String>>,
    pub addr: Signal<String>,
    pub key: Signal<String>,
    pub problem: Signal<Option<Word>>,
}

impl Default for JoinDraft {
    fn default() -> Self {
        Self {
            name: signal(None),
            addr: signal(String::new()),
            key: signal(String::new()),
            problem: signal(None),
        }
    }
}

impl JoinDraft {
    pub fn set_address(self, text: String) {
        // A key entered for one server must never be used with another.
        self.key.set(String::new());
        self.addr.set(text);
    }

    pub fn clear(self) {
        self.name.set(None);
        self.addr.set(String::new());
        self.key.set(String::new());
        self.problem.set(None);
    }

    pub fn with_card<T>(self, f: impl FnOnce(Card) -> T) -> T {
        let name = self.name.get();
        let addr = self.addr.get();
        let key = self.key.get();
        f(Card {
            name: name.as_deref(),
            addr: &addr,
            key: &key,
        })
    }
}

/// Drops why the address could not be pasted or joined, which holds for
/// that try alone.
fn forget_refusal(live: Live, fields: JoinDraft) {
    fields.problem.set(None);
    live.clear_failed_address();
}

#[derive(Clone, Copy)]
pub struct Welcome {
    live: Live,
    fields: JoinDraft,
    guide: Guide,
    mute_seen: Signal<bool>,
    editing: Signal<Option<Target>>,
    inputs: [ElementRef; 3],
    composing: Signal<bool>,
    problem: Memo<Option<FieldProblem>>,
    target: Memo<Option<Named>>,
}

impl Welcome {
    pub fn new(live: Live, fields: JoinDraft, guide: Guide) -> Self {
        let target = computed(move || fields.addr.with(|s| invite::from_fields(s, "").ok()));
        let composing = signal(false);
        let problem = computed(move || {
            // An input method can insert temporary separators before the user chooses a name.
            if composing.get() {
                return Some(FieldProblem::NeedName);
            }
            let global = live.global_name();
            fields.with_card(|card| {
                let result = live
                    .servers
                    .with(|all| check_join(all, None, &global, card));
                match result.err() {
                    Some(FieldProblem::NeedAddress) => checked_name(card.name.unwrap_or(&global))
                        .err()
                        .filter(|p| *p == FieldProblem::BadName)
                        .or(Some(FieldProblem::NeedAddress)),
                    other => other,
                }
            })
        });
        effect(move || {
            fields.addr.with(|_| ());
            fields.name.with(|_| ());
            fields.key.with(|_| ());
            forget_refusal(live, fields);
        });
        Self {
            live,
            fields,
            guide,
            mute_seen: signal(false),
            editing: signal(None),
            inputs: std::array::from_fn(|_| element_ref()),
            composing,
            problem,
            target,
        }
    }

    pub fn muted(self) -> bool {
        self.live
            .settings
            .with(|s| s.as_ref().is_some_and(|s| s.muted))
    }

    pub fn set_muted(self, muted: bool) {
        self.mute_seen.set(true);
        core(|c| c.set_muted(muted));
    }

    fn name(self) -> String {
        self.fields
            .name
            .get()
            .unwrap_or_else(|| self.live.global_name())
    }

    fn invited(self) -> bool {
        self.target.with(|t| matches!(t, Some(Named::Invite(_))))
    }

    fn entering_address(self) -> bool {
        self.target
            .with(|target| matches!(target, Some(Named::Address(_))))
    }

    fn waiting(self) -> bool {
        self.live.address.get().is_some_and(|a| a.failed.is_none())
    }

    fn ready(self) -> bool {
        self.problem.get().is_none() && !self.waiting()
    }

    fn error(self) -> Option<Word> {
        match self.problem.get() {
            Some(FieldProblem::NeedName | FieldProblem::NeedAddress) | None => None,
            Some(problem) => Some(problem.line()),
        }
        .or_else(|| self.fields.problem.get())
        .or_else(|| self.live.address.get().and_then(|a| a.line_on(None)))
    }

    fn paste(self) {
        let before = self.fields.addr.get_untracked();
        owned(async move {
            let pasted = clipboard_text().await;
            // A system paste prompt can outlast an edit or a second invitation.
            if self.fields.addr.get_untracked() != before || untracked(|| self.waiting()) {
                return;
            }
            if pasted.trim().is_empty() {
                self.fields.problem.set(Some(strings::NO_PASTE));
            } else {
                self.fields.set_address(pasted.trim().to_owned());
            }
        });
    }
}
