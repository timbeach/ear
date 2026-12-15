//! Test support shared by the desk's tests.

/// Forbid the owner's real player for the rest of this test process. The
/// desk's tests link the engine built normally, where the engine's own
/// test-only refusal is not compiled in, so every desk test that calls into
/// the engine (or a helper that does) calls this first. Once called,
/// `ear::mpv::Mpv::connect` and `connect_or_spawn` refuse and nothing is
/// sent to the real socket. It cannot be undone.
pub(crate) fn no_real_player() {
    ear::mpv::forbid_real_player();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn after_no_real_player_the_engine_cannot_reach_the_player() {
        no_real_player();
        assert!(ear::mpv::real_player_forbidden());
        let e = ear::mpv::Mpv::connect().err().expect("connect must refuse");
        assert!(e.to_string().contains("tests never touch the real player"), "{e}");
        assert!(ear::mpv::Mpv::connect_or_spawn().is_err());
        assert!(ear::mpv::Mpv::at(ear::mpv::Mpv::socket_path()).get_prop("mpv-version").is_err());
    }
}
