//! What the core sends of what the user wrote or chose: text as
//! `valid_chat` takes it, and a file under a name `ChatFile::valid` takes,
//! or why it sends nothing.

use howl_proto::{ChatFile, Hash, MAX_CHAT_CHARS, MAX_FILE, MAX_FILE_NAME, safe_file_name};

#[cfg(test)]
use howl_proto::valid_chat;

use crate::view::NotSent;

/// The spaces a tab becomes: `valid_chat` takes no tab.
const TAB: &str = "    ";
/// The longest extension a name cut to `MAX_FILE_NAME` keeps.
const MAX_EXTENSION: usize = 16;

/// The text a message sends for what the user wrote: line ends as `\n`,
/// tabs as spaces, no other control character, and no blank lines or
/// white space around it, within `max` characters. The first line keeps
/// its indent.
pub fn chat_text_within(text: &str, max: usize) -> Result<String, NotSent> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push('\n');
            }
            '\t' => out.push_str(TAB),
            c if c.is_control() && c != '\n' => {}
            c => out.push(c),
        }
    }
    let lead = out.len() - out.trim_start().len();
    let start = out[..lead].rfind('\n').map_or(0, |i| i + 1);
    let text = out[start..].trim_end();
    if text.is_empty() {
        return Err(NotSent::Empty);
    }
    if text.chars().count() > max {
        return Err(NotSent::TooLong);
    }
    debug_assert!(howl_proto::valid_chat_within(text, max), "{text:?}");
    Ok(text.to_owned())
}

/// The text a message sends for what the user wrote within `MAX_CHAT_CHARS`.
pub fn chat_text(text: &str) -> Result<String, NotSent> {
    chat_text_within(text, MAX_CHAT_CHARS)
}

/// Whether a file of `size` bytes goes to a server that takes files of up
/// to `max` bytes, as `ServerInfo::max_file` gives, when first sent and
/// when sent again.
pub fn file_fits(size: u64, max: usize) -> Result<(), NotSent> {
    let max = max.min(MAX_FILE) as u64;
    match size > max {
        true => Err(NotSent::TooLarge { max }),
        false => Ok(()),
    }
}

/// The file a message sends for the `size` bytes under `hash` the user
/// chose as `name`, to a server that takes files of up to `max` bytes, as
/// `ServerInfo::max_file` gives: under what `safe_file_name` makes of the name,
/// cut before its extension where it is over `MAX_FILE_NAME` bytes.
pub fn chat_file(name: &str, hash: Hash, size: u64, max: usize) -> Result<ChatFile, NotSent> {
    if size == 0 {
        return Err(NotSent::EmptyFile);
    }
    file_fits(size, max)?;
    let name = cut(&safe_file_name(name));
    if !name.chars().any(|c| c != '.' && c != ' ') {
        return Err(NotSent::BadName);
    }
    let file = ChatFile {
        hash,
        name,
        size: size as u32,
    };
    debug_assert!(file.valid(), "{file:?}");
    Ok(file)
}

/// `name` within `MAX_FILE_NAME` bytes, its extension kept if short.
fn cut(name: &str) -> String {
    if name.len() <= MAX_FILE_NAME {
        return name.to_owned();
    }
    let ext = match name.rsplit_once('.') {
        Some((_, ext)) if ext.len() <= MAX_EXTENSION => &name[name.len() - ext.len() - 1..],
        _ => "",
    };
    let mut stem = MAX_FILE_NAME - ext.len();
    while !name.is_char_boundary(stem) {
        stem -= 1;
    }
    format!("{}{ext}", &name[..stem])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_keeps_its_indent_and_drops_what_valid_chat_refuses() {
        let sent = |t: &str| chat_text(t);
        assert_eq!(sent("    cargo test\n"), Ok("    cargo test".into()));
        assert_eq!(
            sent(" \n\n  a\r\n\tb \r c\n\n"),
            Ok("  a\n    b \n c".into())
        );
        assert_eq!(sent("a\u{7}b\u{0}"), Ok("ab".into()));
        assert_eq!(sent("好\r\n的"), Ok("好\n的".into()));
        assert_eq!(sent(""), Err(NotSent::Empty));
        assert_eq!(sent(" \r\n\t\u{7}"), Err(NotSent::Empty));
        let full = "名".repeat(MAX_CHAT_CHARS);
        assert_eq!(sent(&format!("{full}\n")), Ok(full.clone()));
        assert_eq!(sent(&format!("{full}a")), Err(NotSent::TooLong));
        assert_eq!(
            sent(&"a\t".repeat(MAX_CHAT_CHARS / 5 + 1)),
            Err(NotSent::TooLong)
        );
        for t in ["\u{85}x", "x\u{2028}y", " \u{3000}x", "a\r\rb"] {
            assert!(valid_chat(&sent(t).unwrap()), "{t:?}");
        }
    }

    #[test]
    fn a_file_name_becomes_one_another_device_saves_under() {
        let name = |n: &str| chat_file(n, Hash([1; 32]), 1, MAX_FILE).map(|f| f.name);
        assert_eq!(name("notes\\old.txt"), Ok("notes_old.txt".into()));
        assert_eq!(name("a/b\u{1}.pdf"), Ok("a_b_.pdf".into()));
        assert_eq!(name("Why Rust?.pdf"), Ok("Why Rust_.pdf".into()));
        assert_eq!(name("<\"a\":b*|>.txt"), Ok("__a__b___.txt".into()));
        assert_eq!(
            name("invoice\u{202E}fdp.exe"),
            Ok("invoice_fdp.exe".into()),
            "nothing turns the text around"
        );
        assert_eq!(name("我的　报告 v2.pdf"), Ok("我的　报告 v2.pdf".into()));
        assert_eq!(name(".. ."), Err(NotSent::BadName));
        assert_eq!(name(""), Err(NotSent::BadName));
        let long = format!("{}.pdf", "报".repeat(100));
        let cut = name(&long).unwrap();
        assert!(
            cut.len() <= MAX_FILE_NAME && cut.ends_with("报.pdf"),
            "{cut}"
        );
        let odd = format!("a.{}", "x".repeat(300));
        assert_eq!(name(&odd).unwrap().len(), MAX_FILE_NAME);
        let file = |size| chat_file("a.zip", Hash([1; 32]), size, MAX_FILE);
        assert_eq!(file(0), Err(NotSent::EmptyFile));
        let max = MAX_FILE as u64;
        assert_eq!(file(max + 1), Err(NotSent::TooLarge { max }));
        assert_eq!(file(MAX_FILE as u64).map(|f| f.size), Ok(MAX_FILE as u32));
    }
}
