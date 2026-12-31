use anyhow::{bail, Context, Result};
use std::path::Path;

/// Where a wav's audio is and how it is stored.
pub(crate) struct Layout {
    /// 1 is plain PCM.
    pub format: u16,
    pub channels: u16,
    pub rate: u32,
    byte_rate: u32,
    pub bits: u16,
    /// The audio's place in the file, no further than the file goes.
    pub data: std::ops::Range<usize>,
    /// The audio's length as the header states it.
    data_len: u32,
}

/// Reads a wav's RIFF chunks (we author these files, but walk the chunks
/// properly so soundfile/piper extras like LIST don't break us).
pub(crate) fn layout(bytes: &[u8]) -> Result<Layout> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        bail!("not a wav");
    }
    let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let mut i = 12usize;
    let mut fmt = None;
    let mut data = None;
    while i + 8 <= bytes.len() {
        let sz = u32_at(i + 4);
        match &bytes[i..i + 4] {
            b"fmt " if i + 24 <= bytes.len() => {
                fmt = Some((u16_at(i + 8), u16_at(i + 10), u32_at(i + 12), u32_at(i + 16), u16_at(i + 22)));
            }
            b"data" => data = Some((i + 8..(i + 8 + sz as usize).min(bytes.len()), sz)),
            _ => {}
        }
        i += 8 + sz as usize + (sz as usize & 1); // chunks are word-aligned
    }
    match (fmt, data) {
        (Some((format, channels, rate, byte_rate, bits)), Some((data, data_len))) => {
            Ok(Layout { format, channels, rate, byte_rate, bits, data, data_len })
        }
        _ => bail!("missing fmt/data chunk"),
    }
}

/// Duration of a PCM wav.
pub fn wav_duration_secs(path: &Path) -> Result<f64> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let w = layout(&bytes).with_context(|| format!("reading {}", path.display()))?;
    if w.byte_rate == 0 {
        bail!("missing fmt/data chunk in {}", path.display());
    }
    Ok(w.data_len as f64 / w.byte_rate as f64)
}

/// One wav of `pieces` in order, each a whole wav, or `None` for `silence_secs`
/// of silence. `sample` is any wav in the same format; its header is used.
pub(crate) fn join(sample: &[u8], pieces: &[Option<Vec<u8>>], silence_secs: f64) -> Result<Vec<u8>> {
    let format = |w: &Layout| (w.format, w.channels, w.rate, w.bits);
    let head = layout(sample)?;
    let frame = head.channels as usize * (head.bits as usize / 8);
    let start = head.data.start;
    let mut out = sample[..start].to_vec();
    for p in pieces {
        match p {
            Some(bytes) => {
                let w = layout(bytes)?;
                if format(&w) != format(&head) {
                    bail!("the pieces of a chunk are in different formats");
                }
                out.extend_from_slice(&bytes[w.data]);
            }
            None => out.resize(out.len() + (silence_secs * head.rate as f64) as usize * frame, 0),
        }
    }
    let data_len = (out.len() - start) as u32;
    out[start - 4..start].copy_from_slice(&data_len.to_le_bytes());
    let riff_len = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&riff_len.to_le_bytes());
    Ok(out)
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
