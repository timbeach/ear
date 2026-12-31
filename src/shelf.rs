use crate::config::Config;
use crate::engine::{self, Synth};
use crate::ingest::Ingested;
use crate::mpv::Mpv;
use crate::session;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn slugify(title: &str) -> String {
    let mut out: String = title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    if out.len() > 48 {
        out.truncate(48);
        if let Some(i) = out.rfind('-') {
            out.truncate(i);
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "item".into()
    } else {
        out
    }
}

pub(crate) fn shelf_dir(base: &Path) -> PathBuf {
    base.join("shelf")
}

fn trash_dir(base: &Path) -> PathBuf {
    shelf_dir(base).join(".trash")
}

/// `slugify(title)`, with `-2`, `-3`, and so on added while a finished item
/// or a render in progress already uses the name.
pub fn unique_slug(base: &Path, title: &str) -> String {
    let root = slugify(title);
    let dir = shelf_dir(base);
    let trash = trash_dir(base);
    let taken = |s: &str| {
        dir.join(format!("{s}.ogg")).exists()
            || dir.join(format!("{s}.rendering")).exists()
            || trash.join(format!("{s}.ogg")).exists()
            || trash.join(format!("{s}.json")).exists()
    };
    if !taken(&root) {
        return root;
    }
    (2..)
        .map(|n| format!("{root}-{n}"))
        .find(|s| !taken(s))
        .expect("unbounded range")
}

/// The background render worker must always be the `ear` CLI binary,
/// NOT whatever binary is calling this (ear-desk links this lib too, and
/// spawning ear-desk as a worker opens a phantom GUI window instead of
/// rendering). Prefer the sibling binary next to the current executable,
/// fall back to PATH.
pub fn render_worker_exe() -> PathBuf {
    if let Ok(me) = std::env::current_exe() {
        let sibling = me.with_file_name("ear-cli");
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from("ear-cli")
}

/// Spawn the detached background worker for an existing session/marker pair.
fn spawn_render_worker(base: &Path, id: &str, slug: &str) -> Result<()> {
    let m = session::load_manifest(base, id)?;
    let log_path = m.dir(base).join("render.log");
    let log = std::fs::File::create(&log_path)
        .with_context(|| format!("creating {}", log_path.display()))?;
    Command::new("setsid")
        .arg("-f")
        .arg(render_worker_exe())
        .arg("render-shelf")
        .arg(id)
        .arg(slug)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .spawn()
        .context("setsid not found, install util-linux")?;
    Ok(())
}

pub fn add(base: &Path, ings: Vec<Ingested>, cfg: &Config) -> Result<()> {
    need_an_engine(base)?;
    for ing in ings {
        let (id, slug) = queue(base, &ing, cfg)?;
        if let Err(e) = spawn_render_worker(base, &id, &slug) {
            unqueue(base, &id, &slug);
            return Err(e);
        }
        println!("rendering to shelf: {} ({slug})", ing.title);
    }
    Ok(())
}

fn need_an_engine(base: &Path) -> Result<()> {
    if !engine::engine_available(base) {
        bail!("no TTS engine available, run: ear-cli setup (and install piper)");
    }
    Ok(())
}

/// Queue one item for the shelf: make its session and its marker, and return
/// the session's id and the item's slug. The worker is for the caller to
/// start, or `unqueue` if that cannot be.
fn queue(base: &Path, ing: &Ingested, cfg: &Config) -> Result<(String, String)> {
    std::fs::create_dir_all(shelf_dir(base))?;
    // shelf renders are always rich quality (kokoro, piper fallback at render time)
    let m = session::new_session_kinds(
        base,
        &ing.title,
        &ing.source_desc,
        "kokoro",
        &cfg.kokoro_voice,
        &ing.paragraphs,
        &ing.kinds,
    )?;
    let slug = unique_slug(base, &ing.title);
    let marker = shelf_dir(base).join(format!("{slug}.rendering"));
    std::fs::write(&marker, &m.id)?;
    Ok((m.id, slug))
}

/// Takes back what `queue` did, while no worker has started on it.
fn unqueue(base: &Path, id: &str, slug: &str) {
    let _ = std::fs::remove_file(shelf_dir(base).join(format!("{slug}.rendering")));
    let _ = std::fs::remove_dir_all(base.join("sessions").join(id));
}

/// Build the shelf input for a saved session: its text and paragraph kinds.
/// Does not touch the session or its audio.
pub fn ingested_from_session(base: &Path, session_id: &str) -> Result<Ingested> {
    let m = session::load_manifest(base, session_id)?;
    let kinds = (0..m.chunks.len()).map(|i| m.kind(i)).collect();
    Ok(Ingested {
        title: m.title.clone(),
        source_desc: m.source.clone(),
        paragraphs: m.chunks.clone(),
        kinds,
    })
}

/// What came of saving a session to the shelf.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Saved {
    /// It is being made now.
    Started,
    /// It was saved before and is on the shelf: nothing was done.
    AlreadyThere,
    /// It was saved before and is still being made: nothing was done.
    AlreadyBeingMade,
}

impl Saved {
    /// Why nothing was done, in plain words.
    pub fn refusal(self) -> Option<&'static str> {
        match self {
            Saved::Started => None,
            Saved::AlreadyThere => Some("That's already on your shelf."),
            Saved::AlreadyBeingMade => Some("That's already being saved to your shelf."),
        }
    }
}

/// Put an existing session on the shelf (renders in the background), once.
/// The shelf item opens at the place the session had reached, and the
/// session leaves Continue: at once, or, while it is `loaded`, when it is
/// let go (see `session::activate`), taking its place then to the item.
pub fn add_from_session(base: &Path, cfg: &Config, session_id: &str, loaded: bool) -> Result<Saved> {
    need_an_engine(base)?;
    let player = || Mpv::connect().ok();
    add_from_session_with(base, cfg, session_id, loaded, player, &|id, slug| spawn_render_worker(base, id, slug))
}

/// `add_from_session` with the player (asked for only when the session is
/// loaded) and the worker's start given.
///
/// The worker starts last, once the state says where the session went. So a
/// save that fails has started nothing, and one that says it worked is known
/// to be saved. Only if the state cannot be put back after a failed start
/// does the item stay queued: its row then reads as stopped, and Try again
/// starts it.
fn add_from_session_with(
    base: &Path,
    cfg: &Config,
    session_id: &str,
    loaded: bool,
    player: impl FnOnce() -> Option<Mpv>,
    spawn: &dyn Fn(&str, &str) -> Result<()>,
) -> Result<Saved> {
    let m = session::load_manifest(base, session_id)?;
    let st = session::load_state(base);
    if let Some(copy) = st.on_shelf.get(session_id).filter(|c| !c.in_trash) {
        let has = |ext: &str| shelf_dir(base).join(format!("{}.{ext}", copy.slug)).exists();
        // While the audio is being joined both files are there.
        if has("rendering") {
            return Ok(Saved::AlreadyBeingMade);
        }
        if has("ogg") {
            return Ok(Saved::AlreadyThere);
        }
    }
    let live = if loaded && st.active_session.as_deref() == Some(session_id) {
        player().and_then(|mpv| crate::play::session_position(base, &mpv, &st, &m))
    } else {
        None
    };
    let saved = st.resume.iter().find(|r| r.session == session_id).map(|r| (r.chunk_idx, r.secs));
    let place = live.or(saved).filter(|(idx, secs)| *idx > 0 || *secs > 1.0);

    let (render_id, slug) = queue(base, &ingested_from_session(base, session_id)?, cfg)?;
    let same_voice = m.engine == "kokoro" && m.voice == cfg.kokoro_voice;
    let copy = session::ShelfCopy { slug: slug.clone(), same_voice, in_trash: false };
    let moved = session::update_state(base, |st| {
        session::forget_shelf_item(st, &slug); // an older item's of that name
        if let Some((idx, secs)) = place {
            st.shelf_start.insert(slug.clone(), copy.start_at(idx, secs));
        }
        st.on_shelf.insert(session_id.to_string(), copy);
        let point = st.resume.iter().position(|r| r.session == session_id).filter(|_| !loaded);
        point.map(|i| st.resume.remove(i))
    });
    let point = match moved {
        Ok(p) => p,
        Err(e) => {
            unqueue(base, &render_id, &slug);
            return Err(e);
        }
    };
    if let Err(e) = spawn(&render_id, &slug) {
        let put_back = session::update_state(base, |st| {
            session::forget_shelf_item(st, &slug);
            st.resume.extend(point);
        });
        if put_back.is_ok() {
            unqueue(base, &render_id, &slug);
        }
        return Err(e);
    }
    println!("rendering to shelf: {} ({slug})", m.title);
    Ok(Saved::Started)
}

/// Relaunch a render whose worker died (marker still present, no process).
pub fn respawn_render(base: &Path, slug: &str) -> Result<()> {
    let marker = shelf_dir(base).join(format!("{slug}.rendering"));
    let id = std::fs::read_to_string(&marker)
        .with_context(|| format!("no render marker for '{slug}'"))?;
    spawn_render_worker(base, id.trim(), slug)
}

/// Give up on a failed render: drop the marker (the render's own session
/// stays and ages out via normal pruning). An item that was moved here from
/// Continue goes back there, at the place it brought along, so giving up on
/// the audio never loses the text.
pub fn dismiss_render(base: &Path, slug: &str) -> Result<()> {
    let marker = shelf_dir(base).join(format!("{slug}.rendering"));
    let render_id = std::fs::read_to_string(&marker).with_context(|| format!("no render marker for '{slug}'"))?;
    let source = session::load_state(base).on_shelf.iter().find(|(_, c)| c.slug == slug).map(|(id, _)| id.clone());
    // Should the session it came from be gone, the render's own has the
    // same text.
    let back = source.and_then(|id| {
        session::load_manifest(base, &id).or_else(|_| session::load_manifest(base, render_id.trim())).ok()
    });
    // The place first: whatever fails after it, the item is somewhere.
    session::update_state(base, |st| {
        let start = st.shelf_start.get(slug).cloned();
        session::forget_shelf_item(st, slug);
        let Some(m) = back.filter(|m| !st.resume.iter().any(|r| r.session == m.id)) else { return };
        let (chunk_idx, secs) = start.map_or((0, 0.0), |s| (s.chunk_idx, s.secs));
        let saved_at = session::now_epoch();
        st.resume.push(session::ResumePoint { session: m.id, chunk_idx, secs, title: m.title, saved_at });
    })?;
    std::fs::remove_file(&marker).with_context(|| format!("removing {}", marker.display()))
}

/// The sessions renders still depend on, finished or failed: each render's
/// own, and the one each was saved from.
pub(crate) fn sessions_being_rendered(base: &Path, st: &session::State) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(shelf_dir(base)) else { return Vec::new() };
    let markers = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "rendering"));
    let mut out = Vec::new();
    for p in markers {
        out.extend(std::fs::read_to_string(&p).ok().map(|id| id.trim().to_string()));
        let slug = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        out.extend(st.on_shelf.iter().filter(|(_, c)| c.slug == slug).map(|(id, _)| id.clone()));
    }
    out
}

pub fn build_sidecar(base: &Path, m: &session::Manifest) -> Result<serde_json::Value> {
    let mut paras = Vec::with_capacity(m.chunks.len());
    let mut t = 0.0f64;
    for (i, text) in m.chunks.iter().enumerate() {
        let d = crate::wav::wav_duration_secs(&m.chunk_path(base, i))?;
        paras.push(serde_json::json!({"start": t, "end": t + d, "text": text, "kind": m.kind(i)}));
        t += d;
    }
    Ok(serde_json::json!({
        "title": m.title, "source": m.source, "created_at": m.created_at,
        "session": m.id, "duration": t, "paragraphs": paras,
    }))
}

/// Synthesise the chunks `which` of `m`.
fn render_chunks(base: &Path, m: &session::Manifest, which: &[usize], eng: &mut dyn Synth) -> Result<()> {
    for &i in which {
        engine::synth_into_place(eng, &m.chunks[i], &m.chunk_path(base, i))?;
    }
    Ok(())
}

pub fn render_shelf(base: &Path, id: &str, slug: &str, cfg: &Config) -> Result<()> {
    let m = session::load_manifest(base, id)?;
    let missing: Vec<usize> =
        (0..m.chunks.len()).filter(|i| !m.chunk_path(base, *i).exists()).collect();
    if !missing.is_empty() {
        let render = |eng: &mut dyn Synth| render_chunks(base, &m, &missing, eng);
        let mut kokoro = engine::kokoro_engine(cfg, Some(&m.voice));
        if let Err(e) = render(&mut kokoro) {
            eprintln!("ear-cli: kokoro failed ({e}); shelf-rendering with piper");
            let mut piper = engine::piper_engine(cfg, None);
            render(&mut piper)?;
        }
    }

    let sidecar = build_sidecar(base, &m)?; // before any cleanup

    // concat -> opus ogg
    let list_path = m.dir(base).join("concat.txt");
    let mut list = String::new();
    for i in 0..m.chunks.len() {
        list.push_str(&format!("file '{}'\n", m.chunk_path(base, i).display()));
    }
    std::fs::write(&list_path, list)?;
    let ogg = shelf_dir(base).join(format!("{slug}.ogg"));
    let out = Command::new("ffmpeg")
        .args(["-y", "-f", "concat", "-safe", "0", "-i"])
        .arg(&list_path)
        .args(["-c:a", "libopus", "-b:a", "64k", "-ac", "1"])
        .arg(&ogg)
        .output()
        .context("ffmpeg not found, install: sudo pacman -S ffmpeg")?;
    if !out.status.success() {
        bail!("ffmpeg concat failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    std::fs::write(shelf_dir(base).join(format!("{slug}.json")), sidecar.to_string())?;
    std::fs::remove_file(shelf_dir(base).join(format!("{slug}.rendering"))).ok();
    for i in 0..m.chunks.len() {
        std::fs::remove_file(m.chunk_path(base, i)).ok();
    }
    std::fs::remove_file(&list_path).ok();
    Ok(())
}

fn shelf_oggs(base: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(shelf_dir(base))
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "ogg"))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

pub fn ls(base: &Path) -> String {
    let mut out = String::new();
    let st = session::load_state(base);
    for (i, ogg) in shelf_oggs(base).iter().enumerate() {
        let stem = ogg.file_stem().and_then(|s| s.to_str()).unwrap_or("?");
        let title = std::fs::read_to_string(ogg.with_extension("json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v["title"].as_str().map(String::from))
            .unwrap_or_else(|| stem.to_string());
        let pos = st
            .shelf_resume
            .get(stem)
            .map(|s| format!("  (at {:.0}m{:02.0}s)", s / 60.0, s % 60.0))
            .unwrap_or_default();
        out.push_str(&format!("{:2}  {title}{pos}\n", i + 1));
    }
    if let Ok(rd) = std::fs::read_dir(shelf_dir(base)) {
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "rendering") {
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("?");
                out.push_str(&format!(" …  {stem} (rendering)\n"));
            }
        }
    }
    for rp in &st.resume {
        out.push_str(&format!(
            " ⏸  {} (paragraph {}): ear-cli resume\n",
            rp.title,
            rp.chunk_idx + 1
        ));
    }
    if out.is_empty() {
        out.push_str("shelf is empty, try: ear-cli add <file-or-url>\n");
    }
    out
}

pub fn play_item(base: &Path, slug: &str) -> Result<()> {
    let ogg = shelf_dir(base).join(format!("{slug}.ogg"));
    if !ogg.exists() {
        bail!("no shelf item '{slug}'");
    }
    play_item_with(base, slug, &Mpv::connect_or_spawn()?)
}

/// `play_item` with the player given.
fn play_item_with(base: &Path, slug: &str, mpv: &Mpv) -> Result<()> {
    let ogg = shelf_dir(base).join(format!("{slug}.ogg"));
    let _ = crate::play::save_interrupt_resume(base, mpv);
    let sidecar = std::fs::read_to_string(ogg.with_extension("json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_default();
    let duration = sidecar["duration"].as_f64();
    let start = session::update_state(base, |st| {
        session::activate(st, None, Some(slug.to_string()));
        // The first time, it opens where the session it was saved from was.
        // From here on that is its own saved place, like any other.
        let first = st.shelf_start.remove(slug).and_then(|s| start_secs(&s, &sidecar["paragraphs"]));
        if let (Some(secs), false) = (first, st.shelf_resume.contains_key(slug)) {
            st.shelf_resume.insert(slug.to_string(), secs);
            st.shelf_resume_at.insert(slug.to_string(), session::now_epoch());
        }
        let saved = st.shelf_resume.get(slug).copied();
        let start = start_position(saved, duration);
        if saved.is_some() && start.is_none() {
            st.shelf_resume.remove(slug);
            st.shelf_resume_at.remove(slug);
        }
        start
    })?;
    mpv.loadfile(&ogg, "replace")?;
    let _ = mpv.unpause();
    if let Some(secs) = start {
        let _ = mpv.seek_absolute(secs);
    }
    Ok(())
}

/// A place in paragraphs as a time in the item, by the item's own timings:
/// the start of the paragraph, plus the seconds into it while they fit.
fn start_secs(at: &session::StartAt, paragraphs: &serde_json::Value) -> Option<f64> {
    let p = paragraphs.get(at.chunk_idx)?;
    let (start, end) = (p["start"].as_f64()?, p["end"].as_f64()?);
    Some(if at.secs < end - start { start + at.secs } else { start })
}

/// Where to start a shelf item: the saved seconds, unless they sit at or
/// past the end (within 2 s of the duration), which means start again.
fn start_position(saved: Option<f64>, duration: Option<f64>) -> Option<f64> {
    let secs = saved?;
    match duration {
        Some(d) if secs >= d - 2.0 => None,
        _ => Some(secs),
    }
}

/// Delete a shelf item (ogg + sidecar), forget its resume position, and stop
/// playback first if it's the item currently playing. Returns the title.
pub fn remove_item(base: &Path, slug: &str) -> Result<String> {
    remove_item_with(base, slug, || Mpv::connect().ok())
}

/// `remove_item` with the player given. `player` is asked for only when the
/// item is the one playing, as `remove_item` connects only then.
fn remove_item_with(base: &Path, slug: &str, player: impl FnOnce() -> Option<Mpv>) -> Result<String> {
    let ogg = shelf_dir(base).join(format!("{slug}.ogg"));
    if !ogg.exists() {
        bail!("no shelf item '{slug}'");
    }
    let title = std::fs::read_to_string(ogg.with_extension("json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v["title"].as_str().map(String::from))
        .unwrap_or_else(|| slug.to_string());
    // The state lets go of the item first, then the player is stopped, so
    // no player call happens under the state lock.
    let was_playing = session::update_state(base, |st| {
        let playing = st.active_shelf.as_deref() == Some(slug);
        if playing {
            let s = st.active_session.clone();
            session::activate(st, s, None);
        }
        session::forget_shelf_item(st, slug);
        playing
    })?;
    if was_playing {
        if let Some(mpv) = player() {
            let _ = mpv.stop();
        }
    }
    std::fs::remove_file(&ogg).with_context(|| format!("removing {}", ogg.display()))?;
    std::fs::remove_file(ogg.with_extension("json")).ok();
    Ok(title)
}

/// Change only the title in an item's sidecar.
pub fn rename_item(base: &Path, slug: &str, new_title: &str) -> Result<()> {
    let title = session::checked_title(new_title)?;
    let path = shelf_dir(base).join(format!("{slug}.json"));
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("no shelf item '{slug}'"))?;
    let mut v: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    v["title"] = serde_json::Value::String(title.to_string());
    session::write_replacing(&path, v.to_string().as_bytes())
}

/// Like `remove_item`, but moves the files into `shelf/.trash/` so the
/// removal can be undone, and keeps the saved position. Returns the title.
pub fn trash_item(base: &Path, slug: &str) -> Result<String> {
    trash_item_with(base, slug, || Mpv::connect().ok())
}

/// `trash_item` with the player given. `player` is asked for only when the
/// item is the one playing and its state was saved, as `trash_item`
/// connects only then.
fn trash_item_with(base: &Path, slug: &str, player: impl FnOnce() -> Option<Mpv>) -> Result<String> {
    let ogg = shelf_dir(base).join(format!("{slug}.ogg"));
    if !ogg.exists() {
        bail!("no shelf item '{slug}'");
    }
    let title = std::fs::read_to_string(ogg.with_extension("json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v["title"].as_str().map(String::from))
        .unwrap_or_else(|| slug.to_string());
    let trash = trash_dir(base);
    if trash.join(format!("{slug}.ogg")).exists() || trash.join(format!("{slug}.json")).exists() {
        bail!("the trash already holds an item named '{slug}'");
    }
    std::fs::create_dir_all(&trash)?;
    move_item(&shelf_dir(base), &trash, slug)?;
    // The state is saved before the player is stopped, so a failed save
    // can still put the files back and leave everything as it was.
    let was_playing = session::update_state(base, |st| {
        let playing = st.active_shelf.as_deref() == Some(slug);
        if playing {
            let s = st.active_session.clone();
            session::activate(st, s, None);
        }
        st.on_shelf.values_mut().filter(|c| c.slug == slug).for_each(|c| c.in_trash = true);
        playing
    });
    match was_playing {
        Err(e) => {
            let _ = move_item(&trash, &shelf_dir(base), slug);
            return Err(e);
        }
        Ok(true) => {
            if let Some(mpv) = player() {
                let _ = mpv.stop();
            }
        }
        Ok(false) => {}
    }
    Ok(title)
}

/// Move `<slug>.json` (if any) and then `<slug>.ogg` between folders. If the
/// ogg move fails the sidecar goes back, so the item is never left split.
fn move_item(from: &Path, to: &Path, slug: &str) -> Result<()> {
    move_item_as(from, slug, to, slug)
}

/// `move_item`, where the item takes the name `to_slug` in `to`.
fn move_item_as(from: &Path, slug: &str, to: &Path, to_slug: &str) -> Result<()> {
    let (src_json, dst_json) = (from.join(format!("{slug}.json")), to.join(format!("{to_slug}.json")));
    let moved_json = src_json.exists();
    if moved_json {
        std::fs::rename(&src_json, &dst_json)
            .with_context(|| format!("moving {}", src_json.display()))?;
    }
    let src_ogg = from.join(format!("{slug}.ogg"));
    if let Err(e) = std::fs::rename(&src_ogg, to.join(format!("{to_slug}.ogg"))) {
        if moved_json {
            let _ = std::fs::rename(&dst_json, &src_json);
        }
        return Err(e).with_context(|| format!("moving {}", src_ogg.display()));
    }
    Ok(())
}

/// Undo `trash_item`: move the files back onto the shelf. If the name was
/// taken on the shelf again meanwhile, the item comes back under a free one
/// (`slug-2`, `slug-3`, ... as `unique_slug` makes them), and its saved
/// position moves with it. Returns the slug it came back under.
pub fn restore_item(base: &Path, slug: &str) -> Result<String> {
    let trash = trash_dir(base);
    if !trash.join(format!("{slug}.ogg")).exists() {
        bail!("nothing to restore for '{slug}'");
    }
    let shelf = shelf_dir(base);
    let taken = |s: &str| {
        ["ogg", "json", "rendering"].iter().any(|ext| shelf.join(format!("{s}.{ext}")).exists())
            || (s != slug && (trash.join(format!("{s}.ogg")).exists() || trash.join(format!("{s}.json")).exists()))
    };
    let to = if taken(slug) {
        (2..).map(|n| format!("{slug}-{n}")).find(|s| !taken(s)).expect("unbounded range")
    } else {
        slug.to_string()
    };
    move_item_as(&trash, slug, &shelf, &to)?;
    let linked = session::load_state(base).on_shelf.values().any(|c| c.in_trash && c.slug == slug);
    if to == slug && !linked {
        return Ok(to);
    }
    session::update_state(base, |st| {
        for c in st.on_shelf.values_mut().filter(|c| c.in_trash && c.slug == slug) {
            c.slug = to.clone();
            c.in_trash = false;
        }
        if to != slug {
            if let Some(v) = st.shelf_start.remove(slug) {
                st.shelf_start.insert(to.clone(), v);
            }
            if let Some(v) = st.shelf_resume.remove(slug) {
                st.shelf_resume.insert(to.clone(), v);
            }
            if let Some(v) = st.shelf_resume_at.remove(slug) {
                st.shelf_resume_at.insert(to.clone(), v);
            }
        }
    })?;
    Ok(to)
}

/// Delete everything in the trash for good, and forget saved positions of
/// items that are no longer on the shelf.
pub fn purge_trash(base: &Path) -> Result<()> {
    let trash = trash_dir(base);
    if trash.exists() {
        std::fs::remove_dir_all(&trash)
            .with_context(|| format!("emptying {}", trash.display()))?;
    }
    let gone = |slug: &String| !shelf_dir(base).join(format!("{slug}.ogg")).exists();
    session::update_state(base, |st| {
        st.shelf_resume.retain(|k, _| !gone(k));
        st.shelf_resume_at.retain(|k, _| !gone(k));
        // These are kept from the moment an item is queued.
        let coming = |slug: &String| shelf_dir(base).join(format!("{slug}.rendering")).exists();
        st.shelf_start.retain(|k, _| !gone(k) || coming(k));
        st.on_shelf.retain(|_, c| !c.in_trash && (!gone(&c.slug) || coming(&c.slug)));
    })
}

/// Remove by the 1-based number shown in `ear ls`.
pub fn rm(base: &Path, n: usize) -> Result<String> {
    let oggs = shelf_oggs(base);
    if n == 0 || n > oggs.len() {
        bail!("no shelf item {n} (have {})", oggs.len());
    }
    let slug = oggs[n - 1].file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
    remove_item(base, &slug)
}

pub fn play(base: &Path, n: usize) -> Result<()> {
    let oggs = shelf_oggs(base);
    if n == 0 || n > oggs.len() {
        bail!("no shelf item {n} (have {})", oggs.len());
    }
    let slug = oggs[n - 1].file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
    play_item(base, &slug)
}

/// Slugs of shelf items in an `ls` listing (one filename per line).
fn parse_ogg_slugs(listing: &str) -> Vec<String> {
    let mut slugs: Vec<String> = listing
        .lines()
        .filter_map(|l| l.trim().strip_suffix(".ogg"))
        .map(String::from)
        .collect();
    slugs.sort();
    slugs
}

const REMOTE_SHELF: &str = ".local/share/ear/shelf";

/// List another machine's shelf over ssh (host as in ~/.ssh/config).
pub fn pull_list(host: &str) -> Result<Vec<String>> {
    let out = Command::new("ssh")
        .arg(host)
        .arg(format!("ls {REMOTE_SHELF} 2>/dev/null"))
        .output()
        .context("running ssh (is openssh installed and the host reachable?)")?;
    if !out.status.success() {
        bail!("ssh {host} failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(parse_ogg_slugs(&String::from_utf8_lossy(&out.stdout)))
}

/// Pull shelf items (1-based indices from `pull_list`) from another machine.
/// With no indices, just prints the numbered remote listing.
pub fn pull(base: &Path, host: &str, ns: &[usize]) -> Result<()> {
    let slugs = pull_list(host)?;
    if slugs.is_empty() {
        bail!("{host} has no shelf items");
    }
    if ns.is_empty() {
        for (i, s) in slugs.iter().enumerate() {
            println!("{:2}  {s}", i + 1);
        }
        println!("\npull with: ear-cli pull {host} <n> [n…]");
        return Ok(());
    }
    std::fs::create_dir_all(shelf_dir(base))?;
    for &n in ns {
        if n == 0 || n > slugs.len() {
            bail!("no remote item {n} (have {})", slugs.len());
        }
        let slug = &slugs[n - 1];
        if shelf_dir(base).join(format!("{slug}.ogg")).exists() {
            println!("have     {slug}, skipping");
            continue;
        }
        let status = Command::new("scp")
            .arg("-q")
            .arg(format!("{host}:{REMOTE_SHELF}/{slug}.ogg"))
            .arg(format!("{host}:{REMOTE_SHELF}/{slug}.json"))
            .arg(shelf_dir(base))
            .status()
            .context("running scp")?;
        if !status.success() {
            bail!("scp failed for {slug}");
        }
        println!("pulled   {slug}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_basic() {
        assert_eq!(slugify("My Great Article!"), "my-great-article");
        assert_eq!(slugify("---"), "item");
    }

    #[test]
    fn render_worker_is_always_the_cli_binary() {
        // In tests current_exe is the test harness binary; its sibling
        // "ear-cli" doesn't exist, so we must fall back to PATH, but the
        // resolved name must always be "ear-cli", never the caller.
        let exe = render_worker_exe();
        assert_eq!(exe.file_name().and_then(|s| s.to_str()), Some("ear-cli"));
    }

    #[test]
    fn parse_ogg_slugs_filters_and_sorts() {
        let listing = "b-item.ogg\na-item.json\na-item.ogg\nnotes.txt\nc.rendering\n";
        assert_eq!(parse_ogg_slugs(listing), vec!["a-item", "b-item"]);
    }

    #[test]
    fn slugify_truncates_at_word_boundary() {
        let s = slugify("Cryptography Engineering Cryptography Engineering Design Principles");
        assert!(s.len() <= 48);
        assert!(!s.ends_with('-'));
        assert!(["cryptography", "engineering", "design", "principles"]
            .contains(&s.rsplit('-').next().unwrap()));
    }

    #[test]
    fn ls_lists_oggs_and_markers() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("shelf")).unwrap();
        std::fs::write(base.join("shelf/a-thing.ogg"), b"x").unwrap();
        std::fs::write(base.join("shelf/a-thing.json"), r#"{"title":"A Thing"}"#).unwrap();
        std::fs::write(base.join("shelf/b-cooking.rendering"), b"id").unwrap();
        let out = ls(base);
        assert!(out.contains(" 1  A Thing"));
        assert!(out.contains("b-cooking (rendering)"));
    }

    #[test]
    fn sidecar_has_cumulative_timings() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let m = crate::session::new_session_kinds(base, "T", "s", "kokoro", "v",
            &["one".into(), "two".into(), "three".into()],
            &[crate::session::ParaKind::Heading, crate::session::ParaKind::Body]).unwrap();
        for i in 0..3 {
            crate::engine::write_silence_wav(&m.chunk_path(base, i), 0.5).unwrap();
        }
        let sc = build_sidecar(base, &m).unwrap();
        let paras = sc["paragraphs"].as_array().unwrap();
        assert_eq!(paras.len(), 3);
        assert_eq!(paras[0]["kind"], "heading");
        assert_eq!(paras[2]["kind"], "body");
        assert!((paras[1]["start"].as_f64().unwrap() - 0.5).abs() < 0.02);
        assert!((sc["duration"].as_f64().unwrap() - 1.5).abs() < 0.05);
        assert_eq!(paras[2]["text"], "three");
    }

    /// Speaks at a constant 1000 and asks for 6 dB on top.
    struct Steady;
    impl Synth for Steady {
        fn name(&self) -> &'static str { "steady" }
        fn voice(&self) -> &str { "v" }
        fn gain_db(&self) -> f64 { 6.0 }
        fn synth_chunk(&mut self, _t: &str, out: &Path) -> Result<()> {
            crate::engine::write_silence_wav(out, 0.05)?;
            let mut b = std::fs::read(out)?;
            b[44..].chunks_exact_mut(2).for_each(|s| s.copy_from_slice(&1000i16.to_le_bytes()));
            Ok(std::fs::write(out, b)?)
        }
    }

    #[test]
    fn a_shelf_render_brings_its_speech_to_the_standard_level() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let m = session::new_session(base, "T", "s", "kokoro", "v", &["a".into(), "b".into()]).unwrap();
        render_chunks(base, &m, &[1], &mut Steady).unwrap();
        assert!(!m.chunk_path(base, 0).exists(), "only what was missing");
        let b = std::fs::read(m.chunk_path(base, 1)).unwrap();
        assert_eq!(i16::from_le_bytes([b[500], b[501]]), 1995);
    }

    #[test]
    fn a_shelf_render_carries_on_past_a_paragraph_the_voice_cannot_speak() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let paras = ["one".to_string(), "f".repeat(60), "three".to_string()];
        let m = session::new_session(base, "T", "s", "kokoro", "v", &paras).unwrap();
        let mut eng = crate::engine::Picky { budget: 40, refuses: "\0", spoke: vec![] };
        render_chunks(base, &m, &[0, 1, 2], &mut eng).unwrap();
        let sc = build_sidecar(base, &m).unwrap();
        assert!((sc["duration"].as_f64().unwrap() - 0.5).abs() < 0.005, "{}", sc["duration"]);
        assert_eq!(sc["paragraphs"][1]["text"], paras[1], "the text is untouched");

        let mut dead = crate::engine::Picky { budget: 0, refuses: "\0", spoke: vec![] };
        assert!(render_chunks(base, &m, &[0], &mut dead).is_err(), "a dead voice still fails the render");
    }

    #[test]
    fn remove_item_deletes_files_and_state() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("shelf")).unwrap();
        std::fs::write(base.join("shelf/book.ogg"), b"x").unwrap();
        std::fs::write(base.join("shelf/book.json"), r#"{"title":"Book"}"#).unwrap();
        let mut st = crate::session::load_state(base);
        st.shelf_resume.insert("book".into(), 42.0);
        crate::session::save_state(base, &st).unwrap();

        let title = remove_item(base, "book").unwrap();

        assert_eq!(title, "Book");
        assert!(!base.join("shelf/book.ogg").exists());
        assert!(!base.join("shelf/book.json").exists());
        assert!(crate::session::load_state(base).shelf_resume.is_empty());
    }

    #[test]
    fn rm_by_index_and_range_check() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("shelf")).unwrap();
        std::fs::write(base.join("shelf/a.ogg"), b"x").unwrap();
        assert!(rm(base, 2).is_err());
        assert!(rm(base, 0).is_err());
        rm(base, 1).unwrap();
        assert!(!base.join("shelf/a.ogg").exists());
    }

    #[test]
    fn play_out_of_range_errors() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("shelf")).unwrap();
        assert!(play(dir.path(), 1).is_err());
    }

    #[test]
    fn a_position_at_the_end_means_start_again() {
        assert_eq!(start_position(Some(10.0), Some(100.0)), Some(10.0));
        assert_eq!(start_position(Some(98.5), Some(100.0)), None);
        assert_eq!(start_position(Some(140.0), Some(100.0)), None);
        assert_eq!(start_position(Some(10.0), None), Some(10.0)); // no sidecar duration
        assert_eq!(start_position(None, Some(100.0)), None);
    }

    fn fake_item(base: &Path, slug: &str, title: &str) {
        std::fs::create_dir_all(shelf_dir(base)).unwrap();
        std::fs::write(shelf_dir(base).join(format!("{slug}.ogg")), b"x").unwrap();
        std::fs::write(shelf_dir(base).join(format!("{slug}.json")),
            format!(r#"{{"title":"{title}","duration":10.0,"paragraphs":[]}}"#)).unwrap();
    }

    #[test]
    fn unique_slug_never_collides() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(unique_slug(dir.path(), "My Book"), "my-book");
        fake_item(dir.path(), "my-book", "My Book");
        assert_eq!(unique_slug(dir.path(), "My Book"), "my-book-2");
        std::fs::write(shelf_dir(dir.path()).join("my-book-2.rendering"), "sid").unwrap();
        assert_eq!(unique_slug(dir.path(), "My Book"), "my-book-3");
    }

    #[test]
    fn rename_changes_only_the_title() {
        let dir = tempfile::tempdir().unwrap();
        fake_item(dir.path(), "a", "Old");
        rename_item(dir.path(), "a", "  New name ").unwrap();
        let v: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(shelf_dir(dir.path()).join("a.json")).unwrap()).unwrap();
        assert_eq!(v["title"], "New name");
        assert_eq!(v["duration"], 10.0);
        assert!(rename_item(dir.path(), "a", "   ").is_err());
        assert!(rename_item(dir.path(), "missing", "X").is_err());
        let mut names: Vec<String> = std::fs::read_dir(shelf_dir(dir.path())).unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, vec!["a.json", "a.ogg"], "no temporary file left behind");
    }

    #[test]
    fn trash_restore_and_purge() {
        let dir = tempfile::tempdir().unwrap();
        fake_item(dir.path(), "a", "A");
        fake_item(dir.path(), "b", "B");
        let mut st = session::load_state(dir.path());
        st.shelf_resume.insert("a".into(), 5.0);
        st.shelf_resume.insert("b".into(), 6.0);
        session::save_state(dir.path(), &st).unwrap();

        assert_eq!(trash_item(dir.path(), "a").unwrap(), "A");
        assert!(!shelf_dir(dir.path()).join("a.ogg").exists());
        assert_eq!(session::load_state(dir.path()).shelf_resume["a"], 5.0, "place kept while undo is possible");

        restore_item(dir.path(), "a").unwrap();
        assert!(shelf_dir(dir.path()).join("a.ogg").exists());
        assert!(shelf_dir(dir.path()).join("a.json").exists());

        trash_item(dir.path(), "b").unwrap();
        purge_trash(dir.path()).unwrap();
        assert!(restore_item(dir.path(), "b").is_err());
        let st = session::load_state(dir.path());
        assert!(st.shelf_resume.contains_key("a") && !st.shelf_resume.contains_key("b"));
        purge_trash(dir.path()).unwrap(); // idempotent, and fine with nothing there
    }

    #[test]
    fn add_from_session_reuses_text_and_kinds_without_touching_the_session() {
        // add() would spawn a real render worker, so test the part that is ours:
        let dir = tempfile::tempdir().unwrap();
        let m = session::new_session_kinds(dir.path(), "Talk", "paste", "piper", "v",
            &["H".into(), "body".into()],
            &[session::ParaKind::Heading, session::ParaKind::Body]).unwrap();
        let ing = ingested_from_session(dir.path(), &m.id).unwrap();
        assert_eq!(ing.title, "Talk");
        assert_eq!(ing.paragraphs, vec!["H", "body"]);
        assert_eq!(ing.kinds, vec![session::ParaKind::Heading, session::ParaKind::Body]);
    }

    /// Session "Talk" of five paragraphs with a place saved at paragraph 3.
    fn talk(base: &Path, voice: &str) -> session::Manifest {
        let chunks: Vec<String> = (0..5).map(|i| format!("p{i}")).collect();
        let m = session::new_session(base, "Talk", "s", "kokoro", voice, &chunks).unwrap();
        session::update_state(base, |st| {
            st.resume.push(session::ResumePoint {
                session: m.id.clone(), chunk_idx: 3, secs: 1.5, title: "Talk".into(), saved_at: 9,
            });
        })
        .unwrap();
        m
    }

    fn save(base: &Path, id: &str, loaded: bool, player: Option<Mpv>) -> Result<Saved> {
        add_from_session_with(base, &Config::default(), id, loaded, || player, &|_, _| Ok(()))
    }

    /// What the worker leaves behind for `slug`: five paragraphs of 10 s.
    fn finish_render(base: &Path, slug: &str) {
        let paras: Vec<_> = (0..5).map(|i| serde_json::json!({"start": i * 10, "end": (i + 1) * 10, "text": "p"})).collect();
        std::fs::write(shelf_dir(base).join(format!("{slug}.ogg")), b"x").unwrap();
        std::fs::write(shelf_dir(base).join(format!("{slug}.json")),
            serde_json::json!({"title": "Talk", "duration": 50.0, "paragraphs": paras}).to_string()).unwrap();
        std::fs::remove_file(shelf_dir(base).join(format!("{slug}.rendering"))).unwrap();
    }

    #[test]
    fn saving_a_session_moves_it_and_its_place_to_the_shelf_once() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let m = talk(base, &Config::default().kokoro_voice);
        assert_eq!(save(base, &m.id, false, None).unwrap(), Saved::Started);
        assert!(shelf_dir(base).join("talk.rendering").exists());
        let st = session::load_state(base);
        assert!(st.resume.is_empty(), "it left Continue");
        assert_eq!(st.shelf_start["talk"], session::StartAt { chunk_idx: 3, secs: 1.5 });
        assert!(st.shelf_resume.is_empty(), "not listened to on the shelf yet, so not under Continue");

        assert_eq!(save(base, &m.id, false, None).unwrap(), Saved::AlreadyBeingMade);
        finish_render(base, "talk");
        assert_eq!(save(base, &m.id, false, None).unwrap(), Saved::AlreadyThere);
        assert_eq!(std::fs::read_dir(shelf_dir(base)).unwrap().count(), 2, "one item");
        purge_trash(base).unwrap(); // as every desk start does
        assert_eq!(save(base, &m.id, false, None).unwrap(), Saved::AlreadyThere);

        // Gone from the shelf, it can be saved again.
        trash_item(base, "talk").unwrap();
        restore_item(base, "talk").unwrap();
        assert_eq!(save(base, &m.id, false, None).unwrap(), Saved::AlreadyThere, "put back");
        trash_item(base, "talk").unwrap();
        purge_trash(base).unwrap();
        assert!(session::load_state(base).shelf_start.is_empty());
        assert_eq!(save(base, &m.id, false, None).unwrap(), Saved::Started);
    }

    #[test]
    fn a_save_whose_worker_cannot_start_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let m = talk(base, "v");
        let before = session::load_state(base);
        let r = add_from_session_with(base, &Config::default(), &m.id, false, || None, &|_, _| bail!("no setsid"));
        assert!(r.is_err());
        assert_eq!(session::load_state(base), before);
        assert_eq!(std::fs::read_dir(shelf_dir(base)).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(base.join("sessions")).unwrap().count(), 1);
    }

    #[test]
    fn giving_up_on_a_render_puts_what_came_from_continue_back_there() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let m = talk(base, &Config::default().kokoro_voice);
        save(base, &m.id, false, None).unwrap();
        dismiss_render(base, "talk").unwrap();
        let st = session::load_state(base);
        assert_eq!(st.resume.len(), 1, "back in Continue");
        let r = &st.resume[0];
        assert_eq!((r.session.as_str(), r.chunk_idx, r.secs, r.title.as_str()), (m.id.as_str(), 3, 1.5, "Talk"));
        assert!(r.saved_at > 9, "stamped now, so it does not expire at once");
        assert!(st.on_shelf.is_empty() && st.shelf_start.is_empty());
        assert_eq!(save(base, &m.id, false, None).unwrap(), Saved::Started, "and can be saved again");

        // Its own session gone: the render's has the same text.
        let render_id = std::fs::read_to_string(shelf_dir(base).join("talk.rendering")).unwrap();
        std::fs::remove_dir_all(m.dir(base)).unwrap();
        dismiss_render(base, "talk").unwrap();
        let st = session::load_state(base);
        assert_eq!((st.resume.len(), &st.resume[0].session, st.resume[0].chunk_idx), (1, &render_id, 3));
        assert!(dismiss_render(base, "talk").is_err());
    }

    #[test]
    fn giving_up_on_a_render_after_the_loaded_session_was_let_go_brings_it_back_too() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let m = talk(base, &Config::default().kokoro_voice);
        session::update_state(base, |st| session::activate(st, Some(m.id.clone()), None)).unwrap();
        save(base, &m.id, true, None).unwrap();
        session::update_state(base, |st| session::activate(st, None, None)).unwrap(); // the desk closes
        assert!(session::load_state(base).resume.is_empty());
        purge_trash(base).unwrap(); // and starts again
        dismiss_render(base, "talk").unwrap();
        assert_eq!(session::load_state(base).resume[0].chunk_idx, 3);

        // With a place of its own it keeps that one.
        save(base, &m.id, true, None).unwrap();
        session::update_state(base, |st| st.resume[0].chunk_idx = 4).unwrap();
        dismiss_render(base, "talk").unwrap();
        let st = session::load_state(base);
        assert_eq!((st.resume.len(), st.resume[0].chunk_idx), (1, 4));
    }

    #[test]
    fn a_render_and_the_session_it_came_from_survive_pruning() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let m = talk(base, "v");
        save(base, &m.id, false, None).unwrap();
        let render_id = std::fs::read_to_string(shelf_dir(base).join("talk.rendering")).unwrap();
        for i in 0..3 {
            std::fs::create_dir_all(base.join(format!("sessions/9999999999-{i}"))).unwrap();
        }
        session::prune_sessions(base, 2).unwrap();
        let has = |id: &str| base.join("sessions").join(id).exists();
        assert!(has(&render_id), "Try again needs it");
        assert!(has(&m.id), "giving up needs it");
        assert!(!has("9999999999-0"));
        finish_render(base, "talk");
        session::prune_sessions(base, 2).unwrap();
        assert!(!has(&m.id) && !has(&render_id), "done with");
    }

    #[test]
    fn a_save_that_cannot_be_written_down_starts_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let m = talk(base, "v");
        std::fs::create_dir_all(shelf_dir(base)).unwrap();
        let before = session::load_state(base);
        std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o555)).unwrap();
        let r = add_from_session_with(base, &Config::default(), &m.id, false, || None, &|_, _| panic!("a worker was started"));
        std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(r.is_err());
        assert_eq!(session::load_state(base), before);
        assert_eq!(std::fs::read_dir(shelf_dir(base)).unwrap().count(), 0, "nothing queued");
    }

    #[test]
    fn a_place_carried_by_another_voice_opens_at_the_start_of_the_paragraph() {
        let dir = tempfile::tempdir().unwrap();
        let m = talk(dir.path(), "some_other_voice");
        save(dir.path(), &m.id, false, None).unwrap();
        assert_eq!(session::load_state(dir.path()).shelf_start["talk"], session::StartAt { chunk_idx: 3, secs: 0.0 });
        let paras = serde_json::json!([{"start": 0.0, "end": 4.0}, {"start": 4.0, "end": 9.0}]);
        let at = |chunk_idx, secs| start_secs(&session::StartAt { chunk_idx, secs }, &paras);
        assert_eq!(at(1, 2.0), Some(6.0));
        assert_eq!(at(1, 5.5), Some(4.0), "past the paragraph's end: its start");
        assert_eq!(at(7, 0.0), None);
    }

    #[test]
    fn a_loaded_session_stays_in_continue_until_it_is_let_go_and_takes_its_place_along() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let m = talk(base, &Config::default().kokoro_voice);
        session::update_state(base, |st| session::activate(st, Some(m.id.clone()), None)).unwrap();
        // The player is further on than the saved place says.
        let sock = base.join("mpv.sock");
        let _rx = crate::play::tests::fake_mpv_with_props(&sock, &m.chunk_path(base, 2));
        save(base, &m.id, true, Some(Mpv::at(sock.clone()))).unwrap();
        let st = session::load_state(base);
        assert_eq!(st.shelf_start["talk"], session::StartAt { chunk_idx: 2, secs: 3.5 });
        assert_eq!(st.resume.len(), 1, "still where it was");
        finish_render(base, "talk");
        // It plays on, its place is saved, and then something else starts.
        session::update_state(base, |st| {
            st.resume[0].chunk_idx = 4;
            st.resume[0].secs = 2.0;
            session::activate(st, None, Some("other".into()));
        })
        .unwrap();
        let st = session::load_state(base);
        assert!(st.resume.is_empty(), "moved, not set aside");
        assert_eq!(st.shelf_start["talk"], session::StartAt { chunk_idx: 4, secs: 2.0 });
    }

    #[test]
    fn a_saved_session_heard_to_the_end_leaves_the_shelf_item_at_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let m = talk(base, "v");
        let activation = session::update_state(base, |st| {
            session::activate(st, Some(m.id.clone()), None);
            st.activation
        })
        .unwrap();
        save(base, &m.id, true, None).unwrap();
        assert!(session::load_state(base).shelf_start.contains_key("talk"));
        crate::play::mark_finished_if(base, activation, Some(&m.id), None).unwrap();
        let st = session::load_state(base);
        assert!(st.shelf_start.is_empty() && st.resume.is_empty());
    }

    #[test]
    fn a_shelf_item_opens_at_the_place_it_was_given_and_then_keeps_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let m = talk(base, &Config::default().kokoro_voice);
        save(base, &m.id, false, None).unwrap();
        finish_render(base, "talk");
        let sock = base.join("mpv.sock");
        let rx = crate::mpv::tests::fake_mpv(&sock);
        play_item_with(base, "talk", &Mpv::at(sock)).unwrap();
        let sent: Vec<String> = rx.try_iter().collect();
        assert!(sent.iter().any(|c| c.contains("\"seek\"") && c.contains("31.5")), "{sent:?}");
        let st = session::load_state(base);
        assert!(st.shelf_start.is_empty(), "used up");
        assert_eq!(st.shelf_resume["talk"], 31.5, "and kept, should it be stopped at once");
    }

    #[test]
    fn removing_or_trashing_the_playing_item_counts_as_a_change_of_item() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mpv.sock");
        let rx = crate::mpv::tests::fake_mpv(&sock);
        for (slug, trash) in [("a", false), ("b", true)] {
            fake_item(dir.path(), slug, "X");
            let mut st = session::load_state(dir.path());
            session::activate(&mut st, None, Some(slug.into()));
            session::save_state(dir.path(), &st).unwrap();
            let before = st.activation;
            let player = || Some(Mpv::at(sock.clone()));
            if trash {
                trash_item_with(dir.path(), slug, player).unwrap();
            } else {
                remove_item_with(dir.path(), slug, player).unwrap();
            }
            let st = session::load_state(dir.path());
            assert!(st.active_shelf.is_none());
            assert_eq!(st.activation, before.wrapping_add(1));
            let sent = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("no stop was sent");
            assert_eq!(sent, r#"{"command":["stop"]}"#, "the player is stopped");
        }
    }

    #[test]
    fn an_item_started_while_the_removed_one_is_being_stopped_stays_active() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        for (slug, trash) in [("a", false), ("b", true)] {
            fake_item(&base, slug, "X");
            session::update_state(&base, |st| session::activate(st, None, Some(slug.into()))).unwrap();
            // While the player is being reached, something else starts.
            let player = || {
                session::update_state(&base, |st| session::activate(st, None, Some("other".into()))).unwrap();
                None
            };
            if trash {
                trash_item_with(&base, slug, player).unwrap();
            } else {
                remove_item_with(&base, slug, player).unwrap();
            }
            assert_eq!(session::load_state(&base).active_shelf.as_deref(), Some("other"), "the start stands");
        }
    }

    #[test]
    fn removing_or_trashing_an_item_not_playing_leaves_the_player_alone() {
        let dir = tempfile::tempdir().unwrap();
        for (slug, trash) in [("a", false), ("b", true)] {
            fake_item(dir.path(), slug, "X");
            let no_player = || -> Option<Mpv> { panic!("the player was asked for") };
            if trash {
                trash_item_with(dir.path(), slug, no_player).unwrap();
            } else {
                remove_item_with(dir.path(), slug, no_player).unwrap();
            }
        }
    }

    #[test]
    fn unique_slug_avoids_names_held_in_the_trash() {
        let dir = tempfile::tempdir().unwrap();
        fake_item(dir.path(), "my-book", "My Book");
        trash_item(dir.path(), "my-book").unwrap();
        assert_eq!(unique_slug(dir.path(), "My Book"), "my-book-2");
    }

    #[test]
    fn trash_refuses_to_overwrite_what_is_already_in_the_trash() {
        let dir = tempfile::tempdir().unwrap();
        let trash = shelf_dir(dir.path()).join(".trash");
        std::fs::create_dir_all(&trash).unwrap();
        std::fs::write(trash.join("a.ogg"), b"old-audio").unwrap();
        std::fs::write(trash.join("a.json"), b"old-json").unwrap();
        fake_item(dir.path(), "a", "A");
        std::fs::write(shelf_dir(dir.path()).join("a.ogg"), b"live-audio").unwrap();
        assert!(trash_item(dir.path(), "a").is_err());
        assert_eq!(std::fs::read(trash.join("a.ogg")).unwrap(), b"old-audio");
        assert_eq!(std::fs::read(trash.join("a.json")).unwrap(), b"old-json");
        assert_eq!(std::fs::read(shelf_dir(dir.path()).join("a.ogg")).unwrap(), b"live-audio");
        assert!(shelf_dir(dir.path()).join("a.json").exists());
    }

    #[test]
    fn restore_comes_back_under_a_free_name_when_the_old_one_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        fake_item(dir.path(), "a", "A");
        let mut st = session::load_state(dir.path());
        st.shelf_resume.insert("a".into(), 5.0);
        st.shelf_resume_at.insert("a".into(), 77);
        session::save_state(dir.path(), &st).unwrap();
        trash_item(dir.path(), "a").unwrap();
        fake_item(dir.path(), "a", "New A");
        std::fs::write(shelf_dir(dir.path()).join("a.ogg"), b"live-audio").unwrap();

        assert_eq!(restore_item(dir.path(), "a").unwrap(), "a-2");
        let shelf = shelf_dir(dir.path());
        assert_eq!(std::fs::read(shelf.join("a.ogg")).unwrap(), b"live-audio");
        assert!(std::fs::read_to_string(shelf.join("a.json")).unwrap().contains("New A"));
        assert_eq!(std::fs::read(shelf.join("a-2.ogg")).unwrap(), b"x");
        assert!(std::fs::read_to_string(shelf.join("a-2.json")).unwrap().contains(r#""title":"A""#));
        let trash = shelf.join(".trash");
        assert!(!trash.join("a.ogg").exists() && !trash.join("a.json").exists(), "nothing left in the trash");
        let st = session::load_state(dir.path());
        assert_eq!(st.shelf_resume.get("a-2"), Some(&5.0), "the place moved with it");
        assert_eq!(st.shelf_resume_at.get("a-2"), Some(&77));
        assert!(!st.shelf_resume.contains_key("a"));
    }

    #[test]
    fn a_trash_whose_state_cannot_be_saved_leaves_the_shelf_as_it_was() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        fake_item(base, "a", "A");
        let mut st = session::load_state(base);
        session::activate(&mut st, None, Some("a".into()));
        session::save_state(base, &st).unwrap();
        // The state file is replaced through a new file beside it: with the
        // data folder read-only that fails, after the item has moved.
        std::fs::create_dir_all(trash_dir(base)).unwrap();
        std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o555)).unwrap();
        let r = trash_item(base, "a");
        std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(r.is_err());
        assert!(shelf_dir(base).join("a.ogg").exists() && shelf_dir(base).join("a.json").exists());
        assert!(!trash_dir(base).join("a.ogg").exists() && !trash_dir(base).join("a.json").exists());
        assert_eq!(session::load_state(base).active_shelf.as_deref(), Some("a"));
    }

    #[test]
    fn trash_and_restore_work_when_only_the_ogg_exists() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(shelf_dir(dir.path())).unwrap();
        std::fs::write(shelf_dir(dir.path()).join("a.ogg"), b"x").unwrap();
        assert_eq!(trash_item(dir.path(), "a").unwrap(), "a");
        assert_eq!(restore_item(dir.path(), "a").unwrap(), "a");
        assert!(shelf_dir(dir.path()).join("a.ogg").exists());
        assert!(!shelf_dir(dir.path()).join("a.json").exists());
        assert!(!shelf_dir(dir.path()).join(".trash/a.json").exists());
    }
}
