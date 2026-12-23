//! What the user types over a value the core has, such as a name, in a
//! field that saves without a key of its own. It goes to the core on
//! Return, as the field loses the focus, and as the field goes: a field
//! removed with its page or window hears no blur. A value that changes
//! under the user drops what they typed over the old one.

use std::cell::RefCell;
use std::rc::Rc;

use nsh_core::prelude::*;

use crate::core::FieldProblem;
use crate::language::Word;

/// How `Edit` sends the text: `None` when nothing takes it now.
type Send = dyn Fn(&str) -> Option<Result<(), FieldProblem>>;

/// The edit of one field, which lives as long as the view that makes it.
#[derive(Clone)]
pub struct Edit {
    value: Memo<String>,
    /// What the user typed, and the value it was typed over: it shows
    /// until the value changes, so a text sent stays as the link drops.
    draft: Signal<Option<(String, String)>>,
    problem: Signal<Option<Word>>,
    /// The text not sent yet, outside the view's signals, which are gone
    /// by the time its cleanup runs.
    unsent: Rc<RefCell<Option<String>>>,
    send: Rc<Send>,
}

impl Edit {
    /// An edit of `value`. `send` also runs after the view and its signals
    /// are gone, so it reads only the app's own state, and it answers
    /// `None` once what it names no longer takes the text: a channel
    /// deleted, or a server this user no longer administers.
    pub fn new(
        value: impl Fn() -> String + 'static,
        send: impl Fn(&str) -> Option<Result<(), FieldProblem>> + 'static,
    ) -> Self {
        let edit = Self {
            value: computed(value),
            draft: signal(None),
            problem: signal(None),
            unsent: Rc::default(),
            send: Rc::new(send),
        };
        let (value, unsent) = (edit.value, edit.unsent.clone());
        effect(move || {
            value.get();
            unsent.take();
        });
        let (send, unsent) = (edit.send.clone(), edit.unsent.clone());
        cleanup(move || {
            if let Some(text) = unsent.take() {
                send(&text);
            }
        });
        edit
    }

    /// What the field shows: the text typed, else the value.
    pub fn text(&self) -> String {
        self.typed().unwrap_or_else(|| self.value.get())
    }

    fn typed(&self) -> Option<String> {
        let (text, over) = self.draft.get()?;
        (over == self.value.get()).then_some(text)
    }

    /// Why the core refused the text shown.
    pub fn problem(&self) -> Signal<Option<Word>> {
        self.problem
    }

    /// The user changed the field to `text`.
    pub fn write(&self, text: &str) {
        let over = self.value.get_untracked();
        *self.unsent.borrow_mut() = (text != over).then(|| text.to_owned());
        self.draft.set(Some((text.to_owned(), over)));
        self.problem.set(None);
    }

    /// Sends the text typed, on Return or a lost focus. One the core
    /// refuses stays in the field with its `problem`; true otherwise.
    pub fn commit(&self) -> bool {
        self.unsent.take();
        let changed = untracked(|| self.typed().filter(|t| *t != self.value.get()));
        let Some(text) = changed else {
            self.clear();
            return true;
        };
        let refused = (self.send)(&text).and_then(Result::err);
        self.problem.set(refused.map(|why| why.line()));
        refused.is_none()
    }

    /// The field shows the value again.
    pub fn clear(&self) {
        self.unsent.take();
        self.draft.set(None);
        self.problem.set(None);
    }
}

#[cfg(test)]
mod tests {
    use nsh_core::element::Runtime;

    use super::*;

    type Sent = Rc<RefCell<Vec<String>>>;

    /// A field over `value` on a page that shows while the signal holds,
    /// and what it sent.
    fn field(value: Signal<String>) -> (Signal<bool>, Edit, Sent) {
        let page = signal(true);
        let (made, sent) = (Rc::<RefCell<Option<Edit>>>::default(), Sent::default());
        let (make, to) = (made.clone(), sent.clone());
        effect(move || {
            if !page.get() {
                return;
            }
            let to = to.clone();
            let send = move |t: &str| {
                to.borrow_mut().push(t.to_owned());
                Some(crate::core::checked_name(t).map(drop))
            };
            *make.borrow_mut() = Some(Edit::new(move || value.get(), send));
        });
        let edit = made.take().unwrap();
        (page, edit, sent)
    }

    #[test]
    fn a_page_that_goes_sends_what_is_not_sent_yet_once() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let value = signal("杭州".to_owned());

        let (page, edit, sent) = field(value);
        edit.write("西湖");
        assert!(sent.borrow().is_empty(), "nothing half-typed goes");
        page.set(false);
        assert_eq!(*sent.borrow(), ["西湖"]);

        let (page, edit, sent) = field(value);
        edit.write("西湖");
        edit.commit();
        page.set(false);
        assert_eq!(*sent.borrow(), ["西湖"], "sent once");

        let (page, edit, sent) = field(value);
        edit.write("西湖");
        edit.write("杭州");
        page.set(false);
        assert!(sent.borrow().is_empty(), "typed back to what it is");
    }

    #[test]
    fn a_value_that_changes_drops_what_was_typed_over_the_old_one() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let value = signal("杭州".to_owned());
        let (page, edit, sent) = field(value);
        edit.write("西湖");
        assert_eq!(untracked(|| edit.text()), "西湖");
        value.set("上海".to_owned());
        assert_eq!(untracked(|| edit.text()), "上海");
        page.set(false);
        assert!(sent.borrow().is_empty());
    }

    #[test]
    fn a_text_refused_stays_with_the_reason() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let (_page, edit, _) = field(signal("杭州".to_owned()));
        edit.write(" ");
        assert!(!edit.commit());
        assert_eq!(untracked(|| edit.text()), " ");
        assert_eq!(
            edit.problem().get_untracked(),
            Some(FieldProblem::NeedName.line())
        );
    }
}
