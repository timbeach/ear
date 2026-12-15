//! Real-dependency smoke tests. Run explicitly:
//!   cargo test --test integration -- --ignored
//! These link the engine with the `forbid-real-player` feature (this
//! package's dev-dependencies turn it on), and each test also forbids the
//! owner's real player itself; a test that needs mpv runs one of its own.
use ear::config::Config;
use ear::engine::{piper_engine, Synth};

#[test]
fn the_test_build_refuses_the_real_player_by_itself() {
    // No forbid_real_player() here on purpose: the test build alone refuses.
    assert!(ear::mpv::BUILT_TO_FORBID_REAL_PLAYER, "this test build lacks the forbid-real-player feature");
    let e = ear::mpv::Mpv::connect().err().expect("connect must refuse");
    assert!(e.to_string().contains("tests never touch the real player"), "{e}");
    assert!(ear::mpv::Mpv::connect_or_spawn().is_err());
}

#[test]
fn after_forbidding_the_engine_cannot_reach_the_player() {
    ear::mpv::forbid_real_player();
    let e = ear::mpv::Mpv::connect().err().expect("connect must refuse");
    assert!(e.to_string().contains("tests never touch the real player"), "{e}");
    assert!(ear::mpv::Mpv::connect_or_spawn().is_err());
    assert!(ear::mpv::Mpv::connect_or_spawn_at(ear::mpv::Mpv::socket_path()).is_err());
}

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
    // A fresh folder, so this always starts a player of its own; if the
    // socket never appears, spawn_at kills that player before returning.
    let (mpv, child) = Mpv::spawn_at(dir.path().join("mpv.sock")).expect("mpv spawn");
    // Kill the player this test started, by its handle, however the test ends.
    struct Reap(std::process::Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let _reap = Reap(child);
    let v = mpv.get_prop("mpv-version").expect("get_property");
    assert!(v.as_str().unwrap_or("").contains("mpv"));
}
