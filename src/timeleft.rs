//! Time-left arithmetic for a session, from measured paragraph durations where
//! known and a characters-per-second estimate elsewhere.

/// Seconds of speech per character, used before anything has been measured.
pub const DEFAULT_SECS_PER_CHAR: f64 = 0.07;

/// Seconds of listening left at `speed`, given paragraph character counts,
/// known durations, the current paragraph and the position within it.
pub fn remaining_secs(
    chars: &[usize],
    durs: &[Option<f64>],
    current: usize,
    pos_in_current: f64,
    speed: f64,
) -> f64 {
    if current >= chars.len() {
        return 0.0;
    }
    let known = |i: usize| durs.get(i).copied().flatten();
    let (known_secs, known_chars) = (0..chars.len())
        .filter_map(|i| known(i).map(|d| (d, chars[i])))
        .fold((0.0, 0usize), |(s, c), (d, n)| (s + d, c + n));
    let rate = if known_chars == 0 {
        DEFAULT_SECS_PER_CHAR
    } else {
        known_secs / known_chars as f64
    };
    let len = |i: usize| known(i).unwrap_or(chars[i] as f64 * rate);
    let left_here = (len(current) - pos_in_current).max(0.0);
    let later: f64 = (current + 1..chars.len()).map(len).sum();
    let speed = if speed > 0.0 { speed } else { 1.0 };
    (left_here + later) / speed
}

/// Human wording for a time-left figure.
pub fn label(secs: f64) -> String {
    if secs < 60.0 {
        return "under a minute left".to_string();
    }
    if secs < 3600.0 {
        let n = ((secs / 60.0).round() as u64).max(1);
        if n < 60 {
            return format!("about {n} min left");
        }
    }
    // At least an hour, including the last half minute before it rounds up.
    let mins = ((secs / 60.0) as u64).max(60);
    let (h, m) = (mins / 60, mins % 60 / 5 * 5);
    if m == 0 {
        format!("about {h} h left")
    } else {
        format!("about {h} h {m} min left")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_known_durations_and_estimates_the_rest() {
        // paragraphs of 100 chars; first two measured at 5 s each -> rate 0.05 s/char
        let chars = [100, 100, 100, 100];
        let durs = [Some(5.0), Some(5.0), None, None];
        // at paragraph 1, 2 s in: 3 left of it, then 5 + 5 estimated
        assert!((remaining_secs(&chars, &durs, 1, 2.0, 1.0) - 13.0).abs() < 1e-9);
        assert!((remaining_secs(&chars, &durs, 1, 2.0, 2.0) - 6.5).abs() < 1e-9);
    }

    #[test]
    fn falls_back_to_default_rate_and_never_goes_negative() {
        let chars = [1000];
        assert!((remaining_secs(&chars, &[None], 0, 0.0, 1.0) - 70.0).abs() < 1e-9);
        assert_eq!(remaining_secs(&chars, &[Some(3.0)], 0, 9.0, 1.0), 0.0);
        assert_eq!(remaining_secs(&chars, &[None], 5, 0.0, 1.0), 0.0);
        assert!((remaining_secs(&chars, &[None], 0, 0.0, 0.0) - 70.0).abs() < 1e-9);
    }

    #[test]
    fn labels() {
        assert_eq!(label(20.0), "under a minute left");
        assert_eq!(label(89.0), "about 1 min left");
        assert_eq!(label(40.0 * 60.0), "about 40 min left");
        assert_eq!(label(6.0 * 3600.0 + 23.0 * 60.0), "about 6 h 20 min left");
        assert_eq!(label(2.0 * 3600.0 + 3.0 * 60.0), "about 2 h left");
        assert_eq!(label(3590.0), "about 1 h left");
        assert_eq!(label(3569.0), "about 59 min left");
    }
}
