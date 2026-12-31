// Tests never touch a real player: `connect` and `connect_or_spawn` refuse in every test build
// (the `forbid-real-player` feature, on through dev-dependencies). A test in another crate also
// calls `forbid_real_player()` first. To test player commands, use `Mpv::at` with a fake socket.
use crate::config;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Set once by `forbid_real_player` and never cleared.
static REAL_PLAYER_FORBIDDEN: AtomicBool = AtomicBool::new(false);

/// Whether this build of the engine was compiled to refuse the real player.
/// Every test build in the workspace turns the `forbid-real-player` feature
/// on through its dev-dependencies; a normal build never has it.
pub const BUILT_TO_FORBID_REAL_PLAYER: bool = cfg!(feature = "forbid-real-player");

/// From now on, for the rest of this process, nothing may reach the owner's
/// real player: `Mpv::connect` and `Mpv::connect_or_spawn` refuse, and no
/// command is sent to the real socket. Test builds already refuse through the
/// `forbid-real-player` feature; tests outside this crate call this as well,
/// so they stay safe even in a build where the feature is somehow off. There
/// is no way to undo it.
pub fn forbid_real_player() {
    REAL_PLAYER_FORBIDDEN.store(true, Ordering::SeqCst);
}

/// Whether the real player is off limits: in this crate's own tests, in any
/// build with the `forbid-real-player` feature (every test build in the
/// workspace), and anywhere once `forbid_real_player` has been called. In a
/// normal build only the last applies.
///
/// ```
/// // Doc tests build with the feature, so nothing here can reach the player.
/// assert!(ear::mpv::BUILT_TO_FORBID_REAL_PLAYER);
/// assert!(ear::mpv::real_player_forbidden());
/// assert!(ear::mpv::Mpv::connect().is_err());
/// ```
pub fn real_player_forbidden() -> bool {
    cfg!(test) || BUILT_TO_FORBID_REAL_PLAYER || REAL_PLAYER_FORBIDDEN.load(Ordering::SeqCst)
}

const FORBIDDEN: &str = "the real player is off limits here: tests never touch the real player";

/// Every path the owner's real socket may live at: where this process would
/// look, and where a process with `XDG_RUNTIME_DIR` set or unset would look.
fn real_socket_candidates() -> Vec<PathBuf> {
    let mut v = vec![Mpv::socket_path()];
    if let Ok(uid) = std::fs::metadata("/proc/self").map(|m| m.uid()) {
        v.push(PathBuf::from(format!("/run/user/{uid}/ear/mpv.sock")));
    }
    v.push(std::env::temp_dir().join("ear/mpv.sock"));
    v.dedup();
    v
}

/// Whether `p` names the same socket as `real`: the same file when both
/// exist (canonical paths, then device and inode); otherwise the same path
/// once `.` and `..` are taken out and the part that exists is resolved, so a
/// spelling through a folder that does not exist yet is caught too.
fn same_socket(p: &Path, real: &Path) -> bool {
    if let (Ok(a), Ok(b)) = (p.canonicalize(), real.canonicalize()) {
        return a == b;
    }
    if let (Ok(pm), Ok(rm)) = (std::fs::metadata(p), std::fs::metadata(real)) {
        return pm.dev() == rm.dev() && pm.ino() == rm.ino();
    }
    p == real || resolved(p) == resolved(real)
}

/// `p` made absolute with `.` and `..` taken out by spelling, then with its
/// longest existing ancestor replaced by that ancestor's canonical path.
/// Touches nothing on disk.
fn resolved(p: &Path) -> PathBuf {
    use std::path::Component;
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    let mut clean = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other),
        }
    }
    let mut rest = Vec::new();
    let mut head = clean.as_path();
    loop {
        if let Ok(canon) = head.canonicalize() {
            return rest.iter().rev().fold(canon, |acc, part| acc.join(part));
        }
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                head = parent;
            }
            _ => return clean,
        }
    }
}

/// Whether `p` is (or would be) the owner's real player socket.
fn is_real_socket(p: &Path) -> bool {
    real_socket_candidates().iter().any(|real| same_socket(p, real))
}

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

    /// `connect_or_spawn` on a socket of the caller's choosing. Refuses the
    /// real socket while the real player is forbidden.
    pub fn connect_or_spawn_at(p: PathBuf) -> Result<Mpv> {
        if real_player_forbidden() && is_real_socket(&p) {
            bail!(FORBIDDEN);
        }
        // The player outlives us: dropping the handle does not stop it.
        connect_or_spawn_with(p, &|p| Self::spawn_at(p).map(|(mpv, _child)| mpv))
    }

    /// Start a new mpv listening at `p` and return it with its process, so a
    /// test can stop the player it started. If the socket never appears, the
    /// process is killed before the error returns. Refuses the real socket
    /// while the real player is forbidden.
    pub fn spawn_at(p: PathBuf) -> Result<(Mpv, Child)> {
        if real_player_forbidden() && is_real_socket(&p) {
            bail!(FORBIDDEN);
        }
        let _ = std::fs::remove_file(&p); // stale socket from a dead mpv
        std::fs::create_dir_all(p.parent().unwrap()).context("creating runtime dir")?;
        let mut child = Command::new("mpv")
            .arg("--idle=yes")
            .arg("--no-video")
            .arg("--no-terminal")
            .arg(format!("--input-ipc-server={}", p.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("mpv not found, install: sudo pacman -S mpv")?;
        for _ in 0..50 {
            if UnixStream::connect(&p).is_ok() {
                return Ok((Mpv { sock_path: p }, child));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
        bail!("mpv started but its IPC socket never appeared at {}", p.display());
    }

    /// Whether a player listens on this socket now.
    pub fn is_up(&self) -> bool {
        !(real_player_forbidden() && is_real_socket(&self.sock_path)) && UnixStream::connect(&self.sock_path).is_ok()
    }

    pub fn cmd(&self, args: Vec<Value>) -> Result<Value> {
        // A handle made with `Mpv::at` on the real socket path is refused
        // too, so nothing a test does can send the real player a command.
        if real_player_forbidden() && is_real_socket(&self.sock_path) {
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
            // else: async event line, skip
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

/// How long a start waits for another start of the same player to finish:
/// longer than `spawn_at` waits for its socket.
const SPAWN_LOCK_WAIT: Duration = Duration::from_secs(8);

/// Connects to the player at `p`, or starts one there with `spawn`. The
/// check and the start happen under a file lock next to the socket
/// (`<socket>.spawn.lock`), so two cold starts at once (two processes, or
/// two threads) start one player between them: a second start that checked
/// before the first player listened would otherwise remove its socket and
/// start another, leaving the first playing with nothing able to stop it.
/// The lock is held only while starting, never while playing, and the wait
/// for it is bounded; if it cannot be had, the start goes ahead without it.
fn connect_or_spawn_with(p: PathBuf, spawn: &dyn Fn(PathBuf) -> Result<Mpv>) -> Result<Mpv> {
    if UnixStream::connect(&p).is_ok() {
        return Ok(Mpv { sock_path: p });
    }
    let _held = lock_spawn(&p);
    // Another start may have finished while this one waited.
    if UnixStream::connect(&p).is_ok() {
        return Ok(Mpv { sock_path: p });
    }
    spawn(p)
}

/// Takes the lock that keeps two starts of the player at `sock` apart; it
/// is let go when the returned file is dropped (or the process ends).
/// `None` if it could not be created or was not had within the wait.
fn lock_spawn(sock: &Path) -> Option<std::fs::File> {
    let mut name = sock.as_os_str().to_owned();
    name.push(".spawn.lock");
    let path = PathBuf::from(name);
    std::fs::create_dir_all(path.parent()?).ok()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .ok()?;
    let started = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(std::fs::TryLockError::WouldBlock) if started.elapsed() < SPAWN_LOCK_WAIT => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    #[test]
    fn two_cold_starts_at_once_start_one_player() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::{Arc, Barrier, Mutex};
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let spawned = Arc::new(AtomicUsize::new(0));
        let players: Arc<Mutex<Vec<UnixListener>>> = Arc::default();
        let gate = Arc::new(Barrier::new(2));
        let starts: Vec<_> = (0..2)
            .map(|_| {
                let (sock, spawned, players, gate) =
                    (sock.clone(), spawned.clone(), players.clone(), gate.clone());
                std::thread::spawn(move || {
                    gate.wait();
                    // A player that takes a while to start listening, as mpv does.
                    let spawn = |p: PathBuf| {
                        spawned.fetch_add(1, Ordering::SeqCst);
                        let _ = std::fs::remove_file(&p);
                        std::thread::sleep(Duration::from_millis(200));
                        players.lock().unwrap().push(UnixListener::bind(&p)?);
                        Ok(Mpv::at(p))
                    };
                    connect_or_spawn_with(sock, &spawn).is_ok()
                })
            })
            .collect();
        for s in starts {
            assert!(s.join().unwrap());
        }
        assert_eq!(spawned.load(Ordering::SeqCst), 1, "the second start used the first one's player");
    }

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

    #[test]
    fn another_spelling_of_the_real_socket_is_still_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("ear/mpv.sock");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        // Before the socket exists: same spelling, or the same name in the same folder.
        assert!(same_socket(&real, &real));
        assert!(same_socket(&dir.path().join("ear/../ear/mpv.sock"), &real));
        assert!(!same_socket(&dir.path().join("ear/other.sock"), &real));
        // Once it exists: the same file under any name, a symlink included.
        let _rx = fake_mpv(&real);
        let link = dir.path().join("link.sock");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(same_socket(&link, &real));
        assert!(same_socket(&dir.path().join("ear/./mpv.sock"), &real));
        let other = dir.path().join("other.sock");
        let _rx2 = fake_mpv(&other);
        assert!(!same_socket(&other, &real));
    }

    #[test]
    fn the_real_socket_is_known_whether_or_not_xdg_runtime_dir_is_set() {
        let c = real_socket_candidates();
        assert!(c.contains(&Mpv::socket_path()));
        assert!(c.contains(&std::env::temp_dir().join("ear/mpv.sock")));
        assert!(c.iter().any(|p| p.starts_with("/run/user/")));
        let e = Mpv::at(std::env::temp_dir().join("ear/mpv.sock")).stop().err().unwrap();
        assert!(e.to_string().contains("tests never touch the real player"), "{e}");
        assert!(Mpv::spawn_at(Mpv::socket_path()).is_err());
    }

    #[test]
    fn a_path_through_a_missing_folder_to_the_real_socket_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("ear/mpv.sock");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        let sneaky = dir.path().join("ear/x/../mpv.sock");
        assert!(same_socket(&sneaky, &real), "before the real socket exists");
        let _rx = fake_mpv(&real);
        assert!(same_socket(&sneaky, &real), "once the real socket exists");
        assert!(!same_socket(&dir.path().join("ear/x/../other.sock"), &real));
        assert!(!dir.path().join("ear/x").exists(), "no folder created");

        // The same spelling under the real socket's own folder. Checked first
        // without side effects, so spawn_at is only reached if it is refused.
        let folder = Mpv::socket_path().parent().unwrap().to_path_buf();
        let missing = folder.join("no-such-folder-from-a-test");
        assert!(!missing.exists());
        let sneaky = missing.join("../mpv.sock");
        assert!(is_real_socket(&sneaky));
        let e = Mpv::spawn_at(sneaky.clone()).err().expect("refused");
        assert!(e.to_string().contains("tests never touch the real player"), "{e}");
        assert!(Mpv::connect_or_spawn_at(sneaky.clone()).is_err());
        assert!(Mpv::at(sneaky).stop().is_err());
        assert!(!missing.exists(), "no folder created");
    }
}
