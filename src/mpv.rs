use crate::config;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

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
        let p = Self::socket_path();
        UnixStream::connect(&p)
            .map_err(|_| anyhow::anyhow!("nothing playing (no mpv at {})", p.display()))?;
        Ok(Mpv { sock_path: p })
    }

    pub fn connect_or_spawn() -> Result<Mpv> {
        let p = Self::socket_path();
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
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    /// Fake mpv: accepts connections forever, records each command line,
    /// replies success.
    fn fake_mpv(sock: &Path) -> mpsc::Receiver<String> {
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
}
