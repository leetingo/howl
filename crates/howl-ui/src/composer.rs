//! The chat's composer without its looks: the message field and the draft
//! it writes, what sends it, the list over it, and the message it answers.
//! An app draws it, and adds only what its system has: a paste of files,
//! the keyboard's send key.

use nsh_core::element::Input;
use nsh_core::prelude::*;

use crate::drafts::{self, Place};
use crate::live::{Live, core};
use crate::picker::Field;
use crate::scene::Original;
use crate::{bot_card, mention, slash, strings, theme};

/// The list over the field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offers {
    People,
    Commands,
}

#[derive(Clone, Copy)]
pub struct Composer {
    live: Live,
    place: Memo<Option<Place>>,
    pub input: Field,
    pub mentions: mention::Picker,
    pub commands: slash::Picker,
}

impl Composer {
    /// The composer of the conversation at `place`.
    pub fn new(live: Live, place: impl Fn() -> Option<Place> + 'static) -> Composer {
        let place = computed(place);
        let input = Field::new();
        bot_card::follow_fill(live, input, place);
        Composer {
            live,
            place,
            input,
            mentions: mention::Picker::new(live, input, place),
            commands: slash::Picker::new(live, input, place),
        }
    }

    /// The message field, for the app to style.
    pub fn field(self) -> Input {
        theme::field()
            .value(move || self.draft())
            .auto_correct(move || !self.as_typed())
            .element_ref(&self.input.at)
            .on_change(move |text: &str| {
                self.input.typed(text);
                if let Some(at) = self.place.get_untracked() {
                    self.live.drafts.update(|d| d.write(at, text));
                }
            })
            .on_selection_change(move |s: &Selection| self.input.selected(s))
            .on_focus(move || self.input.focus(true))
            .on_blur(move || self.input.focus(false))
            // A field focused as the link dropped still takes Return.
            .on_submit(move |_: &str| self.send())
            .label(strings::WRITE)
            .test_id("message")
    }

    pub fn draft(self) -> String {
        let at = self.place.get();
        at.map(|at| self.live.drafts.with(|d| d.get(&at).to_owned()))
            .unwrap_or_default()
    }

    fn as_typed(self) -> bool {
        let at = self.place.get();
        at.is_some_and(|at| self.live.drafts.with(|d| d.as_typed(&at)))
    }

    /// Whether the core would take the draft as a message.
    pub fn sendable(self) -> bool {
        drafts::sendable(&self.draft()).is_ok()
    }

    /// Where what the user sends now goes: nowhere while the link is down.
    fn to(self) -> Option<Place> {
        untracked(|| self.place.get().filter(|_| self.live.online()))
    }

    /// Sends the draft to the conversation it was written in; it stays
    /// while the link is down. A name two bots declare goes nowhere until
    /// the user picks one: the / list shows again, after Escape too.
    pub fn send(self) {
        if self.commands.holds() {
            self.mentions.close();
        } else if let Some(at) = self.to() {
            self.live.drafts.update(|d| {
                core(|c| c.send(d, &at));
            });
        }
    }

    pub fn pick_file(self) {
        if let Some(at) = self.to() {
            self.live.pick_file(at);
        }
    }

    pub fn pick_photos(self) {
        if let Some(at) = self.to() {
            self.live.pick_photos(at);
        }
    }

    /// The message the draft answers.
    pub fn original(self) -> Option<Original> {
        let at = self.place.get()?;
        self.live.drafts.with(|d| d.reply(&at).cloned())
    }

    pub fn drop_reply(self) {
        if let Some(at) = self.place.get_untracked() {
            self.live.reply_to(&at, None);
        }
    }

    /// The list that shows, one at a time: an `@` in the arguments of a
    /// command that waits for a pick opens the people's.
    pub fn offers(self) -> Option<Offers> {
        if self.mentions.shows() {
            Some(Offers::People)
        } else {
            self.commands.shows().then_some(Offers::Commands)
        }
    }
}
