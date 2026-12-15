//! The desk's keys: the bare keys that act while nothing has keyboard focus,
//! and the composer's keys that act whatever has it.

use crate::player::{self, PlayerEvent};
use crate::poll::Phase;
use crate::{picker, Desk};
use eframe::egui;

impl Desk {
    /// Bare keys, acting only while nothing has keyboard focus. Runs before
    /// any widget, so the keys it takes never reach one.
    pub(crate) fn keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        // The picker reads its own keys (Escape cancels it): take none.
        if picker::is_open(&self.file_dialog) {
            return;
        }
        // An open menu closes on Escape by itself; leave the key to it.
        let menu_open = egui::Popup::is_any_open(ctx);
        use egui::Key;
        // Holding an arrow skips paragraphs; every other key acts once per press.
        let (toggle, prev, next, slower, faster, escape) = ctx.input_mut(|i| {
            let mut n = |k, repeats| presses(&mut i.events, k, repeats);
            (
                n(Key::Space, false),
                n(Key::ArrowLeft, true),
                n(Key::ArrowRight, true),
                n(Key::OpenBracket, false),
                n(Key::CloseBracket, false),
                !menu_open && n(Key::Escape, false) > 0,
            )
        });
        // The player's keys act only while it holds the item; Space also
        // continues or listens again where play does. They are taken either
        // way, so a press now does not reach a widget instead.
        if toggle % 2 == 1 && player::play_enabled(self.world.phase, self.continue_row().is_some()) {
            self.perform(PlayerEvent::Toggle);
        }
        if player::transport_live(self.world.phase) {
            if prev > 0 {
                self.perform(PlayerEvent::Prev);
            }
            if next > 0 {
                self.perform(PlayerEvent::Next);
            }
            let steps = faster as i32 - slower as i32;
            if faster + slower > 0 && steps != 0 {
                self.perform(PlayerEvent::Speed(player::step_speed(self.speed(), steps)));
            }
        }
        if escape {
            // A key: back without the glide.
            self.reader.jump_to_current();
        }
    }

    /// The composer's keys, which act whatever has focus: Escape closes the
    /// sheet, Ctrl+N brings up the composer, Ctrl+O opens a file. With
    /// nothing focused, Ctrl+V brings up the composer with what was copied.
    /// Runs before the bare keys, so Escape closing the sheet does not also
    /// move the reader.
    pub(crate) fn composer_keys(&mut self, ctx: &egui::Context) {
        if picker::is_open(&self.file_dialog) {
            return;
        }
        use egui::{Key, Modifiers};
        let door = self.world.phase == Phase::Nothing;
        let menu_open = egui::Popup::is_any_open(ctx);
        if self.composer.sheet_open && !door && !menu_open
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            self.close_sheet();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::N)) {
            self.show_composer();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O)) {
            self.pick_file();
        }
        // The window turns Ctrl+V into the clipboard's text before the desk
        // sees the key; a focused text field takes it as it is.
        if !ctx.egui_wants_keyboard_input() {
            let pasted = ctx.input_mut(|i| {
                let mut text = None;
                i.events.retain(|e| match e {
                    egui::Event::Paste(t) => {
                        text = Some(t.clone());
                        false
                    }
                    _ => true,
                });
                text
            });
            if let Some(text) = pasted {
                self.paste_in(text);
            }
        }
    }
}

/// Takes every press of `key` with no command modifier out of `events`, so
/// no widget sees it, and counts them; key repeats count only if `repeats`.
fn presses(events: &mut Vec<egui::Event>, key: egui::Key, repeats: bool) -> usize {
    let mut count = 0;
    events.retain(|e| match e {
        egui::Event::Key { key: k, pressed: true, repeat, modifiers, .. }
            if *k == key && modifiers.matches_logically(egui::Modifiers::NONE) =>
        {
            if repeats || !repeat {
                count += 1;
            }
            false
        }
        _ => true,
    });
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Key, Modifiers};

    fn key(k: Key, repeat: bool) -> Event {
        Event::Key { key: k, physical_key: None, pressed: true, repeat, modifiers: Modifiers::NONE }
    }

    #[test]
    fn held_keys_act_once_except_the_arrows() {
        // Space held: one press, then the system's repeats
        let mut ev = vec![key(Key::Space, false), key(Key::Space, true), key(Key::Space, true)];
        assert_eq!(presses(&mut ev, Key::Space, false), 1);
        assert!(ev.is_empty(), "the repeats are taken too, so no widget sees them");
        let mut ev = vec![key(Key::Space, true)];
        assert_eq!(presses(&mut ev, Key::Space, false), 0);
        // an arrow held keeps skipping
        let mut ev = vec![key(Key::ArrowRight, false), key(Key::ArrowRight, true)];
        assert_eq!(presses(&mut ev, Key::ArrowRight, true), 2);
        // a shortcut with Ctrl is not a bare key
        let mut ev = vec![Event::Key {
            key: Key::Space, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND,
        }];
        assert_eq!(presses(&mut ev, Key::Space, false), 0);
        assert_eq!(ev.len(), 1);
    }
}
