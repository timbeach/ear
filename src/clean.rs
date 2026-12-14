use crate::session::ParaKind;
use regex::Regex;
use std::sync::OnceLock;

fn ansi_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").unwrap())
}

fn url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"https?://\S+").unwrap())
}

pub fn strip_ansi(s: &str) -> String {
    ansi_re().replace_all(s, "").into_owned()
}

/// man-page overstrike: "X\bX" (bold) and "_\bX" (underline) -> "X".
pub fn strip_overstrike(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if i + 2 < chars.len() && chars[i + 1] == '\u{8}' {
            out.push(chars[i + 2]);
            i += 3;
        } else if chars[i] == '\u{8}' {
            i += 1;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

pub fn drop_urls(s: &str) -> String {
    url_re().replace_all(s, "").into_owned()
}

fn is_emoji(c: char) -> bool {
    matches!(c as u32,
        0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2190..=0x21FF
        | 0x2B00..=0x2BFF | 0xFE00..=0xFE0F)
}

pub fn strip_markup_symbols(s: &str) -> String {
    s.chars()
        .filter(|c| !is_emoji(*c) && !matches!(c, '*' | '_' | '~' | '#' | '`'))
        .collect()
}

pub fn clean_plain(s: &str) -> String {
    let s = strip_ansi(s);
    let s = strip_overstrike(&s);
    let s = s.replace('\u{c}', "\n\n");
    let s = drop_urls(&s);
    strip_markup_symbols(&s)
}

pub fn markdown_to_paragraphs(md: &str) -> Vec<String> {
    markdown_to_blocks(md).into_iter().map(|(t, _)| t).collect()
}

/// Like `markdown_to_paragraphs`, but each block carries its `ParaKind`.
pub fn markdown_to_blocks(md: &str) -> Vec<(String, ParaKind)> {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

    let mut paras: Vec<(String, ParaKind)> = Vec::new();
    let mut cur = String::new();
    let mut in_code = false;
    let mut table_depth = 0usize;
    let mut image_depth = 0usize;

    fn flush(cur: &mut String, paras: &mut Vec<(String, ParaKind)>, kind: ParaKind) {
        let t = cur.split_whitespace().collect::<Vec<_>>().join(" ");
        if !t.is_empty() {
            paras.push((t, kind));
        }
        cur.clear();
    }

    let parser = Parser::new_ext(md, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH);
    for ev in parser {
        match ev {
            Event::Start(Tag::CodeBlock(_)) => {
                flush(&mut cur, &mut paras, ParaKind::Body);
                in_code = true;
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code = false;
                paras.push(("Code block skipped.".into(), ParaKind::Code));
            }
            Event::Start(Tag::Table(_)) => table_depth += 1,
            Event::End(TagEnd::Table) => table_depth = table_depth.saturating_sub(1),
            Event::Start(Tag::Image { .. }) => image_depth += 1,
            Event::End(TagEnd::Image) => image_depth = image_depth.saturating_sub(1),
            Event::Text(t) | Event::Code(t) => {
                if !in_code && table_depth == 0 && image_depth == 0 {
                    cur.push_str(&t);
                }
            }
            Event::SoftBreak | Event::HardBreak => cur.push(' '),
            Event::End(TagEnd::Heading(_)) => flush(&mut cur, &mut paras, ParaKind::Heading),
            Event::End(TagEnd::Paragraph)
            | Event::End(TagEnd::Item)
            | Event::End(TagEnd::BlockQuote) => flush(&mut cur, &mut paras, ParaKind::Body),
            _ => {}
        }
    }
    flush(&mut cur, &mut paras, ParaKind::Body);

    paras
        .into_iter()
        .map(|(p, k)| (strip_markup_symbols(&drop_urls(&p)).trim().to_string(), k))
        .filter(|(p, _)| !p.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md_blocks_carry_kinds() {
        use crate::session::ParaKind::*;
        let out = markdown_to_blocks("# Title\n\nBody one.\n\n```sh\nls\n```\n\n## Sub\n\n- item");
        assert_eq!(out, vec![
            ("Title".to_string(), Heading),
            ("Body one.".to_string(), Body),
            ("Code block skipped.".to_string(), Code),
            ("Sub".to_string(), Heading),
            ("item".to_string(), Body),
        ]);
    }

    #[test]
    fn ansi_stripped() {
        assert_eq!(strip_ansi("\x1b[1mbold\x1b[0m text"), "bold text");
    }

    #[test]
    fn overstrike_bold_and_underline() {
        assert_eq!(strip_overstrike("N\u{8}NA\u{8}AM\u{8}ME\u{8}E"), "NAME");
        assert_eq!(strip_overstrike("_\u{8}h_\u{8}i"), "hi");
        assert_eq!(strip_overstrike("plain"), "plain");
    }

    #[test]
    fn urls_dropped() {
        assert_eq!(drop_urls("see https://x.com/a?b=c for more"), "see  for more");
    }

    #[test]
    fn emoji_and_markup_stripped() {
        assert_eq!(strip_markup_symbols("hi 🚀 *there* #tag"), "hi  there tag");
    }

    #[test]
    fn formfeed_becomes_paragraph_break() {
        assert!(clean_plain("page one\u{c}page two").contains("\n\n"));
    }

    #[test]
    fn md_headings_and_paras_split() {
        let out = markdown_to_paragraphs("# Title\n\nFirst para.\n\nSecond para.");
        assert_eq!(out, vec!["Title", "First para.", "Second para."]);
    }

    #[test]
    fn md_code_block_replaced() {
        let out = markdown_to_paragraphs("Before.\n\n```rust\nfn x() {}\n```\n\nAfter.");
        assert_eq!(out, vec!["Before.", "Code block skipped.", "After."]);
    }

    #[test]
    fn md_link_text_kept_target_dropped() {
        let out = markdown_to_paragraphs("See [the docs](https://example.com/x) now.");
        assert_eq!(out, vec!["See the docs now."]);
    }

    #[test]
    fn md_table_and_image_skipped() {
        let out = markdown_to_paragraphs(
            "Intro.\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n![alt text](x.png)\n\nOutro.",
        );
        assert_eq!(out, vec!["Intro.", "Outro."]);
    }

    #[test]
    fn md_list_items_are_paragraphs() {
        let out = markdown_to_paragraphs("- one thing\n- two thing");
        assert_eq!(out, vec!["one thing", "two thing"]);
    }

    #[test]
    fn md_inline_code_read_literally() {
        let out = markdown_to_paragraphs("Run `make install` twice.");
        assert_eq!(out, vec!["Run make install twice."]);
    }
}
