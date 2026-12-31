use crate::session::ParaKind;

pub const MIN_CHUNK_CHARS: usize = 60;
pub const MAX_CHUNK_CHARS: usize = 500;

/// Blank-line-separated paragraphs; internal whitespace collapsed.
pub fn paragraphs_from_plain(text: &str) -> Vec<String> {
    text.split("\n\n")
        .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|p| !p.is_empty())
        .collect()
}

fn sentences(p: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in p.chars() {
        cur.push(ch);
        if matches!(ch, '.' | '!' | '?') {
            let t = cur.trim().to_string();
            if !t.is_empty() {
                out.push(t);
            }
            cur.clear();
        }
    }
    let t = cur.trim().to_string();
    if !t.is_empty() {
        out.push(t);
    }
    out
}

fn hard_split(s: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for w in s.split_whitespace() {
        if !cur.is_empty() && cur.chars().count() + 1 + w.chars().count() > max {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(w);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Split an oversized paragraph on sentence boundaries (word boundaries as
/// last resort) into pieces of at most `max` chars. Port of the blog
/// pipeline's `_synth_with_fallback`. It keeps ordinary prose under Kokoro's 510
/// phonemes; `engine::synth_into_place` deals with what still goes over.
pub fn split_long(p: &str, max: usize) -> Vec<String> {
    if p.chars().count() <= max {
        return vec![p.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    let mut piece = String::new();
    for s in sentences(p) {
        for part in hard_split(&s, max) {
            if !piece.is_empty() && piece.chars().count() + 1 + part.chars().count() > max {
                out.push(std::mem::take(&mut piece));
            }
            if !piece.is_empty() {
                piece.push(' ');
            }
            piece.push_str(&part);
        }
    }
    if !piece.is_empty() {
        out.push(piece);
    }
    out
}

/// merge_tiny=true (plain-text inputs): forward-merge fragments under
/// MIN_CHUNK_CHARS. merge_tiny=false (markdown): headings stay their own
/// chunk so the pause survives. Long chunks always split.
pub fn normalize(paras: Vec<String>, merge_tiny: bool) -> Vec<String> {
    let merged: Vec<String> = if merge_tiny {
        let mut merged = Vec::new();
        let mut buf = String::new();
        for p in paras {
            if !buf.is_empty() {
                buf.push(' ');
            }
            buf.push_str(&p);
            if buf.chars().count() >= MIN_CHUNK_CHARS {
                merged.push(std::mem::take(&mut buf));
            }
        }
        if !buf.is_empty() {
            match merged.last_mut() {
                Some(last) => {
                    last.push(' ');
                    last.push_str(&buf);
                }
                None => merged.push(buf),
            }
        }
        merged
    } else {
        paras
    };
    merged
        .into_iter()
        .flat_map(|p| split_long(&p, MAX_CHUNK_CHARS))
        .collect()
}

/// Kind-carrying variant for markdown: no merging of tiny pieces, long
/// pieces split, and every piece keeps the kind of its block.
pub fn normalize_blocks(blocks: Vec<(String, ParaKind)>) -> Vec<(String, ParaKind)> {
    blocks
        .into_iter()
        .flat_map(|(p, k)| split_long(&p, MAX_CHUNK_CHARS).into_iter().map(move |s| (s, k)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_blocks_keeps_kind_across_splits() {
        use crate::session::ParaKind::*;
        let long = "A sentence that is fairly long. ".repeat(40); // > MAX_CHUNK_CHARS
        let out = normalize_blocks(vec![("H".into(), Heading), (long, Body)]);
        assert_eq!(out[0], ("H".to_string(), Heading));
        assert!(out.len() > 2);
        assert!(out[1..].iter().all(|(t, k)| *k == Body && t.chars().count() <= MAX_CHUNK_CHARS));
    }

    #[test]
    fn plain_paragraphs_split_on_blank_lines() {
        let out = paragraphs_from_plain("one\ntwo\n\nthree");
        assert_eq!(out, vec!["one two", "three"]);
    }

    #[test]
    fn short_paragraph_untouched() {
        assert_eq!(split_long("Short.", 500), vec!["Short."]);
    }

    #[test]
    fn long_paragraph_splits_on_sentences() {
        let p = format!("{} {}", "First sentence is right here.", "x".repeat(490) + ".");
        let out = split_long(&p, 500);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], "First sentence is right here.");
    }

    #[test]
    fn sentenceless_wall_hard_splits() {
        let p = (0..200).map(|_| "word").collect::<Vec<_>>().join(" ");
        let out = split_long(&p, 100);
        assert!(out.len() > 1);
        assert!(out.iter().all(|c| c.chars().count() <= 100));
    }

    #[test]
    fn tiny_fragments_merge_when_enabled() {
        let paras = vec!["a b".into(), "c d".into(), "x".repeat(70)];
        let out = normalize(paras, true);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn headings_stay_separate_without_merge() {
        let paras = vec!["Title".into(), "Body paragraph here.".into()];
        let out = normalize(paras, false);
        assert_eq!(out.len(), 2);
    }
}
