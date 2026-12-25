//! The list over the chat's field while the user writes a mention: who is
//! online, the people in the chat's channel first, then the others, then
//! the bots. A pick writes the text that the core's `mentions` reads back
//! as the one picked, so the draft stays plain text.
//!
//! Offsets in the field are UTF-16 units, as the platforms report the
//! caret and take a selection.

use howl_client::{ChannelId, Member, MemberInfo, Person, Room, UserId, mention_text};
use nsh_core::prelude::{Memo, computed};
use pinyin::ToPinyin;

use crate::drafts::Place;
use crate::images::{self, Face};
use crate::language::Word;
use crate::live::Live;
use crate::picker::{Field, Keyed, List, Query, byte_at, utf16_len};
use crate::{scene, strings};

/// The mention the caret at `caret` writes in `text`: the last `@` before
/// it, with no space or line break between. An `@` opens a mention at the
/// start, after a space or a sign, or after a Chinese character, which no
/// space parts from the next word; so an address such as `a@b.com` is
/// none. A caret past the end stands at the end, as one reported before
/// the text it follows.
pub fn query(text: &str, caret: usize) -> Option<Query> {
    let before = &text[..byte_at(text, caret)];
    let at = before.rfind('@')?;
    let typed = &before[at + 1..];
    if typed.contains(char::is_whitespace) {
        return None;
    }
    let opens = before[..at]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_alphanumeric() || c.to_pinyin().is_some());
    opens.then(|| Query {
        whole: false,
        start: utf16_len(&before[..at]),
        end: utf16_len(before),
        text: typed.to_owned(),
    })
}

/// The list's groups, in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// People in the channel whose chat it is.
    Here,
    /// People online elsewhere on the server.
    Online,
    Bots,
}

impl Group {
    pub fn head(self) -> Word {
        match self {
            Group::Here => strings::MENTION_HERE,
            Group::Online => strings::MENTION_ONLINE,
            Group::Bots => strings::BOTS,
        }
    }
}

/// One person or bot the list offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: UserId,
    pub group: Group,
    /// The first row of its group, under the group's head.
    pub opens: bool,
    pub face: Face,
    pub name: String,
    /// As the members show it.
    pub suffix: Option<String>,
    pub bot: bool,
    /// What a pick writes in place of the `@` and the query.
    mention: String,
}

impl Keyed for Row {
    type Key = UserId;
    fn key(&self) -> UserId {
        self.id
    }
}

/// Whom the list offers for `query` in the chat of `channel`: everyone
/// online but this user, in `Group` order and `scene::in_order` within
/// each, whose name holds the query (in any case) or whose pinyin starts
/// with it; everyone for an empty query. `listed` is the server's member
/// list, if the app asked for it: the core names offline members by it
/// too, so a pick tells the one picked from them.
pub fn rows(room: &Room, listed: &[MemberInfo], channel: ChannelId, query: &str) -> Vec<Row> {
    let people = people(room, listed);
    let query = query.to_lowercase();
    let matches = |m: &Member| {
        m.name.to_lowercase().contains(&query) || scene::name_key(&m.name).starts_with(&query)
    };
    let mut shown: Vec<Member> = (room.members.iter())
        .filter(|m| m.id != room.me && matches(m))
        .cloned()
        .collect();
    scene::in_order(&mut shown);
    let group = |m: &Member| match (m.bot, m.channel == channel) {
        (true, _) => Group::Bots,
        (false, true) => Group::Here,
        (false, false) => Group::Online,
    };
    // A stable sort keeps each group in `in_order`.
    shown.sort_by_key(group);
    let mut rows: Vec<Row> = Vec::with_capacity(shown.len());
    for m in shown {
        let Some(mention) = mention_text(m.id, &people) else {
            continue;
        };
        let group = group(&m);
        rows.push(Row {
            id: m.id,
            group,
            opens: rows.last().is_none_or(|r| r.group != group),
            face: images::member_face(&m),
            name: m.name,
            suffix: m.suffix,
            bot: m.bot,
            mention,
        });
    }
    rows
}

/// Whom the core's `mentions` reads a sent text against: everyone online,
/// and the listed members who are not.
fn people<'a>(room: &'a Room, listed: &'a [MemberInfo]) -> Vec<Person<'a>> {
    let online = room.members.iter().map(|m| Person {
        id: m.id,
        name: &m.name,
        bot: m.bot,
    });
    let mut people: Vec<_> = online.collect();
    for m in listed {
        if !people.iter().any(|p| p.id == m.id) {
            people.push(Person {
                id: m.id,
                name: &m.name,
                bot: false,
            });
        }
    }
    people
}

/// `text` with `row`'s mention and a space in place of the `@` and the
/// query, and the caret after the space. A space already after the query
/// serves.
pub fn pick(text: &str, query: &Query, row: &Row) -> (String, usize) {
    let (start, end) = (byte_at(text, query.start), byte_at(text, query.end));
    let rest = &text[end..];
    let space = if rest.starts_with(' ') { "" } else { " " };
    let head = format!("{}{}{space}", &text[..start], row.mention);
    let caret = utf16_len(&head) + usize::from(space.is_empty());
    (head + rest, caret)
}

/// The list as a composer holds it, for the conversation the field
/// writes in.
#[derive(Clone, Copy)]
pub struct Picker {
    live: Live,
    place: Memo<Option<Place>>,
    list: List<Row>,
}

impl Picker {
    pub(crate) fn new(live: Live, field: Field, place: Memo<Option<Place>>) -> Picker {
        let query = computed(move || {
            let (at, caret) = (place.get()?, field.caret()?);
            live.drafts.with(|d| query(d.get(&at), caret))
        });
        let list = List::new(field, place, query, move |q: &Query, at: &Place| {
            let listed = live.members.with(|m| m.get(&at.server).cloned());
            live.servers.with(|all| {
                let server = all.iter().find(|s| s.key == at.server);
                let room = server.and_then(|s| s.room.as_ref());
                room.map(|r| {
                    rows(
                        r,
                        listed.as_deref().unwrap_or_default(),
                        at.channel,
                        &q.text,
                    )
                })
                .unwrap_or_default()
            })
        });
        Picker { live, place, list }
    }

    pub fn rows(&self) -> Vec<Row> {
        self.list.rows()
    }

    /// Whether the list shows: the field has the focus and its query
    /// finds someone, and Escape did not close it.
    pub(crate) fn shows(&self) -> bool {
        self.list.shows()
    }

    /// Whether row `id` is the highlighted one.
    pub fn on(&self, id: UserId) -> bool {
        self.list.on(&id)
    }

    /// Down, or Up with `-1`.
    pub fn step(&self, by: isize) {
        self.list.step(by);
    }

    /// Escape.
    pub fn close(&self) {
        self.list.close();
    }

    /// Return or Tab: picks the highlighted row.
    pub fn choose(&self) {
        if let Some(row) = self.list.highlighted() {
            self.pick(row.id);
        }
    }

    /// Writes row `id`'s mention into the draft in place of the query, and
    /// puts the caret after it.
    pub fn pick(&self, id: UserId) {
        let (Some(at), Some((q, row))) = (self.place.get_untracked(), self.list.row(&id)) else {
            return;
        };
        let text = self.live.drafts.with_untracked(|d| d.get(&at).to_owned());
        let (text, caret) = pick(&text, &q, &row);
        self.live.drafts.update(|d| d.write(at, &text));
        self.list.field.put_caret(caret);
    }
}

#[cfg(test)]
mod tests {
    use howl_client::{MemberInfo, UserId, mentions};

    use super::*;
    use crate::fixture::{ME, bot, member, room};
    use crate::picker::Cursor;

    /// A query is the text from an `@` to the caret, when the `@` opens a
    /// word and no space follows it.
    #[test]
    fn a_query_is_an_at_that_opens_a_word_up_to_the_caret() {
        let q = |text: &str| query(text, utf16_len(text)).map(|q| q.text);
        assert_eq!(q("@").as_deref(), Some(""));
        assert_eq!(q("@阿").as_deref(), Some("阿"));
        assert_eq!(q("hi @an").as_deref(), Some("an"));
        assert_eq!(q("hi\n@an").as_deref(), Some("an"));
        assert_eq!(q("(@an").as_deref(), Some("an"));
        assert_eq!(q("好，@an").as_deref(), Some("an"));
        assert_eq!(q("谢谢@阿青").as_deref(), Some("阿青"));
        assert_eq!(q("a@b.com"), None, "inside a word");
        assert_eq!(q("@an b"), None, "across a space");
        assert_eq!(q("@an\nb"), None, "across a line break");
        assert_eq!(q("no at"), None);
        // The caret, not the end, ends it; in UTF-16 units.
        let text = "😀@阿青 hi";
        let at = query(text, 4).unwrap();
        assert_eq!((at.start, at.end, at.text.as_str()), (2, 4, "阿"));
        assert_eq!(query(text, 99), None, "past the end is the end");
        assert_eq!(query(text, 1), None, "inside a pair, before the @");
    }

    fn named(n: u8, name: &str, channel: u32) -> Member {
        Member {
            name: name.into(),
            ..member(n, channel)
        }
    }

    fn ids(rows: &[Row]) -> Vec<(u8, Group)> {
        rows.iter().map(|r| (r.id.0[0], r.group)).collect()
    }

    /// The people in the chat's channel, then the others online, then
    /// the bots; each group in the members' order; never this user.
    #[test]
    fn rows_go_by_group_then_by_name() {
        let r = room(vec![
            named(1, "我", 1),
            bot(9, 1),
            named(2, "老陈", 2),
            named(3, "阿青", 1),
            named(4, "Bob", 1),
            named(5, "阿岚", 2),
            bot(8, 2),
        ]);
        let rows = rows(&r, &[], ChannelId(1), "");
        use Group::*;
        assert_eq!(
            ids(&rows),
            [
                (3, Here),
                (4, Here),
                (5, Online),
                (2, Online),
                (8, Bots),
                (9, Bots)
            ]
        );
        let opens: Vec<bool> = rows.iter().map(|r| r.opens).collect();
        assert_eq!(opens, [true, false, true, false, true, false]);
        assert!(rows.iter().all(|r| r.id != ME));
        assert_eq!(rows[4].name, "b8");
        assert!(rows[4].bot && !rows[0].bot);
        // In 游戏, 大厅's people are the others.
        let there = super::rows(&r, &[], ChannelId(2), "");
        assert_eq!(there[0].id.0[0], 5);
        assert_eq!(there[1].group, Here);
    }

    /// A query keeps the names that hold it in any case, and those whose
    /// pinyin starts with it; an empty group shows no head.
    #[test]
    fn rows_filter_by_name_and_pinyin() {
        let r = room(vec![
            named(2, "阿岚", 1),
            named(3, "Alice", 2),
            named(4, "老陈", 2),
            named(5, "Malan", 1),
            Member {
                name: "Alarm".into(),
                ..bot(6, 1)
            },
        ]);
        let found = |q: &str| {
            let rows = rows(&r, &[], ChannelId(1), q);
            rows.iter().map(|r| r.id.0[0]).collect::<Vec<_>>()
        };
        assert_eq!(
            found("al"),
            [2, 5, 3, 6],
            "pinyin, inside a name, case, a bot"
        );
        assert_eq!(found("AL"), [2, 5, 3, 6]);
        assert_eq!(found("lan"), [5], "pinyin from its start only");
        assert_eq!(found("岚"), [2]);
        assert_eq!(found("laoc"), [4]);
        assert_eq!(found("zz"), Vec::<u8>::new());
        let rows = rows(&r, &[], ChannelId(1), "laoc");
        assert_eq!((rows[0].group, rows[0].opens), (Group::Online, true));
    }

    /// The mention each row writes, as the core reads the sent text,
    /// names that row alone: for a name two people share, a person and a
    /// bot share, or two bots share; and for an offline member of the
    /// server's list who shares it.
    #[test]
    fn each_rows_mention_names_it_alone() {
        // As the core shows a name that another present member has.
        let suffixed = |m: Member| Member {
            suffix: Some(format!("#{0:02x}{0:02x}", m.id.0[0])),
            ..m
        };
        let r = room(vec![
            suffixed(named(2, "Ann", 1)),
            suffixed(named(3, "Ann", 2)),
            suffixed(named(4, "Dice", 1)),
            suffixed(Member {
                name: "Dice".into(),
                ..bot(5, 1)
            }),
            suffixed(Member {
                name: "Echo".into(),
                ..bot(6, 1)
            }),
            suffixed(Member {
                name: "Echo".into(),
                ..bot(7, 2)
            }),
            named(8, "Lan", 1),
            named(9, "阿青", 1),
        ]);
        let offline = MemberInfo {
            id: UserId([10; 32]),
            name: "Lan".into(),
            admin: false,
            color: crate::fixture::color(10),
            seen: 0,
            silenced: false,
        };
        let listed = [offline];
        let people = people(&r, &listed);
        let rows = rows(&r, &listed, ChannelId(1), "");
        assert_eq!(rows.len(), 8);
        for row in &rows {
            let text = pick("@", &query("@", 1).unwrap(), row).0;
            let named: Vec<UserId> = mentions(&text, &people).iter().map(|m| m.user).collect();
            assert_eq!(named, [row.id], "{text:?}");
        }
        let text = |n: u8| {
            let row = rows.iter().find(|r| r.id.0[0] == n).unwrap();
            row.mention.clone()
        };
        assert_eq!(text(9), "@阿青");
        assert_eq!(text(2), "@Ann#0202");
        assert_eq!(text(5), "@Dice#0505");
        assert_eq!(text(4), "@Dice#0404", "the person too, as shown");
        assert_eq!(text(8), "@Lan#0808", "an offline member has the name");
    }

    /// A pick writes the mention and a space over the `@` and the query,
    /// keeps the text around it, and leaves the caret after the space.
    #[test]
    fn a_pick_writes_the_mention_and_a_space() {
        let r = room(vec![named(2, "阿青", 1)]);
        let row = &rows(&r, &[], ChannelId(1), "")[0];
        let picked = |text: &str, caret: usize| {
            let q = query(text, caret).unwrap();
            pick(text, &q, row)
        };
        assert_eq!(picked("@", 1), ("@阿青 ".into(), 4));
        assert_eq!(picked("hi @aq", 6), ("hi @阿青 ".into(), 7));
        assert_eq!(picked("😀 @a!", 5), ("😀 @阿青 !".into(), 7));
        assert_eq!(
            picked("@a see you", 2),
            ("@阿青 see you".into(), 4),
            "the space after it serves"
        );
    }

    /// The first row is highlighted until Up or Down moves it, which
    /// wraps; the highlight stays on its row as rows change, and goes back
    /// to the first when its row leaves or the query changes. Escape
    /// closes the list until the query changes.
    #[test]
    fn the_cursor_follows_the_rows_and_the_query() {
        let r = room(vec![
            named(2, "a2", 1),
            named(3, "a3", 1),
            named(4, "a4", 1),
        ]);
        let all = rows(&r, &[], ChannelId(1), "");
        let mut c = Cursor::default();
        assert!(!c.shows(&all), "no query");
        let q = query("@", 1);
        c.follow(q.as_ref());
        assert!(c.shows(&all) && !c.shows::<Row>(&[]));
        assert_eq!(c.at(&all), 0);
        c.step(&all, 1);
        c.step(&all, 1);
        assert_eq!(c.at(&all), 2);
        c.step(&all, 1);
        assert_eq!(c.at(&all), 0, "round to the start");
        c.step(&all, -1);
        assert_eq!(c.at(&all), 2, "round to the end");
        assert_eq!(c.at(&all[1..]), 1, "on its row");
        assert_eq!(c.at(&all[..2]), 0, "its row left");
        c.follow(q.as_ref());
        assert_eq!(c.at(&all), 2, "the same query keeps it");
        c.close();
        assert!(!c.shows(&all));
        c.follow(q.as_ref());
        assert!(!c.shows(&all), "closed until the query changes");
        c.follow(query("@a", 2).as_ref());
        assert!(c.shows(&all));
        assert_eq!(c.at(&all), 0);
    }
}
