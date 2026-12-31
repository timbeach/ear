use crate::config::{self, Config};
use crate::level;
use crate::wav;
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tier {
    Fast,
    Rich,
}

pub fn pick_tier(total_chars: usize, threshold: usize, force: Option<Tier>) -> Tier {
    if let Some(f) = force {
        return f;
    }
    if total_chars < threshold {
        Tier::Fast
    } else {
        Tier::Rich
    }
}

/// The error for text the voice took and could not speak, as against a voice
/// that cannot run at all. Only this one makes `synth_into_place` try the
/// text again in pieces.
#[derive(Debug)]
pub struct CannotSpeak(pub String);

impl std::fmt::Display for CannotSpeak {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CannotSpeak {}

pub trait Synth {
    fn name(&self) -> &'static str;
    fn voice(&self) -> &str;
    /// Speaks `text` into `out_wav`, at the engine's own level. Chunks of a
    /// session go through `synth_into_place`, which brings them to the
    /// standard one.
    fn synth_chunk(&mut self, text: &str, out_wav: &Path) -> Result<()>;
    /// The decibels that bring its speech to the level asked for.
    fn gain_db(&self) -> f64 {
        0.0
    }
}

/// Synthesise `text` into a file in the session's `.partial` folder, bring it
/// to the standard level, and move it to `wav` only once all of that is done,
/// so a chunk cut short by a kill never sits at `wav` looking finished. Every
/// chunk anyone hears is made here, for the player and for the shelf alike.
///
/// Text the voice cannot speak is no error: see `speak_what_it_can`.
///
/// The temporary file keeps its `.wav` name because the kokoro helper picks
/// the audio format from the extension; being in a subfolder is what keeps it
/// from counting as a chunk. Its name is this call's own, so a loop that was
/// replaced and the one that replaced it never write into one file.
pub fn synth_into_place(engine: &mut dyn Synth, text: &str, wav: &Path) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let (Some(dir), Some(name)) = (wav.parent(), wav.file_name().and_then(|n| n.to_str())) else {
        bail!("bad chunk path {}", wav.display());
    };
    let partial_dir = dir.join(".partial");
    std::fs::create_dir_all(&partial_dir)?;
    let partial = partial_dir.join(format!("{}-{}-{name}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let made = speak_what_it_can(engine, text, &partial)
        .and_then(|()| level::level_wav(&partial, engine.gain_db()));
    if let Err(e) = made {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    std::fs::rename(&partial, wav).with_context(|| format!("moving {}", partial.display()))
}

/// Text any working voice can speak.
const KNOWN_GOOD: &str = "Hello.";
/// What stands in for words the voice cannot speak.
const SILENCE_SECS: f64 = 0.4;
/// A word longer than this is taken for the likely trouble (a hash, a key, a
/// long address) and set apart, so the words around it stay together.
const LONG_WORD_CHARS: usize = 40;

/// Speak `text` into `out`. If the voice cannot (`CannotSpeak`: kokoro stops
/// at 510 phonemes without punctuation), speak it in smaller pieces, split
/// between words, and join them; a word it cannot speak even alone becomes a
/// short silence. An item must never stop for good at one odd paragraph.
///
/// First the voice has to speak a word it surely can. If that fails too, the
/// voice is at fault and not the text, and the error stands: a broken voice
/// must not turn a whole item into silence. For the same reason it is asked
/// once more at the end if any piece was left silent, in case it broke
/// between the pieces. Any other error stands as well.
fn speak_what_it_can(engine: &mut dyn Synth, text: &str, out: &Path) -> Result<()> {
    let Err(e) = engine.synth_chunk(text, out) else { return Ok(()) };
    if !e.is::<CannotSpeak>() || engine.synth_chunk(KNOWN_GOOD, out).is_err() {
        return Err(e);
    }
    // The known word also shows the format this voice writes, for the silences.
    let sample = std::fs::read(out)?;
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut pieces = Vec::new();
    speak_pieces(engine, &words, out, &mut pieces)?;
    if pieces.iter().any(Option::is_none) {
        engine.synth_chunk(KNOWN_GOOD, out)?;
    }
    pieces.dedup_by(|a, b| a.is_none() && b.is_none());
    let joined = wav::join(&sample, &pieces, SILENCE_SECS)?;
    std::fs::write(out, joined).with_context(|| format!("writing {}", out.display()))
}

/// Speak `words` as one piece, or split them and try each part. Each piece is
/// a whole wav, or `None` where the voice could not speak. `out` is where the
/// engine writes each in turn. Words without a letter or digit among them are
/// not split: the parts of a row of symbols are no easier to speak, and each
/// try can cost the start of a process.
fn speak_pieces(engine: &mut dyn Synth, words: &[&str], out: &Path, pieces: &mut Vec<Option<Vec<u8>>>) -> Result<()> {
    if words.is_empty() {
        return Ok(());
    }
    // An engine that writes nothing must not be credited with the last piece.
    let _ = std::fs::remove_file(out);
    match engine.synth_chunk(&words.join(" "), out) {
        Ok(()) => pieces.push(Some(std::fs::read(out)?)),
        Err(e) if !e.is::<CannotSpeak>() => return Err(e),
        Err(_) if words.len() == 1 || !words.iter().any(|w| w.contains(char::is_alphanumeric)) => pieces.push(None),
        Err(_) => {
            for part in split_words(words) {
                speak_pieces(engine, part, out, pieces)?;
            }
        }
    }
    Ok(())
}

/// Two or more words in smaller parts: around the longest word if it is a
/// very long one, or else in two near the middle, after punctuation if there
/// is some thereabouts.
fn split_words<'a, 'b>(words: &'a [&'b str]) -> Vec<&'a [&'b str]> {
    let len = |w: &str| w.chars().count();
    let longest = (0..words.len()).max_by_key(|i| len(words[*i])).unwrap_or(0);
    if len(words[longest]) > LONG_WORD_CHARS {
        return vec![&words[..longest], &words[longest..=longest], &words[longest + 1..]];
    }
    let total: usize = words.iter().map(|w| len(w)).sum();
    let mut before = 0;
    let cut = (1..words.len())
        .min_by_key(|i| {
            let last = words[i - 1];
            before += len(last);
            let bonus = if last.ends_with(['.', '!', '?', ',', ';', ':']) { total / 4 } else { 0 };
            (before.abs_diff(total / 2) + total / 4) - bonus
        })
        .unwrap_or(1);
    vec![&words[..cut], &words[cut..]]
}

/// pipx installs the binary as `piper`; the AUR piper-tts-bin package
/// installs it as `piper-tts`. Accept either.
pub fn piper_program() -> &'static str {
    fn on_path(c: &str) -> bool {
        Command::new("sh")
            .arg("-c")
            .arg(format!("command -v {c} >/dev/null 2>&1"))
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    static NAME: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        if !on_path("piper") && on_path("piper-tts") {
            "piper-tts"
        } else {
            "piper"
        }
    })
}

/// The voice model files kokoro needs, under `base`.
pub const KOKORO_MODEL_FILES: [&str; 2] = ["kokoro-v1.0.onnx", "voices-v1.0.bin"];

/// Kokoro can speak: the venv python and both model files exist under
/// `base`. Downloads land under their real names only once whole, so a
/// model file that exists is a whole one.
pub fn kokoro_usable(base: &Path) -> bool {
    base.join("kokoro/venv/bin/python").exists()
        && KOKORO_MODEL_FILES.iter().all(|f| base.join("kokoro/models").join(f).exists())
}

/// The piper binary is on the path and the configured voice model file exists.
pub fn piper_usable(cfg: &Config) -> bool {
    let on_path = Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {} >/dev/null 2>&1", piper_program()))
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    on_path && piper_engine(cfg, None).model.exists()
}

/// Is any TTS engine actually usable? True if kokoro's venv and models
/// exist under `base` or piper is installed with its voice model. The pre-flight for
/// anything that would otherwise fail in a background worker nobody is watching.
pub fn engine_available(base: &Path) -> bool {
    kokoro_usable(base) || piper_usable(&config::load())
}

/// The tier to actually use: the wanted one, unless its engine is missing and
/// the other one is usable. With neither usable the wanted tier stands, so the
/// caller's own error is the one reported.
pub fn effective_tier(wanted: Tier, piper_ok: bool, kokoro_ok: bool) -> Tier {
    match wanted {
        Tier::Fast if !piper_ok && kokoro_ok => Tier::Rich,
        Tier::Rich if !kokoro_ok && piper_ok => Tier::Fast,
        t => t,
    }
}

/// Whether a listen on `tier` has another engine to fall back to. A fallback
/// that cannot speak would only start an item that never makes a sound, and
/// hide the error that matters.
pub fn falls_back(tier: Tier, piper_ok: bool) -> bool {
    tier == Tier::Rich && piper_ok
}

/// A voice override belongs to the engine of the tier that was asked for.
/// When a fallback switched engines, it is dropped so the substituted engine
/// uses its configured default voice.
pub fn voice_for<'a>(wanted: Tier, effective: Tier, voice: Option<&'a str>) -> Option<&'a str> {
    if wanted == effective {
        voice
    } else {
        None
    }
}

pub struct Piper {
    pub model: PathBuf,
    pub voice_name: String,
    /// See `Synth::gain_db`.
    pub gain_db: f64,
}

pub fn piper_engine(cfg: &Config, voice_override: Option<&str>) -> Piper {
    let voice = voice_override.unwrap_or(&cfg.piper_voice).to_string();
    Piper {
        model: config::data_dir().join("piper").join(format!("{voice}.onnx")),
        voice_name: voice,
        gain_db: level::PIPER_GAIN_DB + cfg.speech_gain_db,
    }
}

impl Synth for Piper {
    fn name(&self) -> &'static str {
        "piper"
    }
    fn voice(&self) -> &str {
        &self.voice_name
    }
    fn gain_db(&self) -> f64 {
        self.gain_db
    }
    fn synth_chunk(&mut self, text: &str, out_wav: &Path) -> Result<()> {
        let mut child = Command::new(piper_program())
            .arg("--model")
            .arg(&self.model)
            .arg("--output_file")
            .arg(out_wav)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("piper not found, install: pipx install piper-tts (or: yay -S piper-tts-bin)")?;
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(text.as_bytes())
            .context("writing text to piper")?;
        let status = child.wait().context("waiting for piper")?;
        if !status.success() {
            let why = format!(
                "piper exited with {status}; is the voice model at {} (run: ear-cli setup)?",
                self.model.display()
            );
            // Piper exits with an error on text it finds no sounds in, such as
            // a row of dashes. Killed by a signal is not about the text.
            if status.code().is_some() {
                return Err(CannotSpeak(why).into());
            }
            bail!(why);
        }
        if !out_wav.exists() {
            return Err(CannotSpeak("piper produced no output for chunk".into()).into());
        }
        Ok(())
    }
}

/// Minimal valid 16-bit mono 22050 Hz PCM wav of `secs` silence.
pub fn write_silence_wav(path: &Path, secs: f32) -> Result<()> {
    let sr: u32 = 22050;
    let n_samples = (secs * sr as f32) as u32;
    let data_len = n_samples * 2;
    let mut buf = Vec::with_capacity(44 + data_len as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_len).to_le_bytes());
    buf.extend_from_slice(b"WAVEfmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&sr.to_le_bytes());
    buf.extend_from_slice(&(sr * 2).to_le_bytes()); // byte rate
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_len.to_le_bytes());
    buf.resize(44 + data_len as usize, 0);
    std::fs::write(path, buf).with_context(|| format!("writing {}", path.display()))
}

/// Test double: records synthesized texts, writes tiny silent wavs.
pub struct FakeSynth {
    pub texts: Vec<String>,
    pub fail_on: Option<usize>,
    pub fake_name: &'static str,
}

impl FakeSynth {
    pub fn new() -> Self {
        FakeSynth { texts: Vec::new(), fail_on: None, fake_name: "fake" }
    }
}

impl Default for FakeSynth {
    fn default() -> Self {
        Self::new()
    }
}

impl Synth for FakeSynth {
    fn name(&self) -> &'static str {
        self.fake_name
    }
    fn voice(&self) -> &str {
        "fake_voice"
    }
    fn synth_chunk(&mut self, text: &str, out_wav: &Path) -> Result<()> {
        if self.fail_on == Some(self.texts.len()) {
            bail!("fake synth failure");
        }
        self.texts.push(text.to_string());
        write_silence_wav(out_wav, 0.05)
    }
}

/// Test double for a voice with limits: it cannot speak text longer than
/// `budget` characters or containing `refuses`. What it does speak is a
/// steady 1000, 0.05 s for each call, and it asks for 6 dB on top.
#[cfg(test)]
pub(crate) struct Picky {
    pub budget: usize,
    pub refuses: &'static str,
    /// Every text it spoke, in order.
    pub spoke: Vec<String>,
}

#[cfg(test)]
impl Synth for Picky {
    fn name(&self) -> &'static str { "kokoro" }
    fn voice(&self) -> &str { "v" }
    fn gain_db(&self) -> f64 { 6.0 }
    fn synth_chunk(&mut self, text: &str, out: &Path) -> Result<()> {
        if text.chars().count() > self.budget || text.contains(self.refuses) {
            return Err(CannotSpeak("index 510 is out of bounds".into()).into());
        }
        self.spoke.push(text.to_string());
        write_silence_wav(out, 0.05)?;
        let mut b = std::fs::read(out)?;
        b[44..].chunks_exact_mut(2).for_each(|s| s.copy_from_slice(&1000i16.to_le_bytes()));
        Ok(std::fs::write(out, b)?)
    }
}

pub const KOKORO_HELPER_SRC: &str = include_str!("../helper/ear-kokoro.py");

pub struct Kokoro {
    pub python: PathBuf,
    pub helper: PathBuf,
    pub model_dir: PathBuf,
    pub voice_name: String,
    /// See `Synth::gain_db`.
    pub gain_db: f64,
    child: Option<std::process::Child>,
    child_in: Option<std::process::ChildStdin>,
    child_out: Option<std::io::BufReader<std::process::ChildStdout>>,
}

pub fn kokoro_engine(cfg: &Config, voice_override: Option<&str>) -> Kokoro {
    let base = config::data_dir().join("kokoro");
    Kokoro {
        python: base.join("venv/bin/python"),
        helper: base.join("ear-kokoro.py"),
        model_dir: base.join("models"),
        voice_name: voice_override.unwrap_or(&cfg.kokoro_voice).to_string(),
        gain_db: level::KOKORO_GAIN_DB + cfg.speech_gain_db,
        child: None,
        child_in: None,
        child_out: None,
    }
}

impl Kokoro {
    /// Test constructor: any python + any helper script.
    pub fn with_paths(python: PathBuf, helper: PathBuf, model_dir: PathBuf, voice: &str) -> Self {
        Kokoro {
            python,
            helper,
            model_dir,
            voice_name: voice.into(),
            gain_db: 0.0,
            child: None,
            child_in: None,
            child_out: None,
        }
    }

    fn ensure_child(&mut self) -> Result<()> {
        use std::io::BufRead;
        if self.child.is_some() {
            return Ok(());
        }
        if !self.python.exists() {
            bail!("kokoro venv missing at {}, run: ear-cli setup", self.python.display());
        }
        let mut child = Command::new(&self.python)
            .arg(&self.helper)
            .arg(&self.model_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("spawning kokoro helper")?;
        let stdin = child.stdin.take().expect("piped stdin");
        let mut reader = std::io::BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut ready = String::new();
        reader.read_line(&mut ready).context("kokoro helper died during model load")?;
        if !ready.contains("\"ready\"") {
            bail!("kokoro helper failed to start: {ready}");
        }
        self.child = Some(child);
        self.child_in = Some(stdin);
        self.child_out = Some(reader);
        Ok(())
    }
}

impl Drop for Kokoro {
    fn drop(&mut self) {
        self.child_in.take(); // close stdin -> helper exits
        if let Some(mut c) = self.child.take() {
            let _ = c.wait();
        }
    }
}

impl Synth for Kokoro {
    fn name(&self) -> &'static str {
        "kokoro"
    }
    fn voice(&self) -> &str {
        &self.voice_name
    }
    fn gain_db(&self) -> f64 {
        self.gain_db
    }
    fn synth_chunk(&mut self, text: &str, out_wav: &Path) -> Result<()> {
        use std::io::BufRead;
        self.ensure_child()?;
        let job = serde_json::json!({
            "text": text,
            "voice": self.voice_name,
            "out": out_wav,
        });
        let stdin = self.child_in.as_mut().expect("child stdin");
        writeln!(stdin, "{job}").context("writing job to kokoro helper")?;
        let mut line = String::new();
        self.child_out
            .as_mut()
            .expect("child stdout")
            .read_line(&mut line)
            .context("reading kokoro helper reply")?;
        let reply: serde_json::Value =
            serde_json::from_str(&line).context("parsing kokoro helper reply")?;
        if let Some(err) = reply.get("err") {
            return Err(CannotSpeak(format!("kokoro synth failed: {err}")).into());
        }
        if !out_wav.exists() {
            bail!("kokoro helper reported ok but wrote no file");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_by_threshold() {
        assert_eq!(pick_tier(100, 1500, None), Tier::Fast);
        assert_eq!(pick_tier(1500, 1500, None), Tier::Rich);
        assert_eq!(pick_tier(100, 1500, Some(Tier::Rich)), Tier::Rich);
    }

    #[test]
    fn falls_to_the_other_voice_when_one_is_missing() {
        use Tier::*;
        assert_eq!(effective_tier(Fast, true, true), Fast);
        assert_eq!(effective_tier(Fast, false, true), Rich);
        assert_eq!(effective_tier(Rich, true, false), Fast);
        assert_eq!(effective_tier(Rich, true, true), Rich);
        assert_eq!(effective_tier(Fast, false, false), Fast); // nothing usable: let the caller's error stand
    }

    #[test]
    fn only_kokoro_falls_back_and_only_to_a_piper_that_can_speak() {
        assert!(falls_back(Tier::Rich, true));
        assert!(!falls_back(Tier::Rich, false));
        assert!(!falls_back(Tier::Fast, true) && !falls_back(Tier::Fast, false));
    }

    #[test]
    fn a_voice_override_does_not_follow_a_fallback() {
        use Tier::*;
        assert_eq!(voice_for(Fast, Fast, Some("x")), Some("x"));
        assert_eq!(voice_for(Rich, Rich, Some("x")), Some("x"));
        assert_eq!(voice_for(Fast, Rich, Some("x")), None);
        assert_eq!(voice_for(Rich, Fast, Some("x")), None);
        assert_eq!(voice_for(Fast, Fast, None), None);
    }

    #[test]
    fn piper_program_resolves_to_known_name() {
        assert!(["piper", "piper-tts"].contains(&piper_program()));
    }

    fn touch(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"").unwrap();
    }

    #[test]
    fn engine_available_sees_kokoro_venv_and_models() {
        let dir = tempfile::tempdir().unwrap();
        // (piper may or may not be on the dev machine's PATH, so only assert
        // the kokoro branch's positive case, which is hermetic)
        touch(&dir.path().join("kokoro/venv/bin/python"));
        touch(&dir.path().join("kokoro/models/kokoro-v1.0.onnx"));
        touch(&dir.path().join("kokoro/models/voices-v1.0.bin"));
        assert!(engine_available(dir.path()));
    }

    #[test]
    fn kokoro_needs_its_models_as_well_as_the_venv() {
        let dir = tempfile::tempdir().unwrap();
        touch(&dir.path().join("kokoro/venv/bin/python"));
        assert!(!kokoro_usable(dir.path()), "a venv alone cannot speak");
        touch(&dir.path().join("kokoro/models/kokoro-v1.0.onnx"));
        assert!(!kokoro_usable(dir.path()), "the voices file is missing");
        // A download cut short is left under its part name, not the real one.
        touch(&dir.path().join("kokoro/models/voices-v1.0.bin.part"));
        assert!(!kokoro_usable(dir.path()));
        touch(&dir.path().join("kokoro/models/voices-v1.0.bin"));
        assert!(kokoro_usable(dir.path()));
    }

    #[test]
    fn silence_wav_is_valid_riff() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.wav");
        write_silence_wav(&p, 0.1).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        assert!(bytes.len() > 44);
    }

    /// Speaks a steady tone, a tenth of full scale.
    struct Tone(f64);
    impl Synth for Tone {
        fn name(&self) -> &'static str { "tone" }
        fn voice(&self) -> &str { "v" }
        fn gain_db(&self) -> f64 { self.0 }
        fn synth_chunk(&mut self, _t: &str, out: &Path) -> Result<()> {
            write_silence_wav(out, 0.1)?;
            let mut b = std::fs::read(out)?;
            b[44..].chunks_exact_mut(2).for_each(|s| s.copy_from_slice(&3277i16.to_le_bytes()));
            Ok(std::fs::write(out, b)?)
        }
    }

    #[test]
    fn a_chunk_is_at_the_standard_level_before_it_is_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("chunk-0000.wav");
        synth_into_place(&mut Tone(6.0), "hello", &p).unwrap();
        let b = std::fs::read(&p).unwrap();
        assert_eq!(i16::from_le_bytes([b[2000], b[2001]]), 6538, "3277 raised by 6 dB");
        assert_eq!(std::fs::read_dir(dir.path().join(".partial")).unwrap().count(), 0, "nothing left behind");
    }

    /// The chunk's samples as runs of one value: (value, seconds).
    fn runs(wav: &Path) -> Vec<(i16, f64)> {
        let b = std::fs::read(wav).unwrap();
        let w = crate::wav::layout(&b).unwrap();
        let mut out: Vec<(i16, f64)> = Vec::new();
        for s in b[w.data].chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]])) {
            match out.last_mut() {
                Some((v, secs)) if *v == s => *secs += 1.0 / w.rate as f64,
                _ => out.push((s, 1.0 / w.rate as f64)),
            }
        }
        out
    }

    fn assert_runs(wav: &Path, want: &[(i16, f64)]) {
        let got = runs(wav);
        assert!(
            got.len() == want.len() && got.iter().zip(want).all(|(g, w)| g.0 == w.0 && (g.1 - w.1).abs() < 0.002),
            "got {got:?}, want {want:?}"
        );
    }

    #[test]
    fn text_over_the_voices_limit_is_spoken_in_pieces_as_one_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("chunk-0000.wav");
        let mut eng = Picky { budget: 20, refuses: "\0", spoke: vec![] };
        synth_into_place(&mut eng, "one two three four, five six seven", &p).unwrap();
        assert_eq!(eng.spoke[1..], ["one two three four,", "five six seven"]);
        // 1000 raised by 6 dB once, not twice, and the length of both pieces.
        assert_runs(&p, &[(1995, 0.1)]);
        assert!((crate::wav::wav_duration_secs(&p).unwrap() - 0.1).abs() < 0.002, "the header agrees");
        assert_eq!(std::fs::read_dir(dir.path().join(".partial")).unwrap().count(), 0, "nothing left behind");
    }

    #[test]
    fn a_long_token_is_set_apart_and_the_words_around_it_stay_whole() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("chunk-0000.wav");
        let token = "f".repeat(60);
        let mut eng = Picky { budget: 50, refuses: "\0", spoke: vec![] };
        synth_into_place(&mut eng, &format!("the key it used was {token} and nobody knew it"), &p).unwrap();
        assert_eq!(eng.spoke[1..], ["the key it used was", "and nobody knew it", KNOWN_GOOD]);
        assert_runs(&p, &[(1995, 0.05), (0, 0.4), (1995, 0.05)]);
    }

    #[test]
    fn neighbouring_unspeakable_words_share_one_silence() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("chunk-0000.wav");
        let mut eng = Picky { budget: 99, refuses: "#", spoke: vec![] };
        synth_into_place(&mut eng, "# # # # #", &p).unwrap();
        assert_runs(&p, &[(0, 0.4)]);
    }

    #[test]
    fn a_voice_that_can_speak_nothing_is_an_error_and_not_a_silence() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("chunk-0000.wav");
        let mut eng = Picky { budget: 0, refuses: "\0", spoke: vec![] };
        let e = synth_into_place(&mut eng, "hello there", &p).unwrap_err();
        assert_eq!(e.to_string(), "index 510 is out of bounds");
        assert!(!p.exists());
        assert_eq!(std::fs::read_dir(dir.path().join(".partial")).unwrap().count(), 0);
    }

    /// Counts its calls, and those for the known word. Only the known word
    /// can be spoken, and only the first `hellos` times.
    struct OnlyHello { calls: usize, asked: usize, hellos: usize }
    impl Synth for OnlyHello {
        fn name(&self) -> &'static str { "piper" }
        fn voice(&self) -> &str { "v" }
        fn synth_chunk(&mut self, t: &str, out: &Path) -> Result<()> {
            self.calls += 1;
            if t == KNOWN_GOOD {
                self.asked += 1;
                if self.asked <= self.hellos {
                    return write_silence_wav(out, 0.05);
                }
            }
            Err(CannotSpeak("no".into()).into())
        }
    }

    #[test]
    fn text_with_no_letters_or_digits_is_not_tried_symbol_by_symbol() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("chunk-0000.wav");
        let mut eng = OnlyHello { calls: 0, asked: 0, hellos: 9 };
        synth_into_place(&mut eng, &["*"; 250].join(" "), &p).unwrap();
        assert!(eng.calls <= 4, "{} calls", eng.calls);
        assert_runs(&p, &[(0, 0.4)]);
    }

    #[test]
    fn a_voice_that_fails_after_its_check_is_an_error_and_not_a_silence() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("chunk-0000.wav");
        let mut eng = OnlyHello { calls: 0, asked: 0, hellos: 1 };
        assert!(synth_into_place(&mut eng, "one two three four", &p).is_err());
        assert!(!p.exists(), "no silence was saved");
        assert_eq!(eng.asked, 2, "one check before the pieces and one after");
    }

    /// Cannot speak the first text, and is gone by the third.
    struct DiesOnAPiece(usize);
    impl Synth for DiesOnAPiece {
        fn name(&self) -> &'static str { "kokoro" }
        fn voice(&self) -> &str { "v" }
        fn synth_chunk(&mut self, _t: &str, out: &Path) -> Result<()> {
            self.0 += 1;
            match self.0 {
                1 => Err(CannotSpeak("too long".into()).into()),
                2 => write_silence_wav(out, 0.05),
                _ => bail!("the helper is gone"),
            }
        }
    }

    #[test]
    fn a_voice_that_dies_between_pieces_stops_there() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("chunk-0000.wav");
        let mut eng = DiesOnAPiece(0);
        let e = synth_into_place(&mut eng, "one two three four", &p).unwrap_err();
        assert_eq!(e.to_string(), "the helper is gone");
        assert_eq!(eng.0, 3, "no more pieces were tried");
        assert!(!p.exists());
    }

    #[test]
    fn the_configured_gain_is_added_to_each_engines_own() {
        let cfg = Config { speech_gain_db: -3.0, ..Config::default() };
        assert_eq!(kokoro_engine(&cfg, None).gain_db(), level::KOKORO_GAIN_DB - 3.0);
        assert_eq!(piper_engine(&cfg, None).gain_db(), level::PIPER_GAIN_DB - 3.0);
        assert_eq!(kokoro_engine(&Config::default(), None).gain_db(), level::KOKORO_GAIN_DB);
    }

    #[test]
    fn fake_synth_records_and_writes() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = FakeSynth::new();
        let p = dir.path().join("c.wav");
        f.synth_chunk("hello", &p).unwrap();
        assert_eq!(f.texts, vec!["hello"]);
        assert!(p.exists());
    }

    #[test]
    fn a_kokoro_error_reply_is_about_the_text_and_a_dead_helper_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let stub = dir.path().join("stub.py");
        std::fs::write(
            &stub,
            r#"
import json, sys
print(json.dumps({"ready": True}), flush=True)
sys.stdin.readline()
print(json.dumps({"err": "index 510 is out of bounds"}), flush=True)
sys.stdin.readline()
"#,
        )
        .unwrap();
        let mut k = Kokoro::with_paths("/usr/bin/python3".into(), stub, dir.path().to_path_buf(), "bm_lewis");
        let out = dir.path().join("chunk-0000.wav");
        let e = k.synth_chunk("a long hash", &out).unwrap_err();
        assert!(e.is::<CannotSpeak>(), "{e}");
        assert!(e.to_string().starts_with("kokoro synth failed: "), "{e}");
        let e = k.synth_chunk("anything", &out).unwrap_err();
        assert!(!e.is::<CannotSpeak>(), "{e}");
    }

    #[test]
    fn kokoro_protocol_with_stub_helper() {
        let dir = tempfile::tempdir().unwrap();
        let stub = dir.path().join("stub.py");
        std::fs::write(
            &stub,
            r#"
import json, struct, sys
print(json.dumps({"ready": True}), flush=True)
for line in sys.stdin:
    job = json.loads(line)
    sr = 22050
    data = b"\x00\x00" * 100
    with open(job["out"], "wb") as f:
        f.write(b"RIFF" + struct.pack("<I", 36 + len(data)) + b"WAVEfmt ")
        f.write(struct.pack("<IHHIIHH", 16, 1, 1, sr, sr * 2, 2, 16))
        f.write(b"data" + struct.pack("<I", len(data)) + data)
    print(json.dumps({"ok": job["out"]}), flush=True)
"#,
        )
        .unwrap();
        let python = PathBuf::from("/usr/bin/python3");
        let mut k = Kokoro::with_paths(python, stub, dir.path().to_path_buf(), "bm_lewis");
        let out = dir.path().join("chunk-0000.wav");
        k.synth_chunk("hello there", &out).unwrap();
        assert!(out.exists());
        let out2 = dir.path().join("chunk-0001.wav");
        k.synth_chunk("second chunk", &out2).unwrap();
        assert!(out2.exists());
    }
}
