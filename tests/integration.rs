//! Real-dependency smoke tests. Run explicitly:
//!   cargo test --test integration -- --ignored
use ear::config::Config;
use ear::engine::{piper_engine, Synth};

#[test]
#[ignore]
fn piper_synthesizes_real_audio() {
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
    let mpv = Mpv::connect_or_spawn().expect("mpv spawn");
    let v = mpv.get_prop("mpv-version").expect("get_property");
    assert!(v.as_str().unwrap_or("").contains("mpv"));
}
