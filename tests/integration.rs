//! Real-dependency smoke tests. Run explicitly:
//!   cargo test --test integration -- --ignored
//! These link the engine built normally, so each test first forbids the
//! owner's real player; a test that needs mpv runs one of its own.
use ear::config::Config;
use ear::engine::{piper_engine, Synth};

#[test]
#[ignore]
fn piper_synthesizes_real_audio() {
    ear::mpv::forbid_real_player();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("hello.wav");
    let cfg = Config::default();
    let mut piper = piper_engine(&cfg, None);
    piper
        .synth_chunk("Hello from ear. This is the fast tier speaking.", &out)
        .expect("piper synth (needs `piper` + voice via `ear setup`)");
    let len = std::fs::metadata(&out).unwrap().len();
    assert!(len > 10_000, "wav suspiciously small: {len} bytes");
}

#[test]
#[ignore]
fn mpv_spawns_and_answers() {
    use ear::mpv::Mpv;
    ear::mpv::forbid_real_player();
    let dir = tempfile::tempdir().unwrap();
    let mpv = Mpv::connect_or_spawn_at(dir.path().join("mpv.sock")).expect("mpv spawn");
    let v = mpv.get_prop("mpv-version");
    let _ = mpv.cmd(vec![serde_json::json!("quit")]); // our own player, not the owner's
    assert!(v.expect("get_property").as_str().unwrap_or("").contains("mpv"));
}
