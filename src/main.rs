use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use ear::engine::Tier;
use ear::ingest::{self, Source};
use ear::mpv::Mpv;
use ear::play::{self, SpeakOpts};
use ear::{config, continued, doctor, shelf, ship, status};
use std::io::IsTerminal;
use std::path::Path;

#[derive(Parser)]
#[command(
    name = "ear-cli",
    version,
    about = "many text sources, one output bus: your ears",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    /// Files (.md .txt .pdf), URLs, or - for stdin
    inputs: Vec<String>,
    /// Force the fast engine (piper)
    #[arg(long, global = true)]
    fast: bool,
    /// Force the rich engine (kokoro)
    #[arg(long, global = true)]
    rich: bool,
    /// Engine by name: piper | kokoro
    #[arg(long, global = true)]
    engine: Option<String>,
    /// Voice override for the chosen engine
    #[arg(long, global = true)]
    voice: Option<String>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Speak the X11 primary selection
    Sel,
    /// Speak the clipboard
    Clip,
    /// Play/pause
    Toggle,
    /// Skip to next paragraph
    Next,
    /// Skip to previous paragraph
    Prev,
    /// Set playback speed (e.g. 1.4)
    Speed { rate: f64 },
    /// Stop and save a resume point
    Stop,
    /// Resume the last long-form item
    Resume,
    /// Show playback status
    Status {
        #[arg(long)]
        short: bool,
    },
    /// Render inputs to the listen-later shelf (background)
    Add { inputs: Vec<String> },
    /// List shelf items and resume points
    Ls,
    /// Play shelf item N
    Play { n: usize },
    /// Remove shelf item N (deletes its audio + sidecar)
    Rm { n: usize },
    /// Publish the shelf as a private podcast feed (rsync + RSS)
    Ship,
    /// List or fetch shelf items from another machine over ssh
    Pull {
        /// ssh host (as in ~/.ssh/config)
        host: String,
        /// item numbers from the listing; none = just list
        items: Vec<usize>,
    },
    /// Open the ear-desk GUI
    Desk,
    /// Build kokoro venv, fetch models and piper voice
    Setup,
    /// Check external dependencies
    Doctor,
    #[command(hide = true)]
    RenderShelf { id: String, slug: String },
}

fn force_tier(cli: &Cli) -> Result<Option<Tier>> {
    match (&cli.engine, cli.fast, cli.rich) {
        (Some(e), _, _) => match e.as_str() {
            "piper" => Ok(Some(Tier::Fast)),
            "kokoro" => Ok(Some(Tier::Rich)),
            other => bail!("unknown engine '{other}' (piper | kokoro)"),
        },
        (None, true, false) => Ok(Some(Tier::Fast)),
        (None, false, true) => Ok(Some(Tier::Rich)),
        (None, true, true) => bail!("--fast and --rich are mutually exclusive"),
        (None, false, false) => Ok(None),
    }
}

fn ingest_all(srcs: &[Source]) -> Result<Vec<ingest::Ingested>> {
    let mut ings = Vec::new();
    let mut failures = 0;
    for s in srcs {
        match ingest::ingest(s) {
            Ok(i) => ings.push(i),
            Err(e) => {
                eprintln!("ear-cli: skipping {s:?}: {e:#}");
                failures += 1;
            }
        }
    }
    if ings.is_empty() && failures > 0 {
        bail!("all {failures} input(s) failed");
    }
    Ok(ings)
}

/// The line to print at startup when this binary was built with the engine's
/// `forbid-real-player` feature (a test build), which cannot reach a player.
fn test_build_warning() -> Option<&'static str> {
    ear::mpv::BUILT_TO_FORBID_REAL_PLAYER.then_some(
        "ear-cli: this build was made for tests and cannot reach a player. Rebuild with: cargo build --release --workspace",
    )
}

/// Lets places nobody touched for `continue_days` go, before they are listed
/// or resumed. That it could not be done is no reason not to go on.
fn expire(base: &Path, cfg: &config::Config) {
    if let Err(e) = continued::expire(base, cfg.continue_days) {
        eprintln!("ear-cli: could not expire old places: {e:#}");
    }
}

fn main() -> Result<()> {
    if let Some(w) = test_build_warning() {
        eprintln!("{w}");
    }
    let cli = Cli::parse();
    let cfg = config::load();
    let base = config::data_dir();
    let opts = SpeakOpts { force: force_tier(&cli)?, voice: cli.voice.clone() };

    match cli.cmd {
        Some(Cmd::Sel) => play::speak(&base, vec![ingest::ingest(&Source::Sel)?], &opts, &cfg),
        Some(Cmd::Clip) => play::speak(&base, vec![ingest::ingest(&Source::Clip)?], &opts, &cfg),
        Some(Cmd::Toggle) => play::toggle(&base),
        Some(Cmd::Next) => Mpv::connect()?.next(),
        Some(Cmd::Prev) => Mpv::connect()?.prev(),
        Some(Cmd::Speed { rate }) => Mpv::connect()?.set_speed(rate),
        Some(Cmd::Stop) => play::stop(&base),
        Some(Cmd::Resume) => {
            expire(&base, &cfg);
            play::resume(&base, &cfg)
        }
        Some(Cmd::Status { short }) => {
            println!("{}", status::status(&base, short));
            Ok(())
        }
        Some(Cmd::Add { inputs }) => {
            if inputs.is_empty() {
                bail!("ear-cli add needs at least one file or URL");
            }
            let srcs: Vec<Source> = inputs.iter().map(|s| ingest::classify(s)).collect();
            shelf::add(&base, ingest_all(&srcs)?, &cfg)
        }
        Some(Cmd::Ls) => {
            expire(&base, &cfg);
            print!("{}", shelf::ls(&base));
            Ok(())
        }
        Some(Cmd::Play { n }) => shelf::play(&base, n),
        Some(Cmd::Rm { n }) => {
            let title = shelf::rm(&base, n)?;
            println!("removed: {title}");
            Ok(())
        }
        Some(Cmd::Ship) => ship::ship(&base, &cfg),
        Some(Cmd::Pull { host, items }) => shelf::pull(&base, &host, &items),
        Some(Cmd::Desk) => {
            // sibling binary first (same install dir), PATH as fallback;
            // setsid so the desk survives this terminal closing
            let exe = std::env::current_exe()
                .ok()
                .map(|me| me.with_file_name("ear"))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| "ear".into());
            std::process::Command::new("setsid")
                .arg("-f")
                .arg(exe)
                .spawn()
                .map(|_| ())
                .map_err(|e| anyhow::anyhow!("launching ear-desk: {e}"))
        }
        Some(Cmd::Setup) => doctor::setup(&cfg),
        Some(Cmd::Doctor) => {
            if doctor::doctor(&cfg) {
                Ok(())
            } else {
                std::process::exit(1)
            }
        }
        Some(Cmd::RenderShelf { id, slug }) => shelf::render_shelf(&base, &id, &slug, &cfg),
        None => {
            let mut srcs: Vec<Source> = cli.inputs.iter().map(|s| ingest::classify(s)).collect();
            if srcs.is_empty() {
                if std::io::stdin().is_terminal() {
                    bail!("nothing to speak: pass files or URLs, pipe text in, or use: ear-cli sel");
                }
                srcs.push(Source::Stdin);
            }
            play::speak(&base, ingest_all(&srcs)?, &opts, &cfg)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The CLI's tests link the engine with the `forbid-real-player`
    /// feature (a dev-dependency turns it on), so it already refuses the
    /// real player. Every test here calls this as well, which keeps it safe
    /// even in a build where the feature is somehow off.
    fn no_real_player() {
        ear::mpv::forbid_real_player();
    }

    #[test]
    fn after_no_real_player_the_engine_cannot_reach_the_player() {
        no_real_player();
        let e = ear::mpv::Mpv::connect().err().expect("connect must refuse");
        assert!(e.to_string().contains("tests never touch the real player"), "{e}");
        assert!(ear::mpv::Mpv::connect_or_spawn().is_err());
    }

    #[test]
    fn the_test_build_refuses_the_real_player_by_itself() {
        // No forbid_real_player() here on purpose: the test build alone refuses.
        assert!(ear::mpv::BUILT_TO_FORBID_REAL_PLAYER, "this test build lacks the forbid-real-player feature");
        let e = ear::mpv::Mpv::connect().err().expect("connect must refuse");
        assert!(e.to_string().contains("tests never touch the real player"), "{e}");
        assert!(ear::mpv::Mpv::connect_or_spawn().is_err());
    }

    #[test]
    fn a_test_build_says_so_at_startup() {
        no_real_player();
        assert_eq!(
            test_build_warning(),
            Some("ear-cli: this build was made for tests and cannot reach a player. Rebuild with: cargo build --release --workspace")
        );
    }

    #[test]
    fn positional_inputs_parse() {
        no_real_player();
        let c = Cli::parse_from(["ear-cli", "a.md", "https://x.com", "--fast"]);
        assert_eq!(c.inputs, vec!["a.md", "https://x.com"]);
        assert!(c.fast);
        assert!(c.cmd.is_none());
    }

    #[test]
    fn subcommands_win_over_positionals() {
        no_real_player();
        let c = Cli::parse_from(["ear-cli", "toggle"]);
        assert!(matches!(c.cmd, Some(Cmd::Toggle)));
        assert!(c.inputs.is_empty());
    }

    #[test]
    fn speed_takes_rate() {
        no_real_player();
        let c = Cli::parse_from(["ear-cli", "speed", "1.4"]);
        assert!(matches!(c.cmd, Some(Cmd::Speed { rate }) if (rate - 1.4).abs() < 1e-9));
    }

    #[test]
    fn tier_forcing() {
        no_real_player();
        let c = Cli::parse_from(["ear-cli", "x.md", "--rich"]);
        assert_eq!(force_tier(&c).unwrap(), Some(Tier::Rich));
        let c = Cli::parse_from(["ear-cli", "x.md", "--engine", "piper"]);
        assert_eq!(force_tier(&c).unwrap(), Some(Tier::Fast));
    }
}
