//! The desk's keys, all read at the top of the frame before any widget:
//! Escape, which one function decides; the keys with Ctrl, which act
//! whatever has focus; and the bare keys, which act only while nothing has
//! keyboard focus.

use crate::player::{self, PlayerEvent};
use crate::poll::Phase;
use crate::reader::Page;
use crate::{no_text, picker, Desk};
use eframe::egui::{self, Key, Modifiers};

/// What one press of Escape does: the first of these that applies.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum EscapeDoes {
    ClosePicker,
    CloseMenu,
    CloseSheet,
    CancelRename,
    /// Close the shelf panel slid in over a narrow window.
    CloseShelf,
    BackToCurrent,
    LeaveField,
    Nothing,
}

/// What is open when Escape is pressed.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct EscapeIn {
    pub picker_open: bool,
    pub sheet_open: bool,
    /// A row menu or the reading settings.
    pub menu_open: bool,
    pub renaming: bool,
    /// The shelf panel slid in over a narrow window.
    pub shelf_open: bool,
    /// The reader shows and has stopped following the current paragraph.
    pub follow_suspended: bool,
    /// A text field had the keyboard when Escape was pressed.
    pub field_focused: bool,
}

/// The one place that decides what Escape does, so that one press never
/// does two things: the nearest open thing closes first.
pub fn escape_does(i: &EscapeIn) -> EscapeDoes {
    use EscapeDoes::*;
    let order = [
        (i.picker_open, ClosePicker),
        (i.menu_open, CloseMenu),
        (i.sheet_open, CloseSheet),
        (i.renaming, CancelRename),
        (i.shelf_open, CloseShelf),
        (i.follow_suspended, BackToCurrent),
        (i.field_focused, LeaveField),
    ];
    order.into_iter().find(|(open, _)| *open).map_or(Nothing, |(_, does)| does)
}

/// A fresh press of Escape, with no modifier, is among `events`. A held
/// key's repeats do not count, so holding Escape closes one thing only.
fn escape_pressed(events: &[egui::Event]) -> bool {
    events.iter().any(|e| {
        matches!(e, egui::Event::Key { key: Key::Escape, pressed: true, repeat: false, modifiers, .. }
            if modifiers.matches_logically(Modifiers::NONE))
    })
}

impl Desk {
    /// Every key the desk itself reads. Runs before any widget, so the keys
    /// it takes never reach one.
    pub(crate) fn keys(&mut self, ctx: &egui::Context) {
        self.escape(ctx);
        // The picker reads its own keys: take none.
        if picker::is_open(&self.file_dialog) {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::B)) {
            self.toggle_shelf(ctx);
        }
        self.composer_keys(ctx);
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        // Holding an arrow skips paragraphs, and holding a page key keeps
        // paging; every other key acts once per press.
        let reader = self.reader_shows();
        let (toggle, prev, next, slower, faster, page) = ctx.input_mut(|i| {
            let mut n = |k, repeats| presses(&mut i.events, k, repeats);
            let toggle = n(Key::Space, false);
            let (prev, next) = (n(Key::ArrowLeft, true), n(Key::ArrowRight, true));
            let (slower, faster) = (n(Key::OpenBracket, false), n(Key::CloseBracket, false));
            // The page keys are left alone where no reader shows.
            let mut page = None;
            // Nor while the slid-in shelf or the New sheet covers the reader.
            if reader && !self.shelf_slid_in && !self.composer.sheet_open {
                for (k, p) in [(Key::PageUp, Page::Up), (Key::PageDown, Page::Down), (Key::Home, Page::Top), (Key::End, Page::Bottom)] {
                    if n(k, true) > 0 {
                        page = Some(p);
                    }
                }
            }
            (toggle, prev, next, slower, faster, page)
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
        if let Some(p) = page {
            self.reader.page(p);
        }
    }

    /// The reader is what the main area shows: something is loaded and it
    /// has text.
    fn reader_shows(&self) -> bool {
        self.world.phase != Phase::Nothing && no_text(&self.world).is_none()
    }

    /// Escape, as `escape_does` decides. The open picker reads the key
    /// itself, so it is left for it; every other case takes the key, so
    /// nothing else sees it this frame.
    fn escape(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| escape_pressed(&i.events)) {
            return;
        }
        let door = self.world.phase == Phase::Nothing;
        let does = escape_does(&EscapeIn {
            picker_open: picker::is_open(&self.file_dialog),
            sheet_open: self.composer.sheet_open && !door,
            menu_open: egui::Popup::is_any_open(ctx),
            renaming: self.shelf.renaming(),
            shelf_open: self.shelf_slid_in,
            follow_suspended: self.reader_shows() && self.reader.follow_suspended(),
            // egui lets go of a focused field as the frame begins, before
            // this runs: what counts is whether one had the keyboard last frame.
            field_focused: self.field_focused || ctx.text_edit_focused(),
        });
        if does == EscapeDoes::ClosePicker {
            return;
        }
        ctx.input_mut(|i| presses(&mut i.events, Key::Escape, true));
        match does {
            EscapeDoes::CloseSheet => self.close_sheet(),
            // The menus would close on the key by themselves when drawn;
            // closing them here means nothing else can also act on it.
            EscapeDoes::CloseMenu => egui::Popup::close_all(ctx),
            EscapeDoes::CancelRename => self.shelf.cancel_rename(),
            EscapeDoes::CloseShelf => self.shelf_slid_in = false,
            // A key: back without the glide.
            EscapeDoes::BackToCurrent => self.reader.jump_to_current(),
            EscapeDoes::LeaveField => ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            }),
            EscapeDoes::ClosePicker | EscapeDoes::Nothing => {}
        }
    }

    /// The composer's keys, which act whatever has focus: Ctrl+N brings up
    /// the composer, Ctrl+O opens a file. With nothing focused, Ctrl+V brings
    /// up the composer with what was copied.
    pub(crate) fn composer_keys(&mut self, ctx: &egui::Context) {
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

    #[test]
    fn escape_closes_the_nearest_thing_first() {
        use EscapeDoes::*;
        let base = EscapeIn { picker_open: false, sheet_open: false, menu_open: false,
            renaming: false, shelf_open: false, follow_suspended: false, field_focused: false };
        assert_eq!(escape_does(&base), Nothing);
        assert_eq!(escape_does(&EscapeIn { field_focused: true, ..base }), LeaveField);
        assert_eq!(escape_does(&EscapeIn { follow_suspended: true, field_focused: true, ..base }), BackToCurrent);
        assert_eq!(escape_does(&EscapeIn { shelf_open: true, follow_suspended: true, field_focused: true, ..base }), CloseShelf);
        assert_eq!(escape_does(&EscapeIn { renaming: true, shelf_open: true, follow_suspended: true, ..base }), CancelRename);
        assert_eq!(escape_does(&EscapeIn { menu_open: true, renaming: true, shelf_open: true, ..base }), CloseMenu);
        // a menu floats over the sheet, so it closes first
        assert_eq!(escape_does(&EscapeIn { sheet_open: true, menu_open: true, follow_suspended: true, ..base }), CloseMenu);
        assert_eq!(escape_does(&EscapeIn { sheet_open: true, renaming: true, follow_suspended: true, ..base }), CloseSheet);
        assert_eq!(escape_does(&EscapeIn { picker_open: true, sheet_open: true, menu_open: true, ..base }), ClosePicker);
    }

    #[test]
    fn only_a_fresh_escape_press_counts() {
        let esc = |repeat, modifiers| Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat, modifiers };
        assert!(escape_pressed(&[esc(false, Modifiers::NONE)]));
        assert!(!escape_pressed(&[esc(true, Modifiers::NONE)]), "a held key's repeat closes nothing more");
        assert!(!escape_pressed(&[esc(false, Modifiers::COMMAND)]));
        assert!(!escape_pressed(&[key(Key::Space, false)]));
        assert!(escape_pressed(&[esc(true, Modifiers::NONE), esc(false, Modifiers::NONE)]));
    }
}
