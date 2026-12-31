use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub threshold_chars: usize,
    pub piper_voice: String,
    pub kokoro_voice: String,
    pub default_speed: f64,
    pub max_sessions: usize,
    /// Days after which an untouched item leaves Continue; 0 is never.
    pub continue_days: u64,
    /// Decibels added to the standard speech level: above 0 is louder.
    pub speech_gain_db: f64,
    /// rsync destination for `ear-cli ship` (e.g. "vultr:/var/www/ear-shelf")
    pub ship_remote: String,
    /// public base URL the shipped shelf is served from
    pub ship_url: String,
    /// "user:password" for the feed's basic auth; embedded into episode URLs
    /// so podcast apps can stream them (the feed itself is behind the same
    /// auth, so the credentials never travel in the clear beyond it)
    pub ship_auth: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            threshold_chars: 1500,
            piper_voice: "en_GB-alan-medium".into(),
            kokoro_voice: "bm_lewis".into(),
            default_speed: 1.0,
            max_sessions: 20,
            continue_days: 7,
            speech_gain_db: 0.0,
            ship_remote: String::new(),
            ship_url: String::new(),
            ship_auth: String::new(),
        }
    }
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir().expect("no XDG data dir").join("ear")
}

pub fn config_path() -> PathBuf {
    dirs::config_dir().expect("no XDG config dir").join("ear/config.toml")
}

pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("ear")
}

pub fn load_from(path: &Path) -> Result<Config> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

pub fn load() -> Config {
    let p = config_path();
    if p.exists() {
        match load_from(&p) {
            Ok(c) => return c,
            Err(e) => eprintln!("ear: bad config ({e}); using defaults"),
        }
    }
    Config::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_spec() {
        let c = Config::default();
        assert_eq!(c.threshold_chars, 1500);
        assert_eq!(c.piper_voice, "en_GB-alan-medium");
        assert_eq!(c.kokoro_voice, "bm_lewis");
        assert_eq!(c.max_sessions, 20);
        assert_eq!(c.continue_days, 7);
        assert_eq!(c.speech_gain_db, 0.0);
    }

    #[test]
    fn partial_toml_keeps_defaults() {
        let c: Config = toml::from_str("threshold_chars = 900\ncontinue_days = 0\nspeech_gain_db = -2").unwrap();
        assert_eq!(c.threshold_chars, 900);
        assert_eq!((c.continue_days, c.speech_gain_db), (0, -2.0));
        assert_eq!(c.kokoro_voice, "bm_lewis");
    }

    #[test]
    fn load_from_missing_file_errors() {
        assert!(load_from(Path::new("/nonexistent/ear.toml")).is_err());
    }
}
