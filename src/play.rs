use crate::config::Config;
use crate::engine::{self, pick_tier, Synth, Tier};
use crate::ingest::Ingested;
use crate::mpv::Mpv;
use crate::session::{self, ParaKind, ResumePoint};
use anyhow::{bail, Result};
use std::path::Path;

#[derive(Debug, Default)]
pub struct SpeakOpts {
    pub force: Option<Tier>,
    pub voice: Option<String>,
}

#[cfg(test)]
fn run_session(
    base: &Path,
    mpv: &Mpv,
    engine: &mut dyn Synth,
    paras: &[String],
    kinds: &[ParaKind],
    title: &str,
    source: &str,
) -> Result<String> {
    let (m, activation) = start_session(base, engine, paras, kinds, title, source, None)?
        .expect("an unconditional start always starts");
    synth_tail_bound(base, mpv, engine, &m, 0, true, activation, &mut || {})?;
    Ok(m.id)
}

/// Create a session for `paras` and make it the active item. Returns the
/// manifest and the activation the start established. With `unless_moved_on`
/// set, the session is made active only if the activation is still that one;
/// otherwise it returns `None` and the active item is left alone.
fn start_session(
    base: &Path,
    engine: &dyn Synth,
    paras: &[String],
    kinds: &[ParaKind],
    title: &str,
    source: &str,
    unless_moved_on: Option<u64>,
) -> Result<Option<(session::Manifest, u64)>> {
    let m = session::new_session_kinds(
        base, title, source, engine.name(), engine.voice(), paras, kinds,
    )?;
    let activation = session::update_state(base, |st| {
        if unless_moved_on.is_some_and(|a| a != st.activation) {
            return None;
        }
        session::activate(st, Some(m.id.clone()), None);
        st.active_offset = 0;
        Some(st.activation)
    });
    match activation {
        Ok(Some(a)) => Ok(Some((m, a))),
        // Not started: the session was never active, so nothing refers to
        // its folder and it goes, leaving the sessions folder as it was.
        Ok(None) => {
            let _ = std::fs::remove_dir_all(m.dir(base));
            Ok(None)
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(m.dir(base));
            Err(e)
        }
    }
}

/// True while `id` is still the active session of the same activation.
fn still_current(base: &Path, id: &str, activation: u64) -> bool {
    let st = session::load_state(base);
    st.activation == activation && st.active_session.as_deref() == Some(id)
}

/// Synthesise chunks `from..` of `m` and feed them to the player. Returns
/// quietly as soon as the activation it started under is over (another item,
/// a stop, or a new start of this same session), so a replaced loop neither
/// keeps synthesising nor appends to the playlist of what replaced it.
#[cfg(test)]
fn synth_tail(
    base: &Path,
    mpv: &Mpv,
    engine: &mut dyn Synth,
    m: &session::Manifest,
    from: usize,
    replace_first: bool,
) -> Result<()> {
    let activation = session::load_state(base).activation;
    synth_tail_bound(base, mpv, engine, m, from, replace_first, activation, &mut || {})
}

/// `synth_tail` bound to the given `activation` instead of the one current
/// when it starts. `loaded` is called after each chunk is handed to the player.
#[allow(clippy::too_many_arguments)]
fn synth_tail_bound(
    base: &Path,
    mpv: &Mpv,
    engine: &mut dyn Synth,
    m: &session::Manifest,
    from: usize,
    replace_first: bool,
    activation: u64,
    loaded: &mut dyn FnMut(),
) -> Result<()> {
    for i in from..m.chunks.len() {
        if !still_current(base, &m.id, activation) {
            return Ok(());
        }
        let wav = m.chunk_path(base, i);
        if !wav.exists() {
            engine::synth_into_place(engine, &m.chunks[i], &wav)?;
        }
        // Durations are a convenience for time-left; never stop speaking over them.
        if let Ok(secs) = crate::wav::wav_duration_secs(&wav) {
            let _ = session::record_duration(base, m, i, secs);
        }
        if !still_current(base, &m.id, activation) {
            return Ok(());
        }
        let mode = if i == from && replace_first { "replace" } else { "append-play" };
        mpv.loadfile(&wav, mode)?;
        loaded();
    }
    Ok(())
}

/// Stop playback and forget the active item. The ids are cleared so a
/// synthesis loop still running cannot restart an idle player.
pub fn stop(base: &Path) -> Result<()> {
    match Mpv::connect() {
        Ok(mpv) => stop_at(base, &mpv),
        Err(_) => clear_active(base),
    }
}

/// `stop` with the player given. The player is stopped even when the
/// state cannot be saved, so a full disk never leaves audio playing; the
/// first error is returned.
pub fn stop_at(base: &Path, mpv: &Mpv) -> Result<()> {
    let _ = save_interrupt_resume(base, mpv);
    let cleared = clear_active(base);
    let stopped = mpv.stop();
    cleared.and(stopped)
}

/// Forget the active item (session and shelf) in the saved state.
fn clear_active(base: &Path) -> Result<()> {
    session::update_state(base, |st| session::activate(st, None, None))
}

/// Toggle pause. When that leaves the player paused, save the place so a
/// paused item is never lost; when it leaves a session playing, drop that
/// session's saved place, which playing on makes stale.
pub fn toggle(base: &Path) -> Result<()> {
    let mpv = Mpv::connect()?;
    mpv.toggle()?;
    match mpv.get_prop("pause").ok().and_then(|v| v.as_bool()) {
        Some(paused) => after_toggle(base, &mpv, paused),
        None => Ok(()),
    }
}

/// The state change after a pause toggle. `mpv` is only used when paused.
/// Shelf positions are kept on unpause.
fn after_toggle(base: &Path, mpv: &Mpv, paused: bool) -> Result<()> {
    if paused {
        return save_position(base, mpv);
    }
    session::update_state(base, |st| {
        if let Some(id) = st.active_session.clone() {
            st.resume.retain(|r| r.session != id);
        }
    })
}

/// The active item played to its end: forget its place and the active ids,
/// whatever the active item is. Prefer `mark_finished_if`, which checks that
/// the item that ended is still the active one.
#[cfg(test)]
fn mark_finished(base: &Path) -> Result<()> {
    session::update_state(base, finish_active)
}

/// `mark_finished`, but only while the active item is still `session` or
/// `shelf` in activation `activation` (the item seen ending). Returns
/// whether it was; otherwise nothing changes, so an item started meanwhile
/// is neither stopped in the state nor loses its place.
pub fn mark_finished_if(
    base: &Path,
    activation: u64,
    session: Option<&str>,
    shelf: Option<&str>,
) -> Result<bool> {
    session::update_state(base, |st| {
        let same = st.activation == activation
            && st.active_session.as_deref() == session
            && st.active_shelf.as_deref() == shelf;
        if same {
            finish_active(st);
        }
        same
    })
}

/// Forget the active item's place and the active ids. A session heard to
/// its end leaves nothing to pick up in the shelf item it was saved as, so
/// that opens from the top.
fn finish_active(st: &mut session::State) {
    if let Some(slug) = st.active_shelf.clone() {
        st.shelf_resume.remove(&slug);
        st.shelf_resume_at.remove(&slug);
    }
    if let Some(id) = st.active_session.clone() {
        st.resume.retain(|r| r.session != id);
        if let Some(copy) = st.on_shelf.get(&id) {
            st.shelf_start.remove(&copy.slug);
        }
    }
    session::activate(st, None, None);
}

/// Give a session a resume point, replacing any it has: the desk's Listen
/// again starts one from the top this way.
pub fn restore_resume(base: &Path, rp: ResumePoint) -> Result<()> {
    session::update_state(base, |st| {
        st.resume.retain(|r| r.session != rp.session);
        st.resume.push(rp);
    })
}

/// `save_position`, then forget the active shelf item: used when something
/// else is about to replace it.
pub fn save_interrupt_resume(base: &Path, mpv: &Mpv) -> Result<()> {
    save_position(base, mpv)?;
    session::update_state(base, |st| {
        if st.active_shelf.is_some() {
            let s = st.active_session.clone();
            session::activate(st, s, None);
        }
    })
}

/// If the active item is a shelf item or a kokoro-tier (long-form) session,
/// record where playback is, stamped with the time, so it can be resumed.
///
/// The player is read first, with no lock held; the state is then changed
/// in one locked update with no player call inside it. If the active item,
/// its activation or its playlist offset changed while the player was being
/// read, the place read belongs to something else, and nothing is written.
/// Nothing is written either unless the player's current file belongs to
/// the active item (the state switches before the player does, so for a
/// moment they can disagree), or if that file cannot be read.
pub fn save_position(base: &Path, mpv: &Mpv) -> Result<()> {
    let seen = session::load_state(base);
    if let Some(slug) = seen.active_shelf.clone() {
        let Some(secs) = shelf_position(base, mpv, &slug).filter(|s| *s > 1.0) else {
            return Ok(());
        };
        return session::update_state(base, |st| {
            if same_item(&seen, st) {
                st.shelf_resume.insert(slug.clone(), secs);
                st.shelf_resume_at.insert(slug, session::now_epoch());
            }
        });
    }
    let Some(active) = seen.active_session.clone() else {
        return Ok(());
    };
    let Ok(m) = session::load_manifest(base, &active) else {
        return session::update_state(base, |st| {
            if same_item(&seen, st) {
                session::activate(st, None, None);
            }
        });
    };
    if m.engine != "kokoro" {
        return Ok(());
    }
    let Some((chunk_idx, secs)) = session_position(base, mpv, &seen, &m) else {
        return Ok(());
    };
    session::update_state(base, |st| {
        if !same_item(&seen, st) {
            return;
        }
        // A place already there has the title a rename may just have given.
        let old = st.resume.iter().position(|r| r.session == active).map(|i| st.resume.remove(i));
        st.resume.push(ResumePoint {
            session: active,
            chunk_idx,
            secs,
            title: old.map_or(m.title, |r| r.title),
            saved_at: session::now_epoch(),
        });
    })
}

/// The paragraph of session `m`, and the seconds into it, that the player
/// is at; `None` when what it plays is not this session. `st` is the state
/// in which the session is active.
pub(crate) fn session_position(base: &Path, mpv: &Mpv, st: &session::State, m: &session::Manifest) -> Option<(usize, f64)> {
    // The file is read before the position, so a switch in between shows as
    // a mismatch.
    if playing_file(mpv)?.parent() != Some(real_path(m.dir(base)).as_path()) {
        return None;
    }
    let pos = mpv.get_prop("playlist-pos").ok().and_then(|v| v.as_i64()).filter(|p| *p >= 0)?;
    Some((st.active_offset + pos as usize, time_pos(mpv)))
}

/// The seconds the player is into shelf item `slug`, if that is what it plays.
pub(crate) fn shelf_position(base: &Path, mpv: &Mpv, slug: &str) -> Option<f64> {
    let ogg = real_path(crate::shelf::shelf_dir(base).join(format!("{slug}.ogg")));
    (playing_file(mpv)? == ogg).then(|| time_pos(mpv))
}

fn playing_file(mpv: &Mpv) -> Option<std::path::PathBuf> {
    mpv.get_prop("path").ok().and_then(|v| v.as_str().map(real_path))
}

fn time_pos(mpv: &Mpv) -> f64 {
    mpv.get_prop("time-pos").ok().and_then(|v| v.as_f64()).unwrap_or(0.0)
}

/// `p` as the real file it names where it (or its folder) exists, so two
/// spellings of one file compare equal.
fn real_path(p: impl AsRef<Path>) -> std::path::PathBuf {
    let p = p.as_ref();
    if let Ok(real) = std::fs::canonicalize(p) {
        return real;
    }
    match (p.parent().and_then(|d| std::fs::canonicalize(d).ok()), p.file_name()) {
        (Some(dir), Some(name)) => dir.join(name),
        _ => p.to_path_buf(),
    }
}

/// Whether two states name the same active item in the same activation,
/// with the same playlist offset.
fn same_item(a: &session::State, b: &session::State) -> bool {
    a.activation == b.activation
        && a.active_session == b.active_session
        && a.active_shelf == b.active_shelf
        && a.active_offset == b.active_offset
}

pub fn speak(base: &Path, ings: Vec<Ingested>, opts: &SpeakOpts, cfg: &Config) -> Result<()> {
    let paras: Vec<String> = ings.iter().flat_map(|i| i.paragraphs.clone()).collect();
    let kinds: Vec<ParaKind> = ings.iter().flat_map(|i| i.kinds.clone()).collect();
    if paras.is_empty() {
        bail!("nothing to speak");
    }
    if !engine::engine_available(base) {
        bail!("no TTS engine available, run: ear-cli setup (and install piper)");
    }
    let title = ings[0].title.clone();
    let source = ings
        .iter()
        .map(|i| i.source_desc.clone())
        .collect::<Vec<_>>()
        .join(", ");
    let total: usize = paras.iter().map(|p| p.chars().count()).sum();
    let wanted = pick_tier(total, cfg.threshold_chars, opts.force);
    let piper_ok = engine::piper_usable(cfg);
    let tier = engine::effective_tier(wanted, piper_ok, engine::kokoro_usable(base));
    let voice = engine::voice_for(wanted, tier, opts.voice.as_deref());

    let mpv = Mpv::connect_or_spawn()?;
    let _ = save_interrupt_resume(base, &mpv);
    // Retire whatever was playing before touching the player, so its loop
    // stops instead of feeding the new playlist.
    let ours = session::update_state(base, |st| {
        session::activate(st, None, None);
        st.activation
    })?;
    let _ = mpv.stop();
    let _ = mpv.set_speed(cfg.default_speed);
    let _ = mpv.unpause();

    let result = match tier {
        Tier::Fast => {
            let mut piper = engine::piper_engine(cfg, voice);
            speak_on(base, &mpv, &mut piper, None, &paras, &kinds, &title, &source, ours)
        }
        Tier::Rich => {
            let mut kokoro = engine::kokoro_engine(cfg, voice);
            let mut piper = engine::piper_engine(cfg, None);
            let fallback = if engine::falls_back(tier, piper_ok) { Some(&mut piper as &mut dyn Synth) } else { None };
            speak_on(base, &mpv, &mut kokoro, fallback, &paras, &kinds, &title, &source, ours)
        }
    };
    let _ = session::prune_sessions(base, cfg.max_sessions);
    result
}

/// The synthesis half of `speak`, once the player is ready and whatever
/// played before was retired in activation `ours`: start a session with
/// `primary` and feed the player; if that fails and a `fallback` is given,
/// start again with it, unless another item started meanwhile.
///
/// If it fails before any chunk reached the player and its start is still
/// the active item, the active item is cleared, so a failed listen does not
/// stay "getting ready". Once a chunk was loaded the item is left: the
/// player may still be playing it.
#[allow(clippy::too_many_arguments)]
fn speak_on(
    base: &Path,
    mpv: &Mpv,
    primary: &mut dyn Synth,
    fallback: Option<&mut dyn Synth>,
    paras: &[String],
    kinds: &[ParaKind],
    title: &str,
    source: &str,
    mut ours: u64,
) -> Result<()> {
    let mut loaded = false;
    let first = match start_session(base, &*primary, paras, kinds, title, source, None) {
        Ok(started) => {
            let (m, a) = started.expect("an unconditional start always starts");
            ours = a;
            synth_tail_bound(base, mpv, primary, &m, 0, true, a, &mut || loaded = true)
        }
        Err(e) => Err(e),
    };
    let result = match (first, fallback) {
        (Ok(()), _) => Ok(()),
        (Err(e), None) => Err(e),
        (Err(e), Some(fallback)) => {
            let first = primary.name();
            // Fall back only if nothing else was started meanwhile; the
            // check and the start are one locked update.
            match start_session(base, &*fallback, paras, kinds, title, source, Some(ours)) {
                Ok(Some((m, a))) => {
                    eprintln!("ear-cli: {first} failed ({e}); falling back to {}", fallback.name());
                    ours = a;
                    synth_tail_bound(base, mpv, fallback, &m, 0, true, a, &mut || loaded = true)
                }
                Ok(None) => {
                    eprintln!("ear-cli: {first} failed ({e}); not falling back, another item is playing");
                    Ok(())
                }
                Err(e2) => {
                    eprintln!("ear-cli: {first} failed ({e}); falling back to {}", fallback.name());
                    Err(e2)
                }
            }
        }
    };
    if result.is_err() && !loaded {
        // The listen's own error is the one to report, not this one's.
        let _ = session::update_state(base, |st| {
            if st.activation == ours {
                session::activate(st, None, None);
            }
        });
    }
    result
}

pub fn resume(base: &Path, cfg: &Config) -> Result<()> {
    let st = session::load_state(base);
    let Some(rp) = latest_resume(&st).cloned() else {
        bail!("nothing to resume");
    };
    let r = resume_session(base, cfg, &rp.session)?;
    if let Some(from) = r.missing_from {
        continue_session(base, cfg, &rp.session, from, r.activation)?;
    }
    Ok(())
}

/// The most recently saved resume point; on equal times, the later one in the list.
fn latest_resume(st: &session::State) -> Option<&ResumePoint> {
    // max_by_key returns the last of equal maxima.
    st.resume.iter().max_by_key(|r| r.saved_at)
}

/// What a resume did: where audio is still missing, and the activation it
/// established, which `continue_session` binds its loop to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Resumed {
    /// First chunk index (at or after the saved paragraph) still lacking
    /// audio, or `None` when everything from the saved paragraph on exists.
    pub missing_from: Option<usize>,
    pub activation: u64,
}

/// Resume a saved point: play the chunks that already exist.
pub fn resume_session(base: &Path, cfg: &Config, session_id: &str) -> Result<Resumed> {
    let mpv = Mpv::connect_or_spawn()?;
    resume_session_at(base, cfg, &mpv, session_id)
}

fn resume_session_at(
    base: &Path,
    cfg: &Config,
    mpv: &Mpv,
    session_id: &str,
) -> Result<Resumed> {
    // Read the point before saving the interrupted item, which may be this
    // same session and would overwrite it.
    let Some(rp) = session::load_state(base)
        .resume
        .iter()
        .find(|r| r.session == session_id)
        .cloned()
    else {
        bail!("no resume point for that session");
    };
    let m = session::load_manifest(base, &rp.session)?;
    let _ = save_interrupt_resume(base, mpv);
    // Switch the active item before touching the player, so the old item's
    // loop stops instead of appending to the resumed playlist.
    let activation = session::update_state(base, |st| {
        session::activate(st, Some(rp.session.clone()), None);
        st.active_offset = rp.chunk_idx;
        st.activation
    })?;
    let _ = mpv.stop();
    let _ = mpv.set_speed(cfg.default_speed);
    let _ = mpv.unpause();
    let mut next = rp.chunk_idx;
    while next < m.chunks.len() && m.chunk_path(base, next).exists() {
        // Another item took over: what is left is not its audio.
        if !still_current(base, &rp.session, activation) {
            break;
        }
        let mode = if next == rp.chunk_idx { "replace" } else { "append" };
        mpv.loadfile(&m.chunk_path(base, next), mode)?;
        next += 1;
    }
    // The place is this session's: an item that took over is not moved to it.
    if next > rp.chunk_idx && rp.secs > 1.0 && still_current(base, &rp.session, activation) {
        let _ = mpv.seek_absolute(rp.secs);
    }
    // Once audio is playing, the point is redundant. With nothing loaded yet,
    // keep the point resumed from (not one the interrupt may have saved), so
    // a failed or killed continue_session loses nothing. If another item took
    // over while the player was loading, the place is that item's business
    // now (its start may just have saved this session's place): leave it.
    session::update_state(base, |st| {
        if st.activation != activation {
            return;
        }
        st.resume.retain(|r| r.session != rp.session);
        if next == rp.chunk_idx {
            st.resume.push(rp.clone());
        }
    })?;
    println!("resuming: {} (paragraph {})", rp.title, rp.chunk_idx + 1);
    Ok(Resumed { missing_from: (next < m.chunks.len()).then_some(next), activation })
}

/// Synthesise and play the chunks of a resumed session from `from` on.
/// Blocking; pair it with `resume_session`, passing its `activation`: the
/// loop belongs to that activation and does nothing once another has begun.
pub fn continue_session(
    base: &Path,
    cfg: &Config,
    session_id: &str,
    from: usize,
    activation: u64,
) -> Result<()> {
    if session::load_state(base).activation != activation {
        return Ok(());
    }
    let m = session::load_manifest(base, session_id)?;
    let mpv = Mpv::connect_or_spawn()?;
    let mut engine: Box<dyn Synth> = if m.engine == "piper" {
        Box::new(engine::piper_engine(cfg, Some(&m.voice)))
    } else {
        Box::new(engine::kokoro_engine(cfg, Some(&m.voice)))
    };
    continue_session_at(base, &mpv, engine.as_mut(), &m, from, activation)
}

/// `continue_session` with the player and engine given. When nothing was
/// loaded by the resume (`from` is the resumed paragraph), the first chunk
/// replaces the playlist; otherwise it is appended after what is there. Once
/// the first chunk is loaded, the session's resume point is dropped, unless
/// the activation has moved on by then.
fn continue_session_at(
    base: &Path,
    mpv: &Mpv,
    engine: &mut dyn Synth,
    m: &session::Manifest,
    from: usize,
    activation: u64,
) -> Result<()> {
    let st = session::load_state(base);
    if st.activation != activation {
        return Ok(());
    }
    let mut dropped = false;
    synth_tail_bound(base, mpv, engine, m, from, from == st.active_offset, activation, &mut || {
        if !dropped {
            dropped = true;
            let _ = session::update_state(base, |st| {
                if st.activation == activation {
                    st.resume.retain(|r| r.session != m.id);
                }
            });
        }
    })
}

/// Jump playback to an absolute paragraph of the active session. Fast path:
/// the paragraph is in mpv's current playlist tail. Slow path (before the
/// resume offset): rebuild the playlist from that chunk.
pub fn seek_to_paragraph(
    base: &Path,
    mpv: &Mpv,
    m: &session::Manifest,
    idx: usize,
) -> Result<()> {
    if idx >= m.chunks.len() {
        bail!("paragraph {idx} out of range");
    }
    let seen = session::load_state(base);
    if seen.active_session.as_deref() != Some(m.id.as_str()) {
        bail!("session is not active");
    }
    if idx >= seen.active_offset {
        return mpv.playlist_play_index(idx - seen.active_offset);
    }
    for i in idx..m.chunks.len() {
        if !m.chunk_path(base, i).exists() {
            bail!("chunk audio missing: the session was cleaned up");
        }
    }
    // No stop first: `replace` swaps the playlist without passing through
    // idle, which on the last paragraph would read as the item ending.
    for i in idx..m.chunks.len() {
        mpv.loadfile(&m.chunk_path(base, i), if i == idx { "replace" } else { "append" })?;
    }
    let _ = mpv.unpause();
    // The new offset belongs to the playlist just built, so it is written
    // only if the session is still active in the same activation.
    session::update_state(base, |st| {
        if st.activation == seen.activation && st.active_session == seen.active_session {
            st.active_offset = idx;
        }
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::engine::{FakeSynth, Picky};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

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

    fn session_with_resume(dir: &Path, have_audio: &[usize], at: usize) -> session::Manifest {
        let chunks: Vec<String> = (0..5).map(|i| format!("p{i}")).collect();
        let m = session::new_session(dir, "Book", "s", "kokoro", "v", &chunks).unwrap();
        for i in have_audio {
            crate::engine::write_silence_wav(&m.chunk_path(dir, *i), 0.05).unwrap();
        }
        let mut st = session::load_state(dir);
        st.resume.push(ResumePoint { session: m.id.clone(), chunk_idx: at, secs: 0.0,
            title: "Book".into(), saved_at: 0 });
        session::save_state(dir, &st).unwrap();
        m
    }

    #[test]
    fn resume_loads_what_exists_and_reports_first_missing() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let m = session_with_resume(dir.path(), &[0, 1, 2], 1);
        let out = resume_session_at(dir.path(), &Config::default(), &Mpv::at(sock), &m.id).unwrap();
        assert_eq!(out.missing_from, Some(3));
        assert_eq!(out.activation, session::load_state(dir.path()).activation);
        let cmds: Vec<String> = rx.try_iter().collect();
        assert_eq!(cmds.iter().filter(|c| c.contains("loadfile")).count(), 2); // chunks 1 and 2
        let st = session::load_state(dir.path());
        assert_eq!(st.active_session.as_deref(), Some(m.id.as_str()));
        assert_eq!(st.active_offset, 1);
        assert!(st.resume.is_empty());
    }

    #[test]
    fn resume_with_no_audio_at_all_reports_the_saved_paragraph() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let _rx = fake_mpv(&sock);
        let m = session_with_resume(dir.path(), &[], 2);
        let out = resume_session_at(dir.path(), &Config::default(), &Mpv::at(sock), &m.id).unwrap();
        assert_eq!(out.missing_from, Some(2));
        let st = session::load_state(dir.path());
        assert_eq!(st.resume.len(), 1, "nothing is playing yet, so the place is kept");
        assert_eq!(st.resume[0].chunk_idx, 2);
    }

    #[test]
    fn resume_with_all_audio_reports_none() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let _rx = fake_mpv(&sock);
        let m = session_with_resume(dir.path(), &[0, 1, 2, 3, 4], 3);
        assert_eq!(resume_session_at(dir.path(), &Config::default(), &Mpv::at(sock), &m.id).unwrap().missing_from, None);
    }

    #[test]
    fn synth_tail_fills_in_the_missing_chunks_only() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let _rx = fake_mpv(&sock);
        let m = session_with_resume(dir.path(), &[0, 1, 2], 1);
        let mut st = session::load_state(dir.path());
        st.active_session = Some(m.id.clone());
        session::save_state(dir.path(), &st).unwrap();
        let mut fake = FakeSynth::new();
        synth_tail(dir.path(), &Mpv::at(sock), &mut fake, &m, 3, false).unwrap();
        assert_eq!(fake.texts, vec!["p3", "p4"]);
    }

    #[test]
    fn run_session_synthesizes_all_and_feeds_mpv() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let mut fake = FakeSynth::new();
        let paras = vec!["first".to_string(), "second".to_string()];

        let id = run_session(dir.path(), &mpv, &mut fake, &paras, &[], "T", "test").unwrap();

        assert_eq!(fake.texts, vec!["first", "second"]);
        let m = session::load_manifest(dir.path(), &id).unwrap();
        assert!(m.chunk_path(dir.path(), 0).exists());
        assert!(m.chunk_path(dir.path(), 1).exists());
        let durs = session::load_durations(dir.path(), &m);
        assert!(durs.iter().all(|d| d.is_some_and(|s| s > 0.0)));
        let c1 = rx.recv().unwrap();
        assert!(c1.contains("replace"));
        let c2 = rx.recv().unwrap();
        assert!(c2.contains("append-play"));
        let st = session::load_state(dir.path());
        assert_eq!(st.active_session.as_deref(), Some(id.as_str()));
    }

    /// Synth that makes another session active after its first chunk.
    struct Hijack { base: std::path::PathBuf, n: usize }
    impl Synth for Hijack {
        fn name(&self) -> &'static str { "kokoro" }
        fn voice(&self) -> &str { "v" }
        fn synth_chunk(&mut self, _t: &str, out: &Path) -> Result<()> {
            self.n += 1;
            crate::engine::write_silence_wav(out, 0.05)?;
            let mut st = session::load_state(&self.base);
            session::activate(&mut st, Some("someone-else".into()), None);
            session::save_state(&self.base, &st)
        }
    }

    #[test]
    fn replaced_session_stops_synthesising_and_does_not_feed_mpv() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let mut eng = Hijack { base: dir.path().into(), n: 0 };
        let paras: Vec<String> = vec!["one".into(), "two".into(), "three".into()];
        run_session(dir.path(), &mpv, &mut eng, &paras, &[], "T", "test").unwrap();
        assert_eq!(eng.n, 1, "stopped after the chunk during which it was replaced");
        assert!(rx.try_recv().is_err(), "nothing was loaded into the player");
    }

    #[test]
    fn stop_clears_active_ids_and_keeps_a_resume_point() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let _rx = fake_mpv(&sock);
        // fake_mpv answers every get_property with null, so no position is read;
        // the point of this test is the state transition.
        let mut st = session::load_state(dir.path());
        st.active_session = Some("s1".into());
        st.active_shelf = None;
        session::save_state(dir.path(), &st).unwrap();
        stop_at(dir.path(), &Mpv::at(sock)).unwrap();
        let st = session::load_state(dir.path());
        assert!(st.active_session.is_none() && st.active_shelf.is_none());
    }

    #[test]
    fn stop_stops_the_player_even_when_the_state_cannot_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        // A data folder that is a file: nothing can be locked or saved there.
        let base = dir.path().join("not-a-folder");
        std::fs::write(&base, b"").unwrap();
        assert!(stop_at(&base, &Mpv::at(sock)).is_err(), "the save error is still returned");
        assert!(rx.try_iter().any(|c| c.contains("\"stop\"")), "the player was stopped");
    }

    #[test]
    fn synth_failure_bubbles_up() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let _rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let mut fake = FakeSynth { fail_on: Some(1), ..FakeSynth::new() };
        let paras = vec!["a".to_string(), "b".to_string()];
        assert!(run_session(dir.path(), &mpv, &mut fake, &paras, &[], "T", "t").is_err());
    }

    #[test]
    fn a_listen_carries_on_past_paragraphs_the_voice_cannot_speak() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let hash = "f".repeat(60);
        let long = "a long paragraph with nothing in it to stop at anywhere";
        // Four in a row: a list of hashes must not end the item either.
        let paras: Vec<String> = ["first", long, &hash, &hash, &hash, &hash, "last"].map(String::from).to_vec();
        let mut eng = Picky { budget: 40, refuses: "\0", spoke: vec![] };
        let id = run_session(dir.path(), &Mpv::at(sock), &mut eng, &paras, &[], "T", "t").unwrap();
        assert_eq!(eng.spoke.last().map(String::as_str), Some("last"));
        let m = session::load_manifest(dir.path(), &id).unwrap();
        assert_eq!(m.chunks, paras, "the text is untouched");
        let secs: Vec<f64> = session::load_durations(dir.path(), &m).into_iter().map(Option::unwrap).collect();
        let want = [0.05, 0.1, 0.4, 0.4, 0.4, 0.4, 0.05];
        assert!(secs.iter().zip(want).all(|(s, w)| (s - w).abs() < 0.002), "{secs:?}");
        assert_eq!(rx.try_iter().filter(|c| c.contains("loadfile")).count(), 7, "one file for each paragraph");
    }

    #[test]
    fn a_resume_carries_on_past_a_paragraph_the_voice_cannot_speak() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let _rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let m = session_with_resume(dir.path(), &[0, 1, 2], 1);
        let r = resume_session_at(dir.path(), &Config::default(), &mpv, &m.id).unwrap();
        let mut eng = Picky { budget: 40, refuses: "p3", spoke: vec![] };
        continue_session_at(dir.path(), &mpv, &mut eng, &m, r.missing_from.unwrap(), r.activation).unwrap();
        assert_eq!(eng.spoke.last().map(String::as_str), Some("p4"));
        assert!((crate::wav::wav_duration_secs(&m.chunk_path(dir.path(), 3)).unwrap() - 0.4).abs() < 0.002);
    }

    #[test]
    fn a_voice_that_can_speak_nothing_still_stops_the_listen() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let mut eng = Picky { budget: 0, refuses: "\0", spoke: vec![] };
        let paras = vec!["a".to_string(), "b".to_string()];
        assert!(run_session(dir.path(), &Mpv::at(sock), &mut eng, &paras, &[], "T", "t").is_err());
        assert!(rx.try_recv().is_err(), "no silence was handed to the player");
    }

    /// Retires whatever is active, as `speak` does, returning the activation.
    fn retire_all(base: &Path) -> u64 {
        session::update_state(base, |st| {
            session::activate(st, None, None);
            st.activation
        })
        .unwrap()
    }

    #[test]
    fn a_listen_that_fails_before_any_audio_does_not_stay_active() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let mut kokoro = FakeSynth { fail_on: Some(0), ..FakeSynth::new() };
        let mut piper = FakeSynth { fail_on: Some(0), ..FakeSynth::new() };
        let paras = vec!["a".to_string(), "b".to_string()];
        let ours = retire_all(dir.path());
        let r = speak_on(dir.path(), &mpv, &mut kokoro, Some(&mut piper), &paras, &[], "T", "t", ours);
        assert!(r.is_err());
        assert!(rx.try_recv().is_err(), "nothing reached the player");
        let st = session::load_state(dir.path());
        assert_eq!(st.active_session, None, "a start that never made a sound is not left active");
    }

    #[test]
    fn a_listen_that_fails_after_audio_was_loaded_stays_active() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let _rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let mut piper = FakeSynth { fail_on: Some(1), ..FakeSynth::new() };
        let paras = vec!["a".to_string(), "b".to_string()];
        let ours = retire_all(dir.path());
        assert!(speak_on(dir.path(), &mpv, &mut piper, None, &paras, &[], "T", "t", ours).is_err());
        let st = session::load_state(dir.path());
        assert!(st.active_session.is_some(), "the player may still be playing what was loaded");
    }

    /// Synth that makes another session active, then fails.
    struct HijackThenFail { base: std::path::PathBuf }
    impl Synth for HijackThenFail {
        fn name(&self) -> &'static str { "piper" }
        fn voice(&self) -> &str { "v" }
        fn synth_chunk(&mut self, _t: &str, _out: &Path) -> Result<()> {
            session::update_state(&self.base, |st| session::activate(st, Some("someone-else".into()), None))?;
            bail!("no voice")
        }
    }

    #[test]
    fn a_failed_listen_leaves_an_item_started_meanwhile_alone() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let _rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let mut eng = HijackThenFail { base: dir.path().into() };
        let paras = vec!["a".to_string()];
        let ours = retire_all(dir.path());
        assert!(speak_on(dir.path(), &mpv, &mut eng, None, &paras, &[], "T", "t", ours).is_err());
        let st = session::load_state(dir.path());
        assert_eq!(st.active_session.as_deref(), Some("someone-else"));
    }

    /// The reply to a `path` request: the file the player is playing.
    fn path_reply(path: &Path) -> String {
        format!("{{\"error\":\"success\",\"data\":{}}}\n", serde_json::to_string(path.to_str().unwrap()).unwrap())
    }

    /// Fake mpv that answers get_property with data (playlist-pos=2,
    /// time-pos=3.5, path=`path`) and success for everything else. Returns
    /// the commands it was sent, in order.
    pub(crate) fn fake_mpv_with_props(sock: &Path, path: &Path) -> mpsc::Receiver<String> {
        let (tx, rx) = mpsc::channel();
        let path = path_reply(path);
        let listener = UnixListener::bind(sock).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() && !line.is_empty() {
                    let reply = if line.contains("playlist-pos") {
                        "{\"error\":\"success\",\"data\":2}\n"
                    } else if line.contains("time-pos") {
                        "{\"error\":\"success\",\"data\":3.5}\n"
                    } else if line.contains("\"path\"") {
                        &path
                    } else {
                        "{\"error\":\"success\",\"data\":null}\n"
                    };
                    let _ = tx.send(line.trim().to_string());
                    let mut s = stream;
                    s.write_all(reply.as_bytes()).unwrap();
                }
            }
        });
        rx
    }

    #[test]
    fn a_save_keeps_the_title_a_rename_just_gave() {
        let dir = tempfile::tempdir().unwrap();
        let m = session::new_session(dir.path(), "Old", "s", "kokoro", "v", &["a".into(), "b".into(), "c".into()]).unwrap();
        let sock = dir.path().join("mpv.sock");
        fake_mpv_with_props(&sock, &m.chunk_path(dir.path(), 2));
        session::update_state(dir.path(), |st| {
            session::activate(st, Some(m.id.clone()), None);
            st.resume.push(ResumePoint { session: m.id.clone(), chunk_idx: 0, secs: 0.0, title: "New".into(), saved_at: 1 });
        })
        .unwrap();
        save_position(dir.path(), &Mpv::at(sock)).unwrap();
        let st = session::load_state(dir.path());
        assert_eq!((st.resume.len(), st.resume[0].title.as_str(), st.resume[0].chunk_idx), (1, "New", 2));
    }

    #[test]
    fn seek_forward_uses_playlist_index() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let chunks: Vec<String> = (0..5).map(|i| format!("p{i}")).collect();
        let m = session::new_session(dir.path(), "T", "s", "kokoro", "v", &chunks).unwrap();
        let mut st = session::load_state(dir.path());
        st.active_session = Some(m.id.clone());
        session::save_state(dir.path(), &st).unwrap();
        seek_to_paragraph(dir.path(), &mpv, &m, 3).unwrap();
        assert!(rx.recv().unwrap().contains("playlist-play-index"));
    }

    #[test]
    fn seek_before_offset_rebuilds_playlist() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let chunks: Vec<String> = (0..5).map(|i| format!("p{i}")).collect();
        let m = session::new_session(dir.path(), "T", "s", "kokoro", "v", &chunks).unwrap();
        for i in 0..5 {
            crate::engine::write_silence_wav(&m.chunk_path(dir.path(), i), 0.05).unwrap();
        }
        let mut st = session::load_state(dir.path());
        st.active_session = Some(m.id.clone());
        st.active_offset = 3;
        session::save_state(dir.path(), &st).unwrap();
        seek_to_paragraph(dir.path(), &mpv, &m, 1).unwrap();
        let sent: Vec<String> = rx.try_iter().collect();
        // Straight to the new playlist: a stop first would pass through
        // idle, which on the last paragraph reads as the item ending.
        assert!(sent[0].contains("loadfile") && sent[0].contains("replace"), "{sent:?}");
        assert!(!sent.iter().any(|c| c.contains("\"stop\"")), "{sent:?}");
        assert_eq!(session::load_state(dir.path()).active_offset, 1);
    }

    #[test]
    fn mark_finished_forgets_the_place_and_the_active_item() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = session::load_state(dir.path());
        st.active_shelf = Some("book".into());
        st.shelf_resume.insert("book".into(), 99.0);
        st.shelf_resume_at.insert("book".into(), 5);
        st.resume.push(ResumePoint { session: "other".into(), chunk_idx: 1, secs: 0.0,
            title: "O".into(), saved_at: 1 });
        session::save_state(dir.path(), &st).unwrap();
        mark_finished(dir.path()).unwrap();
        let st = session::load_state(dir.path());
        assert!(st.active_shelf.is_none() && st.active_session.is_none());
        assert!(!st.shelf_resume.contains_key("book") && !st.shelf_resume_at.contains_key("book"));
        assert_eq!(st.resume.len(), 1, "other items keep their place");
    }

    #[test]
    fn restore_resume_replaces_any_point_for_the_same_session() {
        let dir = tempfile::tempdir().unwrap();
        let rp = |idx| ResumePoint { session: "s1".into(), chunk_idx: idx, secs: 0.0,
            title: "T".into(), saved_at: 7 };
        restore_resume(dir.path(), rp(2)).unwrap();
        restore_resume(dir.path(), rp(4)).unwrap();
        let st = session::load_state(dir.path());
        assert_eq!(st.resume.len(), 1);
        assert_eq!(st.resume[0].chunk_idx, 4);
    }

    #[test]
    fn stop_without_a_player_still_clears_the_active_item() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = session::load_state(dir.path());
        st.active_session = Some("s1".into());
        st.active_shelf = Some("book".into());
        session::save_state(dir.path(), &st).unwrap();
        clear_active(dir.path()).unwrap();
        let st = session::load_state(dir.path());
        assert!(st.active_session.is_none() && st.active_shelf.is_none());
    }

    #[test]
    fn interrupt_saves_shelf_position() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        fake_mpv_with_props(&sock, &dir.path().join("shelf/crypto.ogg"));
        let mpv = Mpv::at(sock);
        let mut st = session::load_state(dir.path());
        st.active_shelf = Some("crypto".into());
        session::save_state(dir.path(), &st).unwrap();
        save_interrupt_resume(dir.path(), &mpv).unwrap();
        let st = session::load_state(dir.path());
        assert!(st.active_shelf.is_none());
        assert!((st.shelf_resume["crypto"] - 3.5).abs() < 1e-9);
    }

    #[test]
    fn a_shelf_place_is_saved_only_while_the_player_plays_that_item() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("shelf")).unwrap();
        for f in ["book.ogg", "other.ogg"] {
            std::fs::write(dir.path().join("shelf").join(f), b"x").unwrap();
        }
        session::update_state(dir.path(), |st| session::activate(st, None, Some("book".into()))).unwrap();
        // The state already names "book" but the player still plays "other".
        let sock = dir.path().join("mpv.sock");
        fake_mpv_with_props(&sock, &dir.path().join("shelf/other.ogg"));
        save_position(dir.path(), &Mpv::at(sock)).unwrap();
        assert!(session::load_state(dir.path()).shelf_resume.is_empty(), "nothing saved");
        // The same file under another spelling counts as the item.
        let sock = dir.path().join("mpv2.sock");
        fake_mpv_with_props(&sock, &dir.path().join("shelf/../shelf/book.ogg"));
        save_position(dir.path(), &Mpv::at(sock)).unwrap();
        assert_eq!(session::load_state(dir.path()).shelf_resume["book"], 3.5);
    }

    #[test]
    fn a_session_place_is_saved_only_while_the_player_plays_that_session() {
        let dir = tempfile::tempdir().unwrap();
        let chunks: Vec<String> = (0..5).map(|i| format!("p{i}")).collect();
        let a = session::new_session(dir.path(), "A", "s", "kokoro", "v", &chunks).unwrap();
        let b = session::new_session(dir.path(), "B", "s", "kokoro", "v", &chunks).unwrap();
        session::update_state(dir.path(), |st| session::activate(st, Some(b.id.clone()), None)).unwrap();
        let sock = dir.path().join("mpv.sock");
        fake_mpv_with_props(&sock, &a.chunk_path(dir.path(), 2));
        save_position(dir.path(), &Mpv::at(sock)).unwrap();
        assert!(session::load_state(dir.path()).resume.is_empty(), "the player still plays A");
        let sock = dir.path().join("mpv2.sock");
        fake_mpv_with_props(&sock, &b.chunk_path(dir.path(), 2));
        save_position(dir.path(), &Mpv::at(sock)).unwrap();
        let st = session::load_state(dir.path());
        assert_eq!((st.resume.len(), st.resume[0].session.as_str(), st.resume[0].chunk_idx), (1, b.id.as_str(), 2));
    }

    #[test]
    fn interrupt_resume_offsets_by_active_offset() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let chunks: Vec<String> = (0..17).map(|i| format!("p{i}")).collect();
        let m = session::new_session(dir.path(), "T", "s", "kokoro", "v", &chunks).unwrap();
        fake_mpv_with_props(&sock, &m.chunk_path(dir.path(), 12));
        let mpv = Mpv::at(sock);
        let mut st = session::load_state(dir.path());
        st.active_session = Some(m.id.clone());
        st.active_offset = 10; // playlist holds chunks 10..17 after a resume
        session::save_state(dir.path(), &st).unwrap();

        save_interrupt_resume(dir.path(), &mpv).unwrap();

        let st = session::load_state(dir.path());
        assert_eq!(st.resume.len(), 1);
        assert_eq!(st.resume[0].chunk_idx, 12); // offset 10 + playlist-pos 2
        assert!((st.resume[0].secs - 3.5).abs() < 1e-9);
    }

    /// Fake mpv like `fake_mpv_with_props` that, when asked for `time-pos`,
    /// first runs `meanwhile`: something else changing the state while the
    /// player is being read.
    fn fake_mpv_meanwhile(sock: &Path, path: &Path, meanwhile: impl Fn() + Send + 'static) {
        let path = path_reply(path);
        let listener = UnixListener::bind(sock).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() && !line.is_empty() {
                    let reply = if line.contains("playlist-pos") {
                        "{\"error\":\"success\",\"data\":2}\n"
                    } else if line.contains("time-pos") {
                        meanwhile();
                        "{\"error\":\"success\",\"data\":3.5}\n"
                    } else if line.contains("\"path\"") {
                        &path
                    } else {
                        "{\"error\":\"success\",\"data\":null}\n"
                    };
                    let mut s = stream;
                    s.write_all(reply.as_bytes()).unwrap();
                }
            }
        });
    }

    #[test]
    fn a_shelf_place_is_not_saved_once_another_item_took_over() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let mut st = session::load_state(&base);
        session::activate(&mut st, None, Some("old".into()));
        session::save_state(&base, &st).unwrap();
        let sock = dir.path().join("mpv.sock");
        let b2 = base.clone();
        fake_mpv_meanwhile(&sock, &base.join("shelf/old.ogg"), move || {
            let mut st = session::load_state(&b2);
            session::activate(&mut st, None, Some("new".into()));
            session::save_state(&b2, &st).unwrap();
        });
        save_position(&base, &Mpv::at(sock)).unwrap();
        let st = session::load_state(&base);
        assert_eq!(st.active_shelf.as_deref(), Some("new"), "the switch stands");
        assert!(st.shelf_resume.is_empty(), "no place written for either item");
    }

    #[test]
    fn a_session_place_is_not_saved_once_another_item_took_over() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let chunks: Vec<String> = (0..5).map(|i| format!("p{i}")).collect();
        let a = session::new_session(&base, "A", "s", "kokoro", "v", &chunks).unwrap();
        let mut st = session::load_state(&base);
        session::activate(&mut st, Some(a.id.clone()), None);
        session::save_state(&base, &st).unwrap();
        let sock = dir.path().join("mpv.sock");
        let b2 = base.clone();
        fake_mpv_meanwhile(&sock, &a.chunk_path(&base, 2), move || {
            // the same session started again: a new activation
            let mut st = session::load_state(&b2);
            let id = st.active_session.clone();
            session::activate(&mut st, id, None);
            st.active_offset = 1;
            session::save_state(&b2, &st).unwrap();
        });
        let before = session::load_state(&base).activation;
        save_position(&base, &Mpv::at(sock)).unwrap();
        let st = session::load_state(&base);
        assert_eq!(st.activation, before + 1, "the new activation stands");
        assert_eq!(st.active_offset, 1);
        assert!(st.resume.is_empty(), "nothing written");
    }

    #[test]
    fn interrupt_resume_skips_non_kokoro() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let _rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        // active session with piper engine -> no resume point saved
        let m = session::new_session(dir.path(), "T", "s", "piper", "v", &["a".into()]).unwrap();
        let mut st = session::load_state(dir.path());
        st.active_session = Some(m.id);
        session::save_state(dir.path(), &st).unwrap();
        save_interrupt_resume(dir.path(), &mpv).unwrap();
        assert!(session::load_state(dir.path()).resume.is_empty());
    }

    /// Synth that, during its first chunk, starts the same session again (as
    /// a resume of it would).
    struct Restart { base: std::path::PathBuf, id: String, n: usize }
    impl Synth for Restart {
        fn name(&self) -> &'static str { "kokoro" }
        fn voice(&self) -> &str { "v" }
        fn synth_chunk(&mut self, _t: &str, out: &Path) -> Result<()> {
            self.n += 1;
            crate::engine::write_silence_wav(out, 0.05)?;
            let mut st = session::load_state(&self.base);
            session::activate(&mut st, Some(self.id.clone()), None);
            session::save_state(&self.base, &st)
        }
    }

    #[test]
    fn a_restart_of_the_same_session_stops_the_old_loop() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let chunks: Vec<String> = (0..3).map(|i| format!("p{i}")).collect();
        let m = session::new_session(dir.path(), "T", "s", "kokoro", "v", &chunks).unwrap();
        let mut st = session::load_state(dir.path());
        session::activate(&mut st, Some(m.id.clone()), None);
        session::save_state(dir.path(), &st).unwrap();
        let mut eng = Restart { base: dir.path().into(), id: m.id.clone(), n: 0 };
        synth_tail(dir.path(), &Mpv::at(sock), &mut eng, &m, 0, true).unwrap();
        assert_eq!(eng.n, 1, "the old loop synthesised only the chunk it was in");
        assert!(rx.try_recv().is_err(), "the old loop loaded nothing");
    }

    /// Synth that leaves a partial file at the path it was given and fails,
    /// as a kill or crash halfway through a chunk would.
    struct CutShort { paths: Vec<std::path::PathBuf> }
    impl Synth for CutShort {
        fn name(&self) -> &'static str { "kokoro" }
        fn voice(&self) -> &str { "v" }
        fn synth_chunk(&mut self, _t: &str, out: &Path) -> Result<()> {
            self.paths.push(out.to_path_buf());
            std::fs::write(out, b"RIFF half a chunk")?;
            bail!("killed")
        }
    }

    #[test]
    fn a_chunk_cut_short_is_not_kept_as_finished() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let _rx = fake_mpv(&sock);
        let m = session::new_session(dir.path(), "T", "s", "kokoro", "v", &["a".into()]).unwrap();
        let mut st = session::load_state(dir.path());
        session::activate(&mut st, Some(m.id.clone()), None);
        session::save_state(dir.path(), &st).unwrap();
        let mut eng = CutShort { paths: vec![] };
        assert!(synth_tail(dir.path(), &Mpv::at(sock), &mut eng, &m, 0, true).is_err());
        assert!(!m.chunk_path(dir.path(), 0).exists(), "the partial file is not the chunk");
        assert_ne!(eng.paths[0], m.chunk_path(dir.path(), 0));
        // A finished chunk still lands at its own path.
        let mut fake = FakeSynth::new();
        let sock2 = dir.path().join("mpv2.sock");
        let _rx2 = fake_mpv(&sock2);
        synth_tail(dir.path(), &Mpv::at(sock2), &mut fake, &m, 0, true).unwrap();
        assert!(m.chunk_path(dir.path(), 0).exists());
        assert!(crate::wav::wav_duration_secs(&m.chunk_path(dir.path(), 0)).is_ok());
    }

    /// Fake mpv that reports, for each command, the active session saved in
    /// `base`'s state at the moment the command arrived.
    fn fake_mpv_seeing_state(sock: &Path, base: &Path) -> mpsc::Receiver<(String, Option<String>)> {
        let (tx, rx) = mpsc::channel();
        let listener = UnixListener::bind(sock).unwrap();
        let base = base.to_path_buf();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() && !line.is_empty() {
                    let active = session::load_state(&base).active_session;
                    tx.send((line.trim().to_string(), active)).unwrap();
                    let mut s = stream;
                    s.write_all(b"{\"error\":\"success\",\"data\":null}\n").unwrap();
                }
            }
        });
        rx
    }

    #[test]
    fn resume_takes_over_from_a_shelf_item_before_touching_the_player() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv_seeing_state(&sock, dir.path());
        let m = session_with_resume(dir.path(), &[0, 1], 0);
        let mut st = session::load_state(dir.path());
        session::activate(&mut st, None, Some("book".into()));
        session::save_state(dir.path(), &st).unwrap();
        let before = st.activation;
        resume_session_at(dir.path(), &Config::default(), &Mpv::at(sock), &m.id).unwrap();
        let st = session::load_state(dir.path());
        assert!(st.active_shelf.is_none());
        assert_eq!(st.active_session.as_deref(), Some(m.id.as_str()));
        assert_ne!(st.activation, before);
        let seen: Vec<(String, Option<String>)> = rx.try_iter().collect();
        let first_change = seen.iter().position(|(c, _)| c.contains("\"stop\"") || c.contains("loadfile"))
            .expect("the player was stopped or loaded");
        for (cmd, active) in &seen[first_change..] {
            assert_eq!(active.as_deref(), Some(m.id.as_str()), "{cmd} sent before the switch");
        }
    }

    #[test]
    fn resume_keeps_the_place_it_resumes_from_when_nothing_loads() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let m = session_with_resume(dir.path(), &[], 1);
        fake_mpv_with_props(&sock, &m.chunk_path(dir.path(), 2)); // playing at playlist-pos 2
        let mut st = session::load_state(dir.path());
        session::activate(&mut st, Some(m.id.clone()), None);
        session::save_state(dir.path(), &st).unwrap();
        assert_eq!(resume_session_at(dir.path(), &Config::default(), &Mpv::at(sock), &m.id).unwrap().missing_from, Some(1));
        let st = session::load_state(dir.path());
        assert_eq!(st.resume.len(), 1);
        assert_eq!(st.resume[0].chunk_idx, 1, "the point resumed from, not the interrupted one");
        assert_eq!(st.active_offset, 1);
    }

    #[test]
    fn unpausing_a_session_drops_its_saved_place_and_pausing_saves_it() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let chunks: Vec<String> = (0..5).map(|i| format!("p{i}")).collect();
        let m = session::new_session(dir.path(), "T", "s", "kokoro", "v", &chunks).unwrap();
        fake_mpv_with_props(&sock, &m.chunk_path(dir.path(), 2));
        let mpv = Mpv::at(sock);
        let mut st = session::load_state(dir.path());
        session::activate(&mut st, Some(m.id.clone()), None);
        st.resume.push(ResumePoint { session: "other".into(), chunk_idx: 1, secs: 0.0,
            title: "O".into(), saved_at: 1 });
        session::save_state(dir.path(), &st).unwrap();

        after_toggle(dir.path(), &mpv, true).unwrap();
        let st = session::load_state(dir.path());
        assert!(st.resume.iter().any(|r| r.session == m.id && r.chunk_idx == 2));

        after_toggle(dir.path(), &mpv, false).unwrap();
        let st = session::load_state(dir.path());
        assert!(!st.resume.iter().any(|r| r.session == m.id), "playing again: the pause point goes");
        assert_eq!(st.resume.len(), 1, "other sessions keep their place");
    }

    #[test]
    fn unpausing_a_shelf_item_keeps_its_position() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = session::load_state(dir.path());
        session::activate(&mut st, None, Some("book".into()));
        st.shelf_resume.insert("book".into(), 42.0);
        st.shelf_resume_at.insert("book".into(), 5);
        session::save_state(dir.path(), &st).unwrap();
        // No player needed when unpausing.
        after_toggle(dir.path(), &Mpv::at(dir.path().join("none.sock")), false).unwrap();
        let st = session::load_state(dir.path());
        assert_eq!(st.shelf_resume["book"], 42.0);
        assert_eq!(st.shelf_resume_at["book"], 5);
    }

    #[test]
    fn resume_picks_the_most_recently_saved_point() {
        let rp = |s: &str, at| ResumePoint { session: s.into(), chunk_idx: 0, secs: 0.0,
            title: "T".into(), saved_at: at };
        let mut st = session::State::default();
        assert!(latest_resume(&st).is_none());
        st.resume = vec![rp("new", 200), rp("old", 100)];
        assert_eq!(latest_resume(&st).unwrap().session, "new");
        st.resume = vec![rp("first", 100), rp("second", 100)];
        assert_eq!(latest_resume(&st).unwrap().session, "second", "ties go to the later one");
    }

    #[test]
    fn continuing_after_a_resume_with_no_audio_replaces_the_playlist() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let m = session_with_resume(dir.path(), &[], 2);
        let r = resume_session_at(dir.path(), &Config::default(), &mpv, &m.id).unwrap();
        let from = r.missing_from.unwrap();
        let _: Vec<String> = rx.try_iter().collect();
        continue_session_at(dir.path(), &mpv, &mut FakeSynth::new(), &m, from, r.activation).unwrap();
        let loads: Vec<String> = rx.try_iter().filter(|c| c.contains("loadfile")).collect();
        assert_eq!(loads.len(), 3);
        assert!(loads[0].contains("\"replace\""), "{}", loads[0]);
        assert!(loads[1].contains("append-play"));
    }

    #[test]
    fn continuing_after_a_resume_that_loaded_audio_appends() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let m = session_with_resume(dir.path(), &[0, 1, 2], 1);
        let r = resume_session_at(dir.path(), &Config::default(), &mpv, &m.id).unwrap();
        let from = r.missing_from.unwrap();
        assert_eq!(from, 3);
        let _: Vec<String> = rx.try_iter().collect();
        continue_session_at(dir.path(), &mpv, &mut FakeSynth::new(), &m, from, r.activation).unwrap();
        let loads: Vec<String> = rx.try_iter().filter(|c| c.contains("loadfile")).collect();
        assert_eq!(loads.len(), 2);
        assert!(loads.iter().all(|c| c.contains("append-play") && !c.contains("\"replace\"")));
    }

    #[test]
    fn a_continue_bound_to_a_stale_activation_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let m = session_with_resume(dir.path(), &[], 0);
        let first = resume_session_at(dir.path(), &Config::default(), &mpv, &m.id).unwrap();
        // A second resume of the same session (a double click) supersedes the first.
        let second = resume_session_at(dir.path(), &Config::default(), &mpv, &m.id).unwrap();
        assert_ne!(first.activation, second.activation);
        let _: Vec<String> = rx.try_iter().collect();
        let mut fake = FakeSynth::new();
        continue_session_at(dir.path(), &mpv, &mut fake, &m, 0, first.activation).unwrap();
        assert!(fake.texts.is_empty(), "nothing synthesised");
        assert!(rx.try_iter().all(|c| !c.contains("loadfile")), "nothing loaded");
        // The newer one still works.
        continue_session_at(dir.path(), &mpv, &mut fake, &m, 0, second.activation).unwrap();
        assert_eq!(fake.texts.len(), 5);
    }

    /// Fake mpv that answers success to everything and, the first time a
    /// command containing `needle` arrives, runs `meanwhile` before answering:
    /// something else changing the state while the player is busy.
    fn fake_mpv_on(
        sock: &Path,
        needle: &'static str,
        meanwhile: impl FnOnce() + Send + 'static,
    ) -> mpsc::Receiver<String> {
        let (tx, rx) = mpsc::channel();
        let listener = UnixListener::bind(sock).unwrap();
        std::thread::spawn(move || {
            let mut meanwhile = Some(meanwhile);
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() && !line.is_empty() {
                    if line.contains(needle) {
                        if let Some(f) = meanwhile.take() {
                            f();
                        }
                    }
                    let _ = tx.send(line.trim().to_string());
                    let mut s = stream;
                    s.write_all(b"{\"error\":\"success\",\"data\":null}\n").unwrap();
                }
            }
        });
        rx
    }

    /// What another item's start does to a session it interrupts: it
    /// becomes active and saves the session's place.
    fn another_item_starts(base: &Path, interrupted: &str) {
        session::update_state(base, |st| {
            session::activate(st, None, Some("book".into()));
            st.resume.retain(|r| r.session != interrupted);
            st.resume.push(ResumePoint { session: interrupted.into(), chunk_idx: 4, secs: 2.0,
                title: "Book".into(), saved_at: 99 });
        })
        .unwrap();
    }

    #[test]
    fn a_continue_whose_activation_moved_on_keeps_the_saved_place() {
        let dir = tempfile::tempdir().unwrap();
        let _rx = fake_mpv(&dir.path().join("mpv.sock"));
        let m = session_with_resume(dir.path(), &[], 2);
        let r = resume_session_at(dir.path(), &Config::default(), &Mpv::at(dir.path().join("mpv.sock")), &m.id).unwrap();
        // Another item starts while the first chunk is being loaded.
        let sock = dir.path().join("mpv2.sock");
        let (base, id) = (dir.path().to_path_buf(), m.id.clone());
        fake_mpv_on(&sock, "loadfile", move || another_item_starts(&base, &id));
        continue_session_at(dir.path(), &Mpv::at(sock), &mut FakeSynth::new(), &m, r.missing_from.unwrap(), r.activation).unwrap();
        let st = session::load_state(dir.path());
        assert_eq!(st.active_shelf.as_deref(), Some("book"));
        assert_eq!(st.resume.len(), 1, "the place saved by the interruption stays");
        assert_eq!(st.resume[0].chunk_idx, 4);
    }

    #[test]
    fn a_resume_overtaken_while_loading_stops_loading_its_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let m = session_with_resume(dir.path(), &[0, 1, 2, 3], 0);
        let (base, id) = (dir.path().to_path_buf(), m.id.clone());
        let rx = fake_mpv_on(&sock, "loadfile", move || another_item_starts(&base, &id));
        resume_session_at(dir.path(), &Config::default(), &Mpv::at(sock), &m.id).unwrap();
        let loads = rx.try_iter().filter(|c| c.contains("loadfile")).count();
        assert_eq!(loads, 1, "nothing more goes to the playlist of the item that took over");
    }

    #[test]
    fn a_resume_overtaken_while_loading_does_not_seek_the_new_item() {
        let dir = tempfile::tempdir().unwrap();
        let m = session_with_resume(dir.path(), &[0, 1], 0);
        session::update_state(dir.path(), |st| st.resume[0].secs = 30.0).unwrap();
        // Undisturbed, it seeks to the saved seconds.
        let sock = dir.path().join("mpv.sock");
        let rx = fake_mpv(&sock);
        resume_session_at(dir.path(), &Config::default(), &Mpv::at(sock), &m.id).unwrap();
        assert!(rx.try_iter().any(|c| c.contains("\"seek\"")));
        session::update_state(dir.path(), |st| {
            st.resume = vec![ResumePoint { session: m.id.clone(), chunk_idx: 0, secs: 30.0, title: "Book".into(), saved_at: 0 }];
        })
        .unwrap();
        let sock = dir.path().join("mpv2.sock");
        let (base, id) = (dir.path().to_path_buf(), m.id.clone());
        let rx = fake_mpv_on(&sock, "loadfile", move || another_item_starts(&base, &id));
        resume_session_at(dir.path(), &Config::default(), &Mpv::at(sock), &m.id).unwrap();
        assert!(!rx.try_iter().any(|c| c.contains("\"seek\"")), "the item that took over keeps its own time");
    }

    #[test]
    fn a_resume_overtaken_while_loading_keeps_the_place_the_new_start_saved() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let m = session_with_resume(dir.path(), &[0, 1], 0);
        let (base, id) = (dir.path().to_path_buf(), m.id.clone());
        fake_mpv_on(&sock, "loadfile", move || another_item_starts(&base, &id));
        resume_session_at(dir.path(), &Config::default(), &Mpv::at(sock), &m.id).unwrap();
        let st = session::load_state(dir.path());
        assert_eq!(st.active_shelf.as_deref(), Some("book"), "the new start stands");
        assert_eq!(st.resume.len(), 1);
        assert_eq!(st.resume[0].chunk_idx, 4, "its saved place for the session stands");
    }

    #[test]
    fn a_seek_overtaken_while_rebuilding_does_not_move_the_new_items_offset() {
        let dir = tempfile::tempdir().unwrap();
        let chunks: Vec<String> = (0..5).map(|i| format!("p{i}")).collect();
        let m = session::new_session(dir.path(), "T", "s", "kokoro", "v", &chunks).unwrap();
        for i in 0..5 {
            crate::engine::write_silence_wav(&m.chunk_path(dir.path(), i), 0.05).unwrap();
        }
        session::update_state(dir.path(), |st| {
            session::activate(st, Some(m.id.clone()), None);
            st.active_offset = 3;
        })
        .unwrap();
        let sock = dir.path().join("mpv.sock");
        let (base, id) = (dir.path().to_path_buf(), m.id.clone());
        fake_mpv_on(&sock, "replace", move || {
            // The same session started again from the top: a new activation.
            session::update_state(&base, |st| {
                session::activate(st, Some(id), None);
                st.active_offset = 0;
            })
            .unwrap();
        });
        seek_to_paragraph(dir.path(), &Mpv::at(sock), &m, 1).unwrap();
        assert_eq!(session::load_state(dir.path()).active_offset, 0);
    }

    #[test]
    fn mark_finished_if_ends_only_the_item_seen_ending() {
        let dir = tempfile::tempdir().unwrap();
        let seen = session::update_state(dir.path(), |st| {
            session::activate(st, None, Some("book".into()));
            st.shelf_resume.insert("book".into(), 99.0);
            st.activation
        })
        .unwrap();
        // Another start of the same item came first: a new activation.
        session::update_state(dir.path(), |st| session::activate(st, None, Some("book".into()))).unwrap();
        assert!(!mark_finished_if(dir.path(), seen, None, Some("book")).unwrap());
        let st = session::load_state(dir.path());
        assert_eq!(st.active_shelf.as_deref(), Some("book"));
        assert_eq!(st.shelf_resume["book"], 99.0);
        // The current activation does end.
        assert!(mark_finished_if(dir.path(), st.activation, None, Some("book")).unwrap());
        let st = session::load_state(dir.path());
        assert!(st.active_shelf.is_none() && st.shelf_resume.is_empty());
    }

    #[test]
    fn a_fallback_start_does_nothing_once_another_item_started() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = || -> Vec<String> {
            std::fs::read_dir(dir.path().join("sessions")).map(|rd| {
                rd.map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
            }).unwrap_or_default()
        };
        let stale = session::update_state(dir.path(), |st| {
            session::activate(st, None, None);
            st.activation
        })
        .unwrap();
        session::update_state(dir.path(), |st| session::activate(st, None, Some("book".into()))).unwrap();
        let fake = FakeSynth::new();
        let started = start_session(dir.path(), &fake, &["a".into()], &[], "T", "s", Some(stale)).unwrap();
        assert!(started.is_none());
        assert!(sessions().is_empty(), "no session left behind");
        assert_eq!(session::load_state(dir.path()).active_shelf.as_deref(), Some("book"));
        let current = session::load_state(dir.path()).activation;
        let (m, a) = start_session(dir.path(), &fake, &["a".into()], &[], "T", "s", Some(current)).unwrap().unwrap();
        let st = session::load_state(dir.path());
        assert_eq!((st.active_session.as_deref(), st.activation), (Some(m.id.as_str()), a));
    }

    #[test]
    fn continuing_drops_the_resume_point_once_audio_is_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let _rx = fake_mpv(&sock);
        let mpv = Mpv::at(sock);
        let m = session_with_resume(dir.path(), &[], 2);
        let r = resume_session_at(dir.path(), &Config::default(), &mpv, &m.id).unwrap();
        assert_eq!(session::load_state(dir.path()).resume.len(), 1, "kept while nothing plays");
        continue_session_at(dir.path(), &mpv, &mut FakeSynth::new(), &m, r.missing_from.unwrap(), r.activation).unwrap();
        assert!(session::load_state(dir.path()).resume.is_empty());
    }
}
