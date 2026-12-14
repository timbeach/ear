use crate::session::ParaKind;
use crate::{chunk, clean};
use anyhow::{bail, Context, Result};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Stdin,
    Sel,
    Clip,
    File(PathBuf),
    Url(String),
}

#[derive(Debug, Clone)]
pub struct Ingested {
    pub title: String,
    pub source_desc: String,
    pub paragraphs: Vec<String>,
    /// Same length as `paragraphs`.
    pub kinds: Vec<ParaKind>,
}

pub fn classify(arg: &str) -> Source {
    if arg == "-" {
        Source::Stdin
    } else if arg.starts_with("http://") || arg.starts_with("https://") {
        Source::Url(arg.to_string())
    } else {
        Source::File(PathBuf::from(arg))
    }
}

/// Collapse a repeated leading phrase: "A B A B C" -> "A B C".
/// pdftotext front matter often repeats the book title.
pub fn dedupe_leading_phrase(title: &str) -> String {
    let words: Vec<&str> = title.split_whitespace().collect();
    let n = words.len();
    let mut start = 0usize;
    let mut k = n / 2;
    while k >= 1 {
        if start + 2 * k <= n && words[start..start + k] == words[start + k..start + 2 * k] {
            start += k; // drop one copy; keep same k to catch triples
        } else {
            k -= 1;
        }
    }
    words[start..].join(" ")
}

pub fn title_from_text(paras: &[String]) -> String {
    paras
        .first()
        .map(|p| {
            let first12 = p.split_whitespace().take(12).collect::<Vec<_>>().join(" ");
            dedupe_leading_phrase(&first12)
                .split_whitespace()
                .take(6)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "untitled".into())
}

/// plain text (stdin, selection, clipboard, .txt, pdftotext output)
pub fn ingest_text_plain(raw: &str, source_desc: &str) -> Ingested {
    let cleaned = clean::clean_plain(raw);
    let paras = chunk::normalize(chunk::paragraphs_from_plain(&cleaned), true);
    let kinds = vec![ParaKind::Body; paras.len()];
    Ingested {
        title: title_from_text(&paras),
        source_desc: source_desc.into(),
        paragraphs: paras,
        kinds,
    }
}

fn ingest_markdown(md: &str, title: String, source_desc: &str) -> Ingested {
    let (paras, kinds): (Vec<String>, Vec<ParaKind>) =
        chunk::normalize_blocks(clean::markdown_to_blocks(md)).into_iter().unzip();
    Ingested { title, source_desc: source_desc.into(), paragraphs: paras, kinds }
}

fn from_pdf(p: &Path) -> Result<String> {
    let out = Command::new("pdftotext")
        .arg("-layout")
        .arg(p)
        .arg("-")
        .output()
        .context("pdftotext not found — install poppler: sudo pacman -S poppler")?;
    if !out.status.success() {
        bail!("pdftotext failed on {}: {}", p.display(), String::from_utf8_lossy(&out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Reader-mode extraction with a sanity floor: JS-rendered SPAs and redirect
/// stubs "succeed" with a few useless words — surface that as an error
/// instead of speaking junk.
pub fn extract_readable(body: String, u: &str) -> Result<(String, String)> {
    let parsed = url::Url::parse(u).context("parsing URL")?;
    let mut cursor = std::io::Cursor::new(body);
    let product = readability::extractor::extract(&mut cursor, &parsed)
        .map_err(|e| anyhow::anyhow!("readability extraction failed: {e:?}"))?;
    if product.text.chars().count() < 200 {
        bail!(
            "page has almost no readable text ({} chars) — probably JS-rendered or a redirect page; ear can only read static HTML",
            product.text.chars().count()
        );
    }
    Ok((product.title, product.text))
}

fn from_url(u: &str) -> Result<(String, String)> {
    let body = ureq::get(u)
        .call()
        .with_context(|| format!("fetching {u}"))?
        .into_string()
        .context("reading response body")?;
    extract_readable(body, u)
}

fn read_x11(primary: bool) -> Result<String> {
    use x11_clipboard::Clipboard;
    let cb = Clipboard::new().map_err(|e| anyhow::anyhow!("X11 clipboard: {e:?}"))?;
    let atom = if primary { cb.getter.atoms.primary } else { cb.getter.atoms.clipboard };
    let val = cb
        .load(atom, cb.getter.atoms.utf8_string, cb.getter.atoms.property,
              std::time::Duration::from_secs(2))
        .map_err(|e| anyhow::anyhow!("reading X11 selection: {e:?}"))?;
    Ok(String::from_utf8_lossy(&val).into_owned())
}

/// The clipboard's text, as the `clip` command reads it. Can take up to two
/// seconds when the clipboard's owner is slow to answer.
pub fn clipboard_text() -> Result<String> {
    read_x11(false)
}

pub fn ingest(src: &Source) -> Result<Ingested> {
    match src {
        Source::Stdin => {
            let mut raw = String::new();
            std::io::stdin().read_to_string(&mut raw).context("reading stdin")?;
            Ok(ingest_text_plain(&raw, "stdin"))
        }
        Source::Sel => Ok(ingest_text_plain(&read_x11(true)?, "selection")),
        Source::Clip => Ok(ingest_text_plain(&read_x11(false)?, "clipboard")),
        Source::File(p) => {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file").to_string();
            let desc = p.display().to_string();
            match ext.as_str() {
                "pdf" => Ok(ingest_text_plain(&from_pdf(p)?, &desc)),
                "md" | "markdown" => {
                    let md = std::fs::read_to_string(p)
                        .with_context(|| format!("reading {}", p.display()))?;
                    Ok(ingest_markdown(&md, stem, &desc))
                }
                _ => {
                    let raw = std::fs::read_to_string(p)
                        .with_context(|| format!("reading {}", p.display()))?;
                    let mut ing = ingest_text_plain(&raw, &desc);
                    ing.title = stem;
                    Ok(ing)
                }
            }
        }
        Source::Url(u) => {
            let (title, text) = from_url(u)?;
            let mut ing = ingest_text_plain(&text, u);
            if !title.trim().is_empty() {
                ing.title = title;
            }
            Ok(ing)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn classify_routes() {
        assert_eq!(classify("-"), Source::Stdin);
        assert_eq!(classify("https://x.com/a"), Source::Url("https://x.com/a".into()));
        assert_eq!(classify("notes.md"), Source::File(PathBuf::from("notes.md")));
    }

    #[test]
    fn title_from_first_words() {
        let paras = vec!["one two three four five six seven".to_string()];
        assert_eq!(title_from_text(&paras), "one two three four five six");
        assert_eq!(title_from_text(&[]), "untitled");
    }

    #[test]
    fn dedupe_collapses_repeated_leading_phrase() {
        assert_eq!(
            dedupe_leading_phrase("Cryptography Engineering Cryptography Engineering Design Principles"),
            "Cryptography Engineering Design Principles"
        );
        assert_eq!(dedupe_leading_phrase("A A A B"), "A B");
        assert_eq!(dedupe_leading_phrase("no repeats here"), "no repeats here");
        assert_eq!(dedupe_leading_phrase(""), "");
    }

    #[test]
    fn title_from_text_dedupes() {
        let paras = vec![
            "Cryptography Engineering Cryptography Engineering Design Principles and Practical Applications by Ferguson".to_string(),
        ];
        assert_eq!(title_from_text(&paras), "Cryptography Engineering Design Principles and Practical");
    }

    #[test]
    fn plain_ingest_cleans_and_chunks() {
        let ing = ingest_text_plain("hello \x1b[1mworld\x1b[0m https://x.com y\n\nsecond bit here", "t");
        assert!(ing.paragraphs.iter().all(|p| !p.contains("http")));
        assert!(!ing.paragraphs.is_empty());
    }

    #[test]
    fn md_file_ingest_uses_stem_title() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("my-notes.md");
        let mut f = std::fs::File::create(&p).unwrap();
        writeln!(f, "# Heading\n\nBody paragraph that is long enough to stand alone.").unwrap();
        let ing = ingest(&Source::File(p)).unwrap();
        assert_eq!(ing.title, "my-notes");
        assert_eq!(ing.paragraphs[0], "Heading");
        assert_eq!(ing.kinds.len(), ing.paragraphs.len());
        assert_eq!(ing.kinds[0], crate::session::ParaKind::Heading);
    }

    #[test]
    fn plain_text_kinds_are_all_body() {
        let ing = ingest_text_plain("one two three four five six seven eight nine ten eleven twelve thirteen", "t");
        assert_eq!(ing.kinds.len(), ing.paragraphs.len());
        assert!(ing.kinds.iter().all(|k| *k == ParaKind::Body));
    }

    #[test]
    fn extract_readable_rejects_redirect_stubs() {
        let html = "<html><head><title>t</title></head><body><p>Redirecting to the app…</p></body></html>";
        let err = extract_readable(html.into(), "https://example.com/a/x/").unwrap_err();
        assert!(err.to_string().contains("readable text"));
    }

    #[test]
    fn extract_readable_accepts_real_articles() {
        let para = "This paragraph carries enough genuine article prose to convince the sanity floor that a human being wrote a real page worth listening to with human ears. ".repeat(3);
        let html = format!(
            "<html><head><title>Real</title></head><body><article>{}</article></body></html>",
            (0..3).map(|_| format!("<p>{para}</p>")).collect::<String>()
        );
        let (_, text) = extract_readable(html, "https://example.com/post").unwrap();
        assert!(text.chars().count() > 200);
    }

    #[test]
    fn missing_file_errors() {
        assert!(ingest(&Source::File(PathBuf::from("/no/such/file.txt"))).is_err());
    }
}
