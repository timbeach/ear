use crate::config::{self, Config};
use crate::engine::KOKORO_HELPER_SRC;
use anyhow::{bail, Context, Result};
use std::path::Path;
use std::process::Command;

const KOKORO_MODEL_URL: &str =
    "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/kokoro-v1.0.onnx";
const KOKORO_VOICES_URL: &str =
    "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/voices-v1.0.bin";

fn piper_voice_url(voice: &str) -> String {
    // en_GB-alan-medium -> en/en_GB/alan/medium/
    let parts: Vec<&str> = voice.splitn(3, '-').collect();
    let (lang, name, quality) = (parts[0], parts[1], parts[2]);
    let family = &lang[..2];
    format!(
        "https://huggingface.co/rhasspy/piper-voices/resolve/main/{family}/{lang}/{name}/{quality}/{voice}.onnx"
    )
}

fn on_path(cmd: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {cmd} >/dev/null 2>&1"))
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn doctor(cfg: &Config) -> bool {
    let base = config::data_dir();
    let checks: Vec<(&str, bool, String)> = vec![
        ("mpv", on_path("mpv"), "sudo pacman -S mpv".into()),
        ("pdftotext", on_path("pdftotext"), "sudo pacman -S poppler".into()),
        ("ffmpeg", on_path("ffmpeg"), "sudo pacman -S ffmpeg".into()),
        ("setsid", on_path("setsid"), "sudo pacman -S util-linux".into()),
        (
            "piper",
            on_path("piper") || on_path("piper-tts"),
            "yay -S piper-tts-bin  (or: pipx install piper-tts)".into(),
        ),
        (
            "piper voice",
            base.join("piper").join(format!("{}.onnx", cfg.piper_voice)).exists(),
            "ear-cli setup".into(),
        ),
        ("kokoro venv", base.join("kokoro/venv/bin/python").exists(), "ear-cli setup".into()),
        ("kokoro helper", base.join("kokoro/ear-kokoro.py").exists(), "ear-cli setup".into()),
        (
            "kokoro models",
            base.join("kokoro/models/kokoro-v1.0.onnx").exists(),
            "ear-cli setup".into(),
        ),
    ];
    let mut all_ok = true;
    for (name, ok, hint) in &checks {
        if *ok {
            println!("ok       {name}");
        } else {
            all_ok = false;
            println!("MISSING  {name} — fix: {hint}");
        }
    }
    all_ok
}

fn download(url: &str, dest: &Path) -> Result<()> {
    if dest.exists() {
        println!("have     {}", dest.display());
        return Ok(());
    }
    println!("fetch    {url}");
    let status = Command::new("curl")
        .args(["-L", "--fail", "--create-dirs", "-o"])
        .arg(dest)
        .arg(url)
        .status()
        .context("curl not found — install: sudo pacman -S curl")?;
    if !status.success() {
        bail!("download failed: {url}");
    }
    Ok(())
}

pub fn setup(cfg: &Config) -> Result<()> {
    let base = config::data_dir();
    let kdir = base.join("kokoro");
    std::fs::create_dir_all(kdir.join("models"))?;
    std::fs::create_dir_all(base.join("piper"))?;

    // 1. helper (always refresh — embedded source is canonical)
    std::fs::write(kdir.join("ear-kokoro.py"), KOKORO_HELPER_SRC)?;
    println!("wrote    {}", kdir.join("ear-kokoro.py").display());

    // 2. venv
    let venv = kdir.join("venv");
    if !venv.join("bin/python").exists() {
        println!("venv     creating…");
        let st = Command::new("python3")
            .args(["-m", "venv"])
            .arg(&venv)
            .status()
            .context("python3 not found — install: sudo pacman -S python")?;
        if !st.success() {
            bail!("venv creation failed");
        }
    }
    println!("pip      installing kokoro-onnx + soundfile (idempotent)…");
    let st = Command::new(venv.join("bin/pip"))
        .args(["install", "--quiet", "kokoro-onnx", "soundfile"])
        .status()
        .context("running venv pip")?;
    if !st.success() {
        bail!("pip install failed");
    }

    // 3. kokoro models: $EAR_KOKORO_MODELS (dir with existing copies) is
    // symlinked instead of downloading — saves ~340 MB if you already have
    // them from another kokoro install.
    let local_models = std::env::var_os("EAR_KOKORO_MODELS").map(std::path::PathBuf::from);
    for (fname, url) in
        [("kokoro-v1.0.onnx", KOKORO_MODEL_URL), ("voices-v1.0.bin", KOKORO_VOICES_URL)]
    {
        let dest = kdir.join("models").join(fname);
        let local = local_models.as_ref().map(|d| d.join(fname)).filter(|p| p.exists());
        if dest.exists() {
            println!("have     {}", dest.display());
        } else if let Some(src) = local {
            std::os::unix::fs::symlink(&src, &dest).context("symlinking local model")?;
            println!("symlink  {} -> {}", dest.display(), src.display());
        } else {
            download(url, &dest)?;
        }
    }

    // 4. piper voice
    let onnx = base.join("piper").join(format!("{}.onnx", cfg.piper_voice));
    download(&piper_voice_url(&cfg.piper_voice), &onnx)?;
    download(
        &format!("{}.json", piper_voice_url(&cfg.piper_voice)),
        &onnx.with_extension("onnx.json"),
    )?;

    println!("\nsetup complete — run: ear-cli doctor");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn piper_voice_url_layout() {
        assert_eq!(
            piper_voice_url("en_GB-alan-medium"),
            "https://huggingface.co/rhasspy/piper-voices/resolve/main/en/en_GB/alan/medium/en_GB-alan-medium.onnx"
        );
    }
}
