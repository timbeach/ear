//! Test support shared by the desk's tests.

/// Forbid the owner's real player for the rest of this test process. The
/// desk's tests already link an engine built with the `forbid-real-player`
/// feature (`ear-desk`'s dev-dependencies turn it on), which refuses by
/// itself. Tests that call into the engine call this as well, which keeps
/// them safe even in a build where the feature is somehow off. Once called,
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

    #[test]
    fn the_test_build_refuses_the_real_player_by_itself() {
        // No forbid_real_player() here on purpose: the test build alone refuses.
        assert!(ear::mpv::BUILT_TO_FORBID_REAL_PLAYER, "this test build lacks the forbid-real-player feature");
        let e = ear::mpv::Mpv::connect().err().expect("connect must refuse");
        assert!(e.to_string().contains("tests never touch the real player"), "{e}");
        assert!(ear::mpv::Mpv::connect_or_spawn().is_err());
    }
}
