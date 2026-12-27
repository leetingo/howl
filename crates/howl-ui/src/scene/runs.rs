//! A message's text cut into runs: the bot command it invokes, plain
//! words, the mentions the core marks, and web addresses that open in the
//! browser.

use howl_client::{ExtensionInfo, Message, invoked};

use crate::strings;

/// What a run of a message's text is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunKind {
    Plain,
    Mention,
    /// A web address, with the URL it opens.
    Link(String),
    /// The `/` and the name of the bot command the message invokes, with
    /// whose it is, as `strings::command_of` says.
    Command(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextRun {
    pub text: String,
    pub kind: RunKind,
}

/// The text of `m` cut into runs, each mention the core marks one of its
/// own, so every app marks it alike. A name two members share is one run.
/// Links are found only in the text between mentions, so a link never
/// splits a mention. The command the server kept on it is a run of its
/// own, named for its bot in `bots`; a text that only looks like one is
/// plain.
pub fn text_runs(m: &Message, bots: &[ExtensionInfo]) -> Vec<TextRun> {
    let text = m.text.as_str();
    let mut runs = Vec::new();
    let mut at = 0;
    let named = |c: &&howl_client::Invoke| invoked(text).is_some_and(|(name, _)| name == c.name);
    if let Some(c) = m.command.as_ref().filter(named) {
        at = 1 + c.name.len();
        let bot = bots.iter().find(|b| b.id == c.bot).map(|b| b.name.as_str());
        runs.push(TextRun {
            text: text[..at].to_owned(),
            kind: RunKind::Command(strings::command_of(bot)),
        });
    }
    for mention in &m.mentions {
        let start = usize::from(mention.start);
        if start < at || mention.span(text).is_none() {
            continue;
        }
        plain_runs(&text[at..start], &mut runs);
        at = usize::from(mention.end);
        runs.push(TextRun {
            text: text[start..at].to_owned(),
            kind: RunKind::Mention,
        });
    }
    plain_runs(&text[at..], &mut runs);
    runs
}

/// Cuts `text` into plain runs and links. A link starts with `http://` or
/// `https://`, not right after an ASCII letter or digit, and runs as far
/// as `extent` lets it, less the punctuation that ends a sentence.
fn plain_runs(text: &str, runs: &mut Vec<TextRun>) {
    let mut plain = 0;
    let mut from = 0;
    while let Some(start) = scheme_at(text, from) {
        let rest = &text[start..];
        let end = start + trimmed(&rest[..extent(rest)]).len();
        let Some(url) = web_url(&text[start..end]) else {
            from = start + 1;
            continue;
        };
        push_plain(&text[plain..start], runs);
        runs.push(TextRun {
            text: text[start..end].to_owned(),
            kind: RunKind::Link(url),
        });
        plain = end;
        from = end;
    }
    push_plain(&text[plain..], runs);
}

fn push_plain(text: &str, runs: &mut Vec<TextRun>) {
    if !text.is_empty() {
        runs.push(TextRun {
            text: text.to_owned(),
            kind: RunKind::Plain,
        });
    }
}

/// How far an address at the start of `rest` may run: to white space, a
/// control character, or a character outside ASCII that is no letter or
/// digit, such as `。` or `，`. A letter or digit outside ASCII also ends
/// it right after an ASCII letter or digit: Chinese text often follows an
/// address with no space. So `看https://b23.tv/AbC9好玩` ends at `AbC9`,
/// while `https://zh.wikipedia.org/wiki/中文` keeps `中文`, which starts
/// a part of the path after `/`. An address that ends in Chinese takes
/// the Chinese glued to it.
fn extent(rest: &str) -> usize {
    let mut last = ' ';
    rest.char_indices()
        .find(|&(_, c)| {
            let stops = match c.is_ascii() {
                true => !c.is_ascii_graphic(),
                false => !c.is_alphanumeric() || last.is_ascii_alphanumeric(),
            };
            last = c;
            stops
        })
        .map_or(rest.len(), |(at, _)| at)
}

/// Where the next `http://` or `https://` at or after `from` starts, in
/// any letter case, when no ASCII letter or digit comes right before it.
fn scheme_at(text: &str, from: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    (from..bytes.len()).find(|&i| {
        let rest = &bytes[i..];
        let scheme = rest.len() >= 7
            && rest[..4].eq_ignore_ascii_case(b"http")
            && (rest[4..].starts_with(b"://")
                || rest[4..5].eq_ignore_ascii_case(b"s") && rest[5..].starts_with(b"://"));
        scheme && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
    })
}

/// `address` without the punctuation that ends the sentence around it. A
/// closing bracket stays while the address holds the one it closes, as in
/// `http://[::1]` or `/wiki/Rust_(programming_language)`.
fn trimmed(address: &str) -> &str {
    // Counted once: a long run of brackets would else count them all again
    // for each one dropped.
    let unpaired = |open: char, close: char| {
        let count = |c: char| address.matches(c).count();
        (close, count(close).saturating_sub(count(open)))
    };
    let mut unpaired = [unpaired('(', ')'), unpaired('[', ']'), unpaired('{', '}')];
    address.trim_end_matches(|c| match c {
        '.' | ',' | ';' | ':' | '!' | '?' | '>' | '\'' | '"' => true,
        _ => {
            let extra = (unpaired.iter_mut()).find(|(close, left)| *close == c && *left > 0);
            extra.map(|(_, left)| *left -= 1).is_some()
        }
    })
}

/// The URL `address` opens, when it is a web address with a host.
fn web_url(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|h| !h.is_empty()))
        .then(|| url.into())
}

#[cfg(test)]
mod tests {
    use howl_client::UserId;

    use super::*;
    use crate::fixture;

    fn said(text: &str, mentions: Vec<howl_client::Mention>) -> Message {
        Message {
            text: text.into(),
            mentions,
            ..fixture::message(1, 2)
        }
    }

    fn at(user: u8, start: u16, end: u16) -> howl_client::Mention {
        howl_client::Mention {
            user: UserId([user; 32]),
            start,
            end,
        }
    }

    fn plain(t: &str) -> TextRun {
        TextRun {
            text: t.into(),
            kind: RunKind::Plain,
        }
    }

    fn mention(t: &str) -> TextRun {
        TextRun {
            text: t.into(),
            kind: RunKind::Mention,
        }
    }

    fn link(t: &str, url: &str) -> TextRun {
        TextRun {
            text: t.into(),
            kind: RunKind::Link(url.into()),
        }
    }

    fn runs(text: &str) -> Vec<TextRun> {
        text_runs(&said(text, vec![]), &[])
    }

    /// The command the server kept on a message is a run of its own, named
    /// for its bot; a text that only looks like one is plain.
    #[test]
    fn the_command_a_message_invokes_is_a_run_of_its_own() {
        let dice = howl_client::ExtensionInfo {
            name: "骰子".into(),
            ..crate::fixture::extension(5)
        };
        let command = |bot: u8| howl_client::Invoke {
            bot: UserId([bot; 32]),
            name: "roll".into(),
        };
        let invoked = |text: &str, bot: u8| Message {
            command: Some(command(bot)),
            ..said(text, vec![at(1, 6, 13)])
        };
        let cmd = |t: &str, whose: &str| TextRun {
            text: t.into(),
            kind: RunKind::Command(whose.into()),
        };
        let bots = [dice];
        assert_eq!(
            text_runs(&invoked("/roll @林舟 2d20", 5), &bots),
            vec![
                cmd("/roll", "骰子的命令"),
                plain(" "),
                mention("@林舟"),
                plain(" 2d20")
            ]
        );
        assert_eq!(
            text_runs(&invoked("/roll", 6), &bots),
            vec![cmd("/roll", strings::COMMAND.get())],
            "a bot the server no longer lists"
        );
        assert_eq!(
            text_runs(&invoked("/rolls", 5), &bots),
            vec![plain("/rolls")],
            "another name"
        );
        assert_eq!(runs("/roll 2d20"), vec![plain("/roll 2d20")], "no command");
    }

    #[test]
    fn the_mentions_the_core_marks_are_runs_of_their_own() {
        assert_eq!(
            text_runs(&said("@林舟 八点半见", vec![at(1, 0, 7)]), &[]),
            vec![mention("@林舟"), plain(" 八点半见")]
        );
        // The name as written stays, whatever the member is called now.
        assert_eq!(
            text_runs(
                &said("问@阿岚和@阿岚", vec![at(2, 3, 10), at(3, 3, 10)]),
                &[]
            ),
            vec![plain("问"), mention("@阿岚"), plain("和@阿岚")]
        );
        assert_eq!(runs("@林舟"), vec![plain("@林舟")]);
        assert_eq!(runs(""), Vec::<TextRun>::new());
    }

    #[test]
    fn a_web_address_is_a_link_to_its_url() {
        assert_eq!(
            runs("房间 https://b23.tv/AbC9 来"),
            vec![
                plain("房间 "),
                link("https://b23.tv/AbC9", "https://b23.tv/AbC9"),
                plain(" 来"),
            ]
        );
        assert_eq!(
            runs("http://example.com"),
            vec![link("http://example.com", "http://example.com/")]
        );
        assert_eq!(
            runs("HTTPS://Example.com/a?b=1#c"),
            vec![link(
                "HTTPS://Example.com/a?b=1#c",
                "https://example.com/a?b=1#c"
            )]
        );
        assert_eq!(
            runs("a https://x.cn b https://y.cn"),
            vec![
                plain("a "),
                link("https://x.cn", "https://x.cn/"),
                plain(" b "),
                link("https://y.cn", "https://y.cn/"),
            ]
        );
    }

    #[test]
    fn only_web_addresses_with_a_host_are_links() {
        for text in [
            "ftp://example.com",
            "mailto:a@example.com",
            "example.com",
            "www.example.com",
            "https://",
            "http:/example.com",
            "xhttps://example.com",
            "看 https:// 这里",
        ] {
            assert_eq!(runs(text), vec![plain(text)], "{text}");
        }
    }

    #[test]
    fn the_punctuation_that_ends_a_sentence_stays_out_of_the_link() {
        for end in [
            ".", ",", ";", ":", "!", "?", ")", "]", "}", ">", "'", "\"", "...", "!)", "。", "，",
            "；", "：", "！", "？", "）", "】", "」", "』", "》", "、",
        ] {
            assert_eq!(
                runs(&format!("https://x.cn/a{end}")),
                vec![link("https://x.cn/a", "https://x.cn/a"), plain(end)],
                "{end}"
            );
        }
        assert_eq!(
            runs("（https://x.cn/a）"),
            vec![
                plain("（"),
                link("https://x.cn/a", "https://x.cn/a"),
                plain("）")
            ]
        );
        assert_eq!(
            runs("<https://x.cn/a>"),
            vec![
                plain("<"),
                link("https://x.cn/a", "https://x.cn/a"),
                plain(">")
            ]
        );
    }

    #[test]
    fn a_closing_bracket_the_link_opened_stays_in_it() {
        let wiki = "https://en.wikipedia.org/wiki/Rust_(programming_language)";
        assert_eq!(runs(wiki), vec![link(wiki, wiki)]);
        assert_eq!(
            runs(&format!("({wiki})")),
            vec![plain("("), link(wiki, wiki), plain(")")]
        );
        assert_eq!(
            runs(&format!("{wiki}.")),
            vec![link(wiki, wiki), plain(".")]
        );
    }

    #[test]
    fn each_kind_of_bracket_pairs_by_itself() {
        assert_eq!(
            runs("https://x.cn/(a))]."),
            vec![link("https://x.cn/(a)", "https://x.cn/(a)"), plain(")].")]
        );
        assert_eq!(
            runs("https://x.cn/[a)])"),
            vec![link("https://x.cn/[a)]", "https://x.cn/[a)]"), plain(")")]
        );
    }

    #[test]
    fn chinese_text_right_after_an_address_ends_the_link() {
        assert_eq!(
            runs("看https://b23.tv/AbC9好玩"),
            vec![
                plain("看"),
                link("https://b23.tv/AbC9", "https://b23.tv/AbC9"),
                plain("好玩"),
            ]
        );
    }

    #[test]
    fn text_outside_ascii_stays_in_a_path_or_query_it_starts_a_part_of() {
        for (text, url) in [
            (
                "https://zh.wikipedia.org/wiki/中文",
                "https://zh.wikipedia.org/wiki/%E4%B8%AD%E6%96%87",
            ),
            (
                "https://www.baidu.com/s?wd=中文&ie=utf-8",
                "https://www.baidu.com/s?wd=%E4%B8%AD%E6%96%87&ie=utf-8",
            ),
            (
                "https://x.cn/a#第二节",
                "https://x.cn/a#%E7%AC%AC%E4%BA%8C%E8%8A%82",
            ),
            ("https://例子.中国/", "https://xn--fsqu00a.xn--fiqs8s/"),
        ] {
            assert_eq!(runs(text), vec![link(text, url)], "{text}");
        }
        assert_eq!(
            runs("看https://zh.wikipedia.org/wiki/中文。好"),
            vec![
                plain("看"),
                link(
                    "https://zh.wikipedia.org/wiki/中文",
                    "https://zh.wikipedia.org/wiki/%E4%B8%AD%E6%96%87"
                ),
                plain("。好"),
            ]
        );
        assert_eq!(
            runs("https://x.cn/s?q=中文，再看"),
            vec![
                link(
                    "https://x.cn/s?q=中文",
                    "https://x.cn/s?q=%E4%B8%AD%E6%96%87"
                ),
                plain("，再看"),
            ]
        );
    }

    #[test]
    fn a_bracket_pair_the_address_holds_stays_in_it() {
        assert_eq!(
            runs("http://[::1]"),
            vec![link("http://[::1]", "http://[::1]/")]
        );
        assert_eq!(
            runs("看 http://[::1]:8080/a。"),
            vec![
                plain("看 "),
                link("http://[::1]:8080/a", "http://[::1]:8080/a"),
                plain("。"),
            ]
        );
        assert_eq!(
            runs("[https://x.cn/a]"),
            vec![
                plain("["),
                link("https://x.cn/a", "https://x.cn/a"),
                plain("]")
            ]
        );
    }

    #[test]
    fn a_link_never_splits_a_mention() {
        // "https://x.cn/" then the mention "@林舟" (bytes 13..20).
        assert_eq!(
            text_runs(&said("https://x.cn/@林舟 好", vec![at(1, 13, 20)]), &[]),
            vec![
                link("https://x.cn/", "https://x.cn/"),
                mention("@林舟"),
                plain(" 好"),
            ]
        );
        assert_eq!(
            text_runs(&said("@林舟 https://x.cn", vec![at(1, 0, 7)]), &[]),
            vec![
                mention("@林舟"),
                plain(" "),
                link("https://x.cn", "https://x.cn/"),
            ]
        );
    }
}
