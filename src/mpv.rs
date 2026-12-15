// Tests never touch a real player: `connect` and `connect_or_spawn` refuse under test.
// A test in another crate (the desk, the CLI, tests/) calls `forbid_real_player()` first.
// To test player commands, use `Mpv::at` with a fake socket (see `tests::fake_mpv`).
use crate::config;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Set once by `forbid_real_player` and never cleared.
static REAL_PLAYER_FORBIDDEN: AtomicBool = AtomicBool::new(false);

/// From now on, for the rest of this process, nothing may reach the owner's
/// real player: `Mpv::connect` and `Mpv::connect_or_spawn` refuse, and no
/// command is sent to the real socket. Tests outside this crate (the desk,
/// the CLI, integration tests) link the engine built normally, so they call
/// this first. There is no way to undo it.
pub fn forbid_real_player() {
    REAL_PLAYER_FORBIDDEN.store(true, Ordering::SeqCst);
}

/// Whether the real player is off limits: always in this crate's own tests,
/// and anywhere once `forbid_real_player` has been called.
pub fn real_player_forbidden() -> bool {
    cfg!(test) || REAL_PLAYER_FORBIDDEN.load(Ordering::SeqCst)
}

const FORBIDDEN: &str = "the real player is off limits here: tests never touch the real player";

pub struct Mpv {
    sock_path: PathBuf,
}

impl Mpv {
    pub fn socket_path() -> PathBuf {
        config::runtime_dir().join("mpv.sock")
    }

    pub fn at(sock_path: PathBuf) -> Mpv {
        Mpv { sock_path }
    }

    /// Attach to a running mpv; error if none (used by control commands).
    pub fn connect() -> Result<Mpv> {
        if real_player_forbidden() {
            bail!(FORBIDDEN);
        }
        let p = Self::socket_path();
        UnixStream::connect(&p)
            .map_err(|_| anyhow::anyhow!("nothing playing (no mpv at {})", p.display()))?;
        Ok(Mpv { sock_path: p })
    }

    pub fn connect_or_spawn() -> Result<Mpv> {
        if real_player_forbidden() {
            bail!(FORBIDDEN);
        }
        Self::connect_or_spawn_at(Self::socket_path())
    }

    /// `connect_or_spawn` on a socket of the caller's choosing, so a test can
    /// run a player of its own. Refuses the real socket while the real player
    /// is forbidden.
    pub fn connect_or_spawn_at(p: PathBuf) -> Result<Mpv> {
        if real_player_forbidden() && p == Self::socket_path() {
            bail!(FORBIDDEN);
        }
        if UnixStream::connect(&p).is_ok() {
            return Ok(Mpv { sock_path: p });
        }
        let _ = std::fs::remove_file(&p); // stale socket from a dead mpv
        std::fs::create_dir_all(p.parent().unwrap()).context("creating runtime dir")?;
        Command::new("mpv")
            .arg("--idle=yes")
            .arg("--no-video")
            .arg("--no-terminal")
            .arg(format!("--input-ipc-server={}", p.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("mpv not found — install: sudo pacman -S mpv")?;
        for _ in 0..50 {
            if UnixStream::connect(&p).is_ok() {
                return Ok(Mpv { sock_path: p });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        bail!("mpv started but its IPC socket never appeared at {}", p.display());
    }

    pub fn cmd(&self, args: Vec<Value>) -> Result<Value> {
        // A handle made with `Mpv::at` on the real socket path is refused
        // too, so nothing a test does can send the real player a command.
        if real_player_forbidden() && self.sock_path == Self::socket_path() {
            bail!(FORBIDDEN);
        }
        let mut stream =
            UnixStream::connect(&self.sock_path).context("connecting to mpv socket")?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let req = json!({ "command": args });
        stream
            .write_all(format!("{req}\n").as_bytes())
            .context("writing mpv command")?;
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).context("reading mpv reply")?;
            if n == 0 {
                bail!("mpv closed the connection");
            }
            let v: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if let Some(err) = v.get("error") {
                if err == "success" {
                    return Ok(v.get("data").cloned().unwrap_or(Value::Null));
                }
                bail!("mpv error: {err}");
            }
            // else: async event line — skip
        }
    }

    pub fn loadfile(&self, path: &Path, mode: &str) -> Result<()> {
        self.cmd(vec![json!("loadfile"), json!(path), json!(mode)]).map(|_| ())
    }

    pub fn stop(&self) -> Result<()> {
        self.cmd(vec![json!("stop")]).map(|_| ())
    }

    pub fn toggle(&self) -> Result<()> {
        self.cmd(vec![json!("cycle"), json!("pause")]).map(|_| ())
    }

    pub fn next(&self) -> Result<()> {
        self.cmd(vec![json!("playlist-next")]).map(|_| ())
    }

    pub fn prev(&self) -> Result<()> {
        self.cmd(vec![json!("playlist-prev")]).map(|_| ())
    }

    pub fn playlist_play_index(&self, i: usize) -> Result<()> {
        self.cmd(vec![json!("playlist-play-index"), json!(i)]).map(|_| ())
    }

    pub fn set_volume(&self, v: f64) -> Result<()> {
        self.cmd(vec![json!("set_property"), json!("volume"), json!(v)]).map(|_| ())
    }

    pub fn unpause(&self) -> Result<()> {
        self.cmd(vec![json!("set_property"), json!("pause"), json!(false)]).map(|_| ())
    }

    pub fn set_speed(&self, rate: f64) -> Result<()> {
        self.cmd(vec![json!("set_property"), json!("speed"), json!(rate)]).map(|_| ())
    }

    pub fn get_prop(&self, name: &str) -> Result<Value> {
        self.cmd(vec![json!("get_property"), json!(name)])
    }

    /// Seek once the file is actually loaded (retries while mpv opens it).
    pub fn seek_absolute(&self, secs: f64) -> Result<()> {
        for _ in 0..30 {
            if self.cmd(vec![json!("seek"), json!(secs), json!("absolute")]).is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        bail!("seek to {secs}s never succeeded (file failed to load?)");
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    /// Fake mpv: accepts connections forever, records each command line,
    /// replies success.
    pub(crate) fn fake_mpv(sock: &Path) -> mpsc::Receiver<String> {
        let (tx, rx) = mpsc::channel();
        let listener = UnixListener::bind(sock).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let tx = tx.clone();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() && !line.is_empty() {
                    tx.send(line.trim().to_string()).unwrap();
                    let mut s = stream;
                    s.write_all(b"{\"error\":\"success\",\"data\":null}\n").unwrap();
                }
            }
        });
        rx
    }

    #[test]
    fn commands_serialize_correctly() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);

        mpv.toggle().unwrap();
        assert_eq!(rx.recv().unwrap(), r#"{"command":["cycle","pause"]}"#);

        mpv.loadfile(Path::new("/tmp/c.wav"), "append-play").unwrap();
        assert_eq!(
            rx.recv().unwrap(),
            r#"{"command":["loadfile","/tmp/c.wav","append-play"]}"#
        );

        mpv.set_speed(1.5).unwrap();
        assert_eq!(rx.recv().unwrap(), r#"{"command":["set_property","speed",1.5]}"#);
    }

    #[test]
    fn connect_fails_without_socket() {
        let mpv = Mpv::at(PathBuf::from("/nonexistent/mpv.sock"));
        assert!(mpv.toggle().is_err());
    }

    /// What is in the real socket's folder: each entry's name and inode, or
    /// `None` when the folder does not exist. Read only.
    fn runtime_dir_listing() -> Option<Vec<(std::ffi::OsString, u64)>> {
        use std::os::unix::fs::MetadataExt;
        let dir = Mpv::socket_path().parent()?.to_path_buf();
        let rd = std::fs::read_dir(&dir).ok()?;
        let mut v: Vec<_> = rd
            .filter_map(|e| e.ok())
            .map(|e| (e.file_name(), e.metadata().map(|m| m.ino()).unwrap_or(0)))
            .collect();
        v.sort();
        Some(v)
    }

    #[test]
    fn tests_can_never_reach_the_real_player() {
        assert!(real_player_forbidden());
        let before = runtime_dir_listing();
        let e = Mpv::connect().err().expect("connect must refuse under test");
        assert!(e.to_string().contains("tests never touch the real player"), "{e}");
        let e = Mpv::connect_or_spawn().err().expect("connect_or_spawn must refuse under test");
        assert!(e.to_string().contains("tests never touch the real player"), "{e}");
        let e = Mpv::connect_or_spawn_at(Mpv::socket_path()).err().expect("the real socket is refused");
        assert!(e.to_string().contains("tests never touch the real player"), "{e}");
        // Even a handle made by hand on the real path sends nothing.
        let e = Mpv::at(Mpv::socket_path()).get_prop("mpv-version").err().expect("no command reaches it");
        assert!(e.to_string().contains("tests never touch the real player"), "{e}");
        assert_eq!(runtime_dir_listing(), before, "nothing created, removed or replaced");
    }

    #[test]
    fn forbidding_the_real_player_sticks() {
        forbid_real_player();
        forbid_real_player();
        assert!(real_player_forbidden());
        assert!(Mpv::connect().is_err());
    }

    #[test]
    fn a_fake_socket_still_works_under_test() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        Mpv::at(sock).stop().unwrap();
        assert_eq!(rx.recv().unwrap(), r#"{"command":["stop"]}"#);
    }
}
