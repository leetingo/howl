//! What the lists over the chat's field share: the field's caret and
//! focus, the query the caret writes, and the highlighted row. The `@`
//! list (`mention`) and the `/` list (`slash`) each give their own query
//! and rows.
//!
//! Offsets in the field are UTF-16 units, as the platforms report the
//! caret and take a selection.

use nsh_core::prelude::{
    ElementRef, Memo, Selection, Signal, computed, effect, element_ref, signal, untracked,
};

use crate::drafts::Place;

/// The rows a list shows before it scrolls; a phone may show fewer, to stay
/// under its header.
pub const SHOWN: usize = 6;

/// What the user is writing that a list offers rows for: its sign before
/// the caret and what they typed after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// Where the sign is.
    pub start: usize,
    /// Where what was typed ends: the caret, or the end of a command's
    /// name.
    pub end: usize,
    pub text: String,
    /// The name is written whole, as a waiting command's: rows match it
    /// exactly, not as a prefix.
    pub whole: bool,
}

/// A row a list keeps its highlight on by `key`, so the highlight stays on
/// its row as others come and go.
pub trait Keyed {
    type Key: Clone + PartialEq + 'static;
    fn key(&self) -> Self::Key;
}

/// Which row Up, Down, Return and Tab act on, and whether Escape closed
/// the list. It follows the query: a new one opens the list again on its
/// first row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor<K> {
    query: Option<Query>,
    on: Option<K>,
    closed: bool,
}

impl<K> Default for Cursor<K> {
    fn default() -> Self {
        Cursor {
            query: None,
            on: None,
            closed: false,
        }
    }
}

impl<K: Clone + PartialEq> Cursor<K> {
    /// Follows the field's query; the same one keeps the row.
    pub fn follow(&mut self, query: Option<&Query>) {
        if self.query.as_ref() != query {
            *self = Cursor {
                query: query.cloned(),
                ..Cursor::default()
            };
        }
    }

    /// Whether the list shows `rows` for the query it follows.
    pub fn shows<R>(&self, rows: &[R]) -> bool {
        self.query.is_some() && !self.closed && !rows.is_empty()
    }

    /// The highlighted row: the one moved to while it is there, else the
    /// first.
    pub fn at<R: Keyed<Key = K>>(&self, rows: &[R]) -> usize {
        (self.on.as_ref())
            .and_then(|on| rows.iter().position(|r| r.key() == *on))
            .unwrap_or(0)
    }

    /// Down, or Up with `-1`, from the end round to the start.
    pub fn step<R: Keyed<Key = K>>(&mut self, rows: &[R], by: isize) {
        if rows.is_empty() {
            return;
        }
        let at = self.at(rows).cast_signed() + by;
        let to = at.rem_euclid(rows.len().cast_signed()).cast_unsigned();
        self.on = Some(rows[to].key());
    }

    /// Escape: closed until the query changes.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Open again after Escape.
    pub fn open(&mut self) {
        self.closed = false;
    }
}

/// A field whose text the app writes too, not only the user. The lists of
/// the chat's hear the caret and the focus it reports. The app puts `at`
/// on the field, so a pick leaves the caret after what it wrote.
#[derive(Clone, Copy)]
pub struct Field {
    /// `None` while a range is selected, which writes no query.
    caret: Signal<Option<usize>>,
    focused: Signal<bool>,
    /// What it reported last, or the app gave it since.
    holds: Signal<String>,
    pub at: ElementRef,
}

impl Field {
    pub fn new() -> Field {
        Field {
            caret: signal(None),
            focused: signal(false),
            holds: signal(String::new()),
            at: element_ref(),
        }
    }

    /// The field's `on_change`, before the app takes `text`.
    pub fn typed(&self, text: &str) {
        self.holds.set(text.to_owned());
    }

    /// Makes the field show `value`, its value, at once when the app and
    /// not the user changed it, as a draft that was sent. A phone holds a
    /// value set while the input method composes a word until the word
    /// ends, and drops it at the next key.
    pub fn follow(&self, value: impl Fn() -> String + 'static) {
        let Field { holds, at, .. } = *self;
        effect(move || {
            let value = value();
            untracked(|| {
                if holds.with(|h| *h != value) {
                    holds.set(value);
                    at.commit_composition();
                }
            });
        });
    }

    /// The field's `on_selection_change`.
    pub fn selected(&self, s: &Selection) {
        let caret = (s.start == s.end).then_some(s.end as usize);
        self.caret.set(caret);
    }

    /// The field's `on_focus` and `on_blur`.
    pub fn focus(&self, focused: bool) {
        self.focused.set(focused);
    }

    pub fn focused(&self) -> bool {
        self.focused.get()
    }

    pub fn caret(&self) -> Option<usize> {
        self.caret.get()
    }

    /// Puts `text`, which the user pasted, in place of the selection, for a
    /// field that only reports a paste (`PasteBehavior::Report`).
    pub fn paste(&self, text: &str) {
        // The empty text would delete the selection.
        if !text.is_empty() {
            // A field that composes a word takes no text.
            self.at.commit_composition();
            self.at.insert_text(text);
        }
    }

    /// Puts the caret at `caret`, after a pick wrote the draft.
    pub fn put_caret(&self, caret: usize) {
        // Before the caret moves, not after as `follow` would: pinyin typed
        // to filter is composing.
        self.at.commit_composition();
        self.caret.set(Some(caret));
        let caret = u32::try_from(caret).unwrap_or(u32::MAX);
        self.at.set_selection(caret, caret);
    }
}

impl Default for Field {
    fn default() -> Self {
        Field::new()
    }
}

/// One list as a composer holds it, for the conversation the field writes
/// in: its query, its rows, and the cursor over them.
pub struct List<R: Keyed + 'static> {
    pub field: Field,
    query: Memo<Option<Query>>,
    rows: Memo<Vec<R>>,
    cursor: Signal<Cursor<R::Key>>,
}

impl<R: Keyed + 'static> Clone for List<R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<R: Keyed + 'static> Copy for List<R> {}

impl<R: Keyed + Clone + PartialEq + 'static> List<R> {
    pub fn new(
        field: Field,
        place: Memo<Option<Place>>,
        query: Memo<Option<Query>>,
        rows: impl Fn(&Query, &Place) -> Vec<R> + 'static,
    ) -> List<R> {
        let rows = computed(move || match (query.get(), place.get()) {
            (Some(q), Some(at)) => rows(&q, &at),
            _ => Vec::new(),
        });
        let cursor = signal(Cursor::default());
        // Each new query is written back at once: a cursor that only a
        // copy followed would bring Escape's close, or a moved highlight,
        // back with an equal query typed later. Another conversation
        // starts afresh.
        effect(move || {
            let (_, q) = (place.get(), query.get());
            let mut fresh = Cursor::default();
            fresh.follow(q.as_ref());
            untracked(|| cursor.set(fresh));
        });
        List {
            field,
            query,
            rows,
            cursor,
        }
    }

    pub fn query(&self) -> Option<Query> {
        self.query.get()
    }

    pub fn rows(&self) -> Vec<R> {
        self.rows.get()
    }

    /// The cursor as it follows the query now.
    fn cursor(&self) -> Cursor<R::Key> {
        let mut cursor = self.cursor.get();
        cursor.follow(self.query.get().as_ref());
        cursor
    }

    /// Whether the list shows: the field has the focus and its query
    /// finds rows, and Escape did not close it.
    pub fn shows(&self) -> bool {
        self.field.focused.get() && self.rows.with(|rows| self.cursor().shows(rows))
    }

    /// Whether the row of `key` is the highlighted one.
    pub fn on(&self, key: &R::Key) -> bool {
        (self.rows).with(|rows| {
            rows.get(self.cursor().at(rows))
                .is_some_and(|r| r.key() == *key)
        })
    }

    /// Down, or Up with `-1`.
    pub fn step(&self, by: isize) {
        let mut cursor = untracked(|| self.cursor());
        self.rows.with_untracked(|rows| cursor.step(rows, by));
        self.cursor.set(cursor);
    }

    /// Escape.
    pub fn close(&self) {
        let mut cursor = untracked(|| self.cursor());
        cursor.close();
        self.cursor.set(cursor);
    }

    /// Open again after Escape, with the focus in the field, which the
    /// list needs to show.
    pub fn open(&self) {
        self.field.at.focus();
        let mut cursor = untracked(|| self.cursor());
        cursor.open();
        self.cursor.set(cursor);
    }

    /// The highlighted row, which Return and Tab pick.
    pub fn highlighted(&self) -> Option<R> {
        let rows = self.rows.get_untracked();
        let at = untracked(|| self.cursor()).at(&rows);
        rows.into_iter().nth(at)
    }

    /// The row of `key`, with the query it answers, which a pick replaces.
    pub fn row(&self, key: &R::Key) -> Option<(Query, R)> {
        let query = self.query.get_untracked()?;
        let rows = self.rows.get_untracked();
        Some((query, rows.into_iter().find(|r| r.key() == *key)?))
    }
}

/// The byte offset of UTF-16 offset `at` in `text`, at a character's
/// start: the end for one past it.
pub(crate) fn byte_at(text: &str, at: usize) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        if units + c.len_utf16() > at {
            return i;
        }
        units += c.len_utf16();
    }
    text.len()
}

pub(crate) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}
