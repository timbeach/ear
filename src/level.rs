//! Brings speech to a standard level: a fixed gain per engine, then a
//! limiter. The gain is the same for every chunk, so quiet and loud
//! passages keep their balance; the limiter only holds back the peaks.

use crate::wav;
use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::path::Path;

/// No peak goes above this, in dBFS: neither a sample nor the curve between
/// two samples, which is what a resampler or a sound card makes of them. It
/// leaves room for the shelf's opus files, whose peaks come out higher: by
/// about a decibel in the ones measured.
pub const CEILING_DB: f64 = -1.5;

/// The gains that bring each engine's ordinary prose to -16 LUFS, limiter
/// included. Measured over two texts of 75 to 82 seconds with the default
/// voices: kokoro spoke at -23.5 LUFS and piper at -16.9 before any gain
/// (the limiter takes back a little of kokoro's).
pub const KOKORO_GAIN_DB: f64 = 8.3;
pub const PIPER_GAIN_DB: f64 = 0.9;

/// How far ahead the limiter looks, and over how long it eases in.
const LOOKAHEAD_SECS: f64 = 0.005;
/// How long it takes to let go again (one time constant).
const RELEASE_SECS: f64 = 0.080;

/// Apply `gain_db` and the limiter to the speech in `path`, in place. The
/// header, the length and anything else in the file stay as they are. A file
/// that is not 16-bit PCM is left alone: speech at the wrong level is better
/// than none. So is one the gain changes nothing in, such as silence.
pub fn level_wav(path: &Path, gain_db: f64) -> Result<()> {
    let mut bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let Ok(w) = wav::layout(&bytes) else { return Ok(()) };
    if w.format != 1 || w.bits != 16 || w.channels == 0 || w.rate == 0 {
        return Ok(());
    }
    let data = &mut bytes[w.data];
    let before: Vec<i16> = data.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    let after = level(&before, w.channels as usize, w.rate, gain_db);
    if after == before {
        return Ok(());
    }
    for (b, s) in data.chunks_exact_mut(2).zip(&after) {
        b.copy_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

/// `level_wav` on samples (interleaved when there are several channels).
fn level(samples: &[i16], channels: usize, rate: u32, gain_db: f64) -> Vec<i16> {
    let gain = if gain_db.is_finite() { from_db(gain_db) } else { 1.0 };
    let ceiling = from_db(CEILING_DB) * 32768.0;
    let mut peaks = vec![0.0f64; samples.len().div_ceil(channels)];
    for c in 0..channels {
        let one: Vec<f64> = samples.iter().skip(c).step_by(channels).map(|s| *s as f64 * gain).collect();
        raise_to_peaks(&mut peaks, &one);
    }
    let hold = limit(&peaks, ceiling, rate);
    let top = ceiling.floor();
    samples
        .chunks(channels)
        .zip(&hold)
        .flat_map(|(f, h)| f.iter().map(move |s| (*s as f64 * gain * h).round().clamp(-top, top) as i16))
        .collect()
}

/// Raises each entry of `peaks` to the height one channel `x` reaches at that
/// sample and between it and its neighbours, looked at in quarter steps.
fn raise_to_peaks(peaks: &mut [f64], x: &[f64]) {
    /// Samples used on each side of the gap.
    const SIDE: usize = 8;
    let sinc = |d: f64| {
        let (a, w) = (d * PI, d * PI / SIDE as f64);
        a.sin() / a * (0.5 + 0.5 * w.cos())
    };
    let steps = [0.25, 0.5, 0.75].map(|at: f64| -> [f64; 2 * SIDE] {
        std::array::from_fn(|k| sinc(at + SIDE as f64 - 1.0 - k as f64))
    });
    for i in 0..x.len() {
        peaks[i] = peaks[i].max(x[i].abs());
        // The gap between i and i + 1, from the samples around it.
        let first = (i + 1) as isize - SIDE as isize;
        for taps in &steps {
            let y: f64 = taps
                .iter()
                .enumerate()
                .filter_map(|(k, t)| Some(t * x.get(usize::try_from(first + k as isize).ok()?)?))
                .sum();
            peaks[i] = peaks[i].max(y.abs());
            if let Some(next) = peaks.get_mut(i + 1) {
                *next = next.max(y.abs());
            }
        }
    }
}

fn from_db(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// The factor, at most 1, to multiply each frame by so that no peak passes
/// `ceiling`. It starts down before a peak arrives and comes back slowly
/// after it, so it is not heard as a click or a flutter.
fn limit(peaks: &[f64], ceiling: f64, rate: u32) -> Vec<f64> {
    if peaks.iter().all(|p| *p <= ceiling) {
        return vec![1.0; peaks.len()];
    }
    let ahead = ((LOOKAHEAD_SECS * rate as f64) as usize).max(1);
    let release = 1.0 - (-1.0 / (RELEASE_SECS * rate as f64)).exp();
    let need = |i: usize| if peaks[i] > ceiling { ceiling / peaks[i] } else { 1.0 };

    // `lowest` holds the indices of the window [t, t + ahead] whose need is
    // smaller than that of everything after them: its front is the least.
    // `eased` holds the last `ahead + 1` held factors; their mean is the
    // factor at t. Each of those looked as far as t, so the mean never asks
    // for more than the peak at t allows.
    let mut lowest: VecDeque<usize> = VecDeque::new();
    let mut eased: VecDeque<f64> = VecDeque::new();
    let (mut sum, mut held) = (0.0, 1.0);
    let mut out = Vec::with_capacity(peaks.len());
    for t in -(ahead as isize)..peaks.len() as isize {
        let entering = (t + ahead as isize) as usize;
        if entering < peaks.len() {
            while lowest.back().is_some_and(|&b| need(b) >= need(entering)) {
                lowest.pop_back();
            }
            lowest.push_back(entering);
        }
        while lowest.front().is_some_and(|&f| (f as isize) < t) {
            lowest.pop_front();
        }
        let wanted = lowest.front().map_or(1.0, |&f| need(f));
        held = f64::min(wanted, held + (1.0 - held) * release);
        eased.push_back(held);
        sum += held;
        if eased.len() > ahead + 1 {
            sum -= eased.pop_front().unwrap_or(0.0);
        }
        if t >= 0 {
            out.push((sum / eased.len() as f64).min(1.0));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 24000;

    /// A mono 16-bit wav of `samples`, with a LIST chunk after the audio as
    /// some writers add.
    fn wav_file(path: &Path, samples: &[i16]) {
        let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data.len() as u32 + 12).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        for v in [1u16, 1] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&RATE.to_le_bytes());
        b.extend_from_slice(&(RATE * 2).to_le_bytes());
        for v in [2u16, 16] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(b"data");
        b.extend_from_slice(&(data.len() as u32).to_le_bytes());
        b.extend_from_slice(&data);
        b.extend_from_slice(b"LIST\x04\x00\x00\x00abcd");
        std::fs::write(path, b).unwrap();
    }

    fn sine(secs: f64, amplitude: f64) -> Vec<i16> {
        (0..(secs * RATE as f64) as usize)
            .map(|i| ((i as f64 * 220.0 * std::f64::consts::TAU / RATE as f64).sin() * amplitude * 32767.0) as i16)
            .collect()
    }

    fn samples_of(path: &Path) -> Vec<i16> {
        let b = std::fs::read(path).unwrap();
        let w = wav::layout(&b).unwrap();
        b[w.data].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
    }

    fn peak_db(s: &[i16]) -> f64 {
        20.0 * (s.iter().map(|s| s.unsigned_abs()).max().unwrap() as f64 / 32768.0).log10()
    }

    #[test]
    fn a_quiet_sound_comes_out_louder_by_the_gain() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.wav");
        let quiet = sine(0.5, 0.1); // -20 dBFS
        wav_file(&p, &quiet);
        level_wav(&p, 7.5).unwrap();
        let out = samples_of(&p);
        assert!((peak_db(&out) - -12.5).abs() < 0.05, "{}", peak_db(&out));
        // The same everywhere: the limiter had nothing to do.
        assert!(out.iter().zip(&quiet).all(|(o, q)| (*o as f64 - *q as f64 * from_db(7.5)).abs() <= 0.51));
    }

    #[test]
    fn a_loud_sound_never_passes_the_ceiling() {
        // Loud throughout, and a click out of silence, first and last sample
        // included, where a limiter that looks ahead has nothing to look at.
        let mut click = vec![0i16; 4000];
        click[0] = i16::MIN;
        click[2000] = i16::MAX;
        click[3999] = i16::MIN;
        let mut swell = sine(0.5, 1.0);
        let n = swell.len() as f64;
        swell.iter_mut().enumerate().for_each(|(i, s)| *s = (*s as f64 * i as f64 / n) as i16);
        for s in [sine(0.5, 1.0), click, swell, vec![i16::MAX; 10]] {
            for gain in [0.0, 7.5, 30.0] {
                let out = level(&s, 1, RATE, gain);
                assert!(peak_db(&out) <= CEILING_DB, "{gain} dB: {}", peak_db(&out));
                assert!(peak_db(&out) > CEILING_DB - 2.0, "{gain} dB, held back too far: {}", peak_db(&out));
            }
        }
    }

    #[test]
    fn a_peak_between_two_samples_counts() {
        // A tone at a quarter of the rate, sampled 45 degrees off its peaks:
        // the samples reach 0.707 of what the sound does.
        let s: Vec<i16> = (0..2000)
            .map(|i| ((i as f64 / 4.0 + 0.125) * std::f64::consts::TAU).sin() * 32767.0)
            .map(|v| v as i16)
            .collect();
        let out = level(&s, 1, RATE, 0.0);
        let settled = peak_db(&out[500..1500]);
        assert!((settled - (CEILING_DB - 3.01)).abs() < 0.1, "{settled}");
    }

    #[test]
    fn the_limiter_eases_in_and_out() {
        // A steady tone with one loud burst in the middle: the factor moves
        // in small steps, and the tone is back at its level well after it.
        let mut peaks = vec![0.5; RATE as usize];
        peaks[12000..12100].fill(2.0);
        let hold = limit(&peaks, 1.0, RATE);
        let step = hold.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f64::max);
        assert!(step < 0.01, "{step}");
        assert_eq!(hold[11000], 1.0, "nothing before it is due");
        assert!((hold[12050] - 0.5).abs() < 1e-9);
        assert!(hold[23999] > 0.99);
    }

    #[test]
    fn silence_stays_silence() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.wav");
        crate::engine::write_silence_wav(&p, 0.3).unwrap();
        let before = std::fs::read(&p).unwrap();
        level_wav(&p, 7.5).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), before);
    }

    #[test]
    fn everything_but_the_samples_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.wav");
        wav_file(&p, &sine(0.25, 0.9));
        let before = std::fs::read(&p).unwrap();
        let secs = wav::wav_duration_secs(&p).unwrap();
        level_wav(&p, 7.5).unwrap();
        let after = std::fs::read(&p).unwrap();
        assert_ne!(after, before);
        assert_eq!(after.len(), before.len());
        assert_eq!(after[..44], before[..44], "the header");
        assert_eq!(after[after.len() - 12..], before[before.len() - 12..], "what follows the audio");
        assert_eq!(wav::wav_duration_secs(&p).unwrap(), secs);
    }

    #[test]
    fn a_file_it_cannot_read_as_speech_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.wav");
        std::fs::write(&p, b"not a wav").unwrap();
        level_wav(&p, 7.5).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"not a wav");
        assert!(level_wav(&dir.path().join("missing.wav"), 0.0).is_err());
        assert_eq!(level(&[100, -100], 1, RATE, f64::NAN), vec![100, -100], "a gain that is no number is no gain");
    }
}
