use crate::config::Config;
use crate::shelf;
use anyhow::{bail, Context, Result};
use std::path::Path;
use std::process::Command;

pub struct FeedItem {
    pub slug: String,
    pub title: String,
    pub bytes: u64,
    pub duration_secs: f64,
    pub pub_epoch: u64,
    pub description: String,
}

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn rfc2822(epoch: u64) -> String {
    Command::new("date")
        .arg("-R")
        .arg("-d")
        .arg(format!("@{epoch}"))
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn hms(secs: f64) -> String {
    let s = secs as u64;
    format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

/// Insert "user:pass@" into an https/http URL.
pub fn with_auth(url: &str, auth: &str) -> String {
    if auth.is_empty() {
        return url.to_string();
    }
    match url.split_once("://") {
        Some((scheme, rest)) => format!("{scheme}://{auth}@{rest}"),
        None => url.to_string(),
    }
}

/// Minimal valid RSS 2.0 podcast feed. `base_url` is where the oggs live
/// (no trailing slash); `enclosure_base` is the same but possibly carrying
/// basic-auth credentials so players can stream the audio.
pub fn build_feed(
    channel_title: &str,
    base_url: &str,
    enclosure_base: &str,
    items: &[FeedItem],
) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\" xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\">\n<channel>\n",
    );
    out.push_str(&format!("<title>{}</title>\n", xml_escape(channel_title)));
    out.push_str(&format!("<link>{}</link>\n", xml_escape(base_url)));
    out.push_str("<description>a private shelf, spoken — rendered by ear</description>\n");
    for it in items {
        out.push_str("<item>\n");
        out.push_str(&format!("<title>{}</title>\n", xml_escape(&it.title)));
        out.push_str(&format!("<guid isPermaLink=\"false\">ear-shelf-{}</guid>\n", xml_escape(&it.slug)));
        out.push_str(&format!(
            "<enclosure url=\"{}/{}.ogg\" length=\"{}\" type=\"audio/ogg\"/>\n",
            xml_escape(enclosure_base),
            xml_escape(&it.slug),
            it.bytes
        ));
        let date = rfc2822(it.pub_epoch);
        if !date.is_empty() {
            out.push_str(&format!("<pubDate>{date}</pubDate>\n"));
        }
        out.push_str(&format!("<itunes:duration>{}</itunes:duration>\n", hms(it.duration_secs)));
        if !it.description.is_empty() {
            out.push_str(&format!("<description>{}</description>\n", xml_escape(&it.description)));
        }
        out.push_str("</item>\n");
    }
    out.push_str("</channel>\n</rss>\n");
    out
}

/// Collect feed items from the local shelf (ogg + sidecar pairs).
pub fn collect_items(base: &Path) -> Vec<FeedItem> {
    let shelf = base.join("shelf");
    let mut items = Vec::new();
    let Ok(rd) = std::fs::read_dir(&shelf) else {
        return items;
    };
    for e in rd.filter_map(|e| e.ok()) {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("ogg") {
            continue;
        }
        let slug = p.file_stem().and_then(|s| s.to_str()).unwrap_or("?").to_string();
        let bytes = p.metadata().map(|m| m.len()).unwrap_or(0);
        let sc: Option<serde_json::Value> = std::fs::read_to_string(p.with_extension("json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        let get_str = |k: &str| {
            sc.as_ref().and_then(|v| v[k].as_str().map(String::from)).unwrap_or_default()
        };
        let description = sc
            .as_ref()
            .and_then(|v| v["paragraphs"].as_array())
            .and_then(|ps| ps.first())
            .and_then(|p0| p0["text"].as_str())
            .map(|t| t.chars().take(300).collect())
            .unwrap_or_default();
        items.push(FeedItem {
            title: if get_str("title").is_empty() { slug.clone() } else { get_str("title") },
            slug,
            bytes,
            duration_secs: sc.as_ref().and_then(|v| v["duration"].as_f64()).unwrap_or(0.0),
            pub_epoch: sc.as_ref().and_then(|v| v["created_at"].as_u64()).unwrap_or(0),
            description,
        });
    }
    items.sort_by(|a, b| b.pub_epoch.cmp(&a.pub_epoch)); // newest first
    items
}

pub fn ship(base: &Path, cfg: &Config) -> Result<()> {
    if cfg.ship_remote.is_empty() || cfg.ship_url.is_empty() {
        bail!(
            "shipping isn't configured — add to ~/.config/ear/config.toml:\n\
             ship_remote = \"host:/path/to/dir\"   # rsync destination\n\
             ship_url    = \"https://example.com/shelf\"  # public base URL"
        );
    }
    let items = collect_items(base);
    if items.is_empty() {
        bail!("shelf is empty — nothing to ship");
    }
    let url_base = cfg.ship_url.trim_end_matches('/');
    let enclosure_base = with_auth(url_base, &cfg.ship_auth);
    let feed = build_feed("ear shelf", url_base, &enclosure_base, &items);
    let shelf_dir = base.join("shelf");
    std::fs::write(shelf_dir.join("feed.xml"), feed).context("writing feed.xml")?;

    let status = Command::new("rsync")
        .arg("-az")
        .arg("--delete")
        .arg("--exclude")
        .arg("*.rendering")
        .arg("--exclude")
        .arg(".trash/")
        .arg(format!("{}/", shelf_dir.display()))
        .arg(&cfg.ship_remote)
        .status()
        .context("running rsync — is it installed and the host reachable?")?;
    if !status.success() {
        bail!("rsync to {} failed", cfg.ship_remote);
    }
    // dismissed markers may linger locally; they're excluded, not errors
    println!("shipped {} item(s)", items.len());
    println!("subscribe in your podcast app: {}/feed.xml", with_auth(url_base, &cfg.ship_auth));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_escaping() {
        assert_eq!(xml_escape("A & B <ok> \"q\""), "A &amp; B &lt;ok&gt; &quot;q&quot;");
    }

    #[test]
    fn feed_has_escaped_items_and_authed_enclosures() {
        let items = vec![FeedItem {
            slug: "a-b".into(),
            title: "Journal of Consciousness & Research".into(),
            bytes: 1234,
            duration_secs: 3725.0,
            pub_epoch: 0,
            description: "First paragraph.".into(),
        }];
        let base = "https://x.com/shelf";
        let xml = build_feed("ear shelf", base, &with_auth(base, "ear:pw"), &items);
        assert!(xml.contains("Journal of Consciousness &amp; Research"));
        assert!(xml.contains("enclosure url=\"https://ear:pw@x.com/shelf/a-b.ogg\" length=\"1234\""));
        assert!(xml.contains("<link>https://x.com/shelf</link>"));
        assert!(xml.contains("<itunes:duration>1:02:05</itunes:duration>"));
        assert!(xml.contains("<guid isPermaLink=\"false\">ear-shelf-a-b</guid>"));
    }

    #[test]
    fn with_auth_inserts_and_passes_through() {
        assert_eq!(with_auth("https://x.com/s", "u:p"), "https://u:p@x.com/s");
        assert_eq!(with_auth("https://x.com/s", ""), "https://x.com/s");
    }

    #[test]
    fn collect_items_reads_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("shelf")).unwrap();
        std::fs::write(base.join("shelf/x.ogg"), b"12345").unwrap();
        std::fs::write(
            base.join("shelf/x.json"),
            r#"{"title":"X","duration":10.0,"created_at":100,"paragraphs":[{"start":0,"end":1,"text":"Hello world."}]}"#,
        )
        .unwrap();
        let items = collect_items(base);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "X");
        assert_eq!(items[0].bytes, 5);
        assert_eq!(items[0].description, "Hello world.");
    }

    #[test]
    fn ship_unconfigured_errors_helpfully() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::default();
        let err = ship(dir.path(), &cfg).unwrap_err();
        assert!(err.to_string().contains("ship_remote"));
    }
}
