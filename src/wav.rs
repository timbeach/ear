use anyhow::{bail, Context, Result};
use std::path::Path;

/// Duration of a PCM wav from its RIFF chunks (we author these files, but
/// walk chunks properly so soundfile/piper extras like LIST don't break us).
pub fn wav_duration_secs(path: &Path) -> Result<f64> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        bail!("not a wav: {}", path.display());
    }
    let mut i = 12usize;
    let mut byte_rate: Option<u32> = None;
    let mut data_len: Option<u32> = None;
    while i + 8 <= bytes.len() {
        let id = &bytes[i..i + 4];
        let sz = u32::from_le_bytes(bytes[i + 4..i + 8].try_into().unwrap()) as usize;
        match id {
            b"fmt " if i + 20 <= bytes.len() => {
                byte_rate = Some(u32::from_le_bytes(bytes[i + 16..i + 20].try_into().unwrap()));
            }
            b"data" => data_len = Some(sz as u32),
            _ => {}
        }
        i += 8 + sz + (sz & 1); // chunks are word-aligned
    }
    match (byte_rate, data_len) {
        (Some(br), Some(dl)) if br > 0 => Ok(dl as f64 / br as f64),
        _ => bail!("missing fmt/data chunk in {}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::write_silence_wav;

    #[test]
    fn duration_of_generated_silence() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.wav");
        write_silence_wav(&p, 0.5).unwrap();
        let d = wav_duration_secs(&p).unwrap();
        assert!((d - 0.5).abs() < 0.01, "got {d}");
    }

    #[test]
    fn rejects_non_wav() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.wav");
        std::fs::write(&p, b"nope").unwrap();
        assert!(wav_duration_secs(&p).is_err());
    }
}
