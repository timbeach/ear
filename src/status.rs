use crate::mpv::Mpv;
use crate::session;
use std::path::Path;

pub fn status(base: &Path, short: bool) -> String {
    let idle = if short { String::new() } else { "idle".into() };
    let Ok(mpv) = Mpv::connect() else {
        return idle;
    };
    let pos = mpv.get_prop("playlist-pos").ok().and_then(|v| v.as_i64()).unwrap_or(-1);
    if pos < 0 {
        return idle;
    }
    let count = mpv.get_prop("playlist-count").ok().and_then(|v| v.as_i64()).unwrap_or(0);
    let paused = mpv.get_prop("pause").ok().and_then(|v| v.as_bool()).unwrap_or(false);
    let st = session::load_state(base);
    let manifest = st
        .active_session
        .as_ref()
        .and_then(|id| session::load_manifest(base, id).ok());
    // After a resume the playlist holds only the session tail; offset restores
    // absolute paragraph numbering against the manifest's full chunk count.
    let (shown_pos, shown_count, title) = match &manifest {
        Some(m) => (
            st.active_offset as i64 + pos + 1,
            m.chunks.len() as i64,
            m.title.clone(),
        ),
        None => (pos + 1, count, String::new()),
    };
    let icon = if paused { "⏸" } else { "▶" };
    format!("{icon} {shown_pos}/{shown_count} {title}").trim_end().to_string()
}
