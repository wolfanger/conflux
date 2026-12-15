//! Push to talk, as Rusty Teams (`crates/app-call-model/src/push_to_talk.rs`, the "Hold to talk
//! while muted" shortcut in `crates/app/src/views/shortcuts.rs`): hold Ctrl+Space while muted to
//! talk, let go to be muted again. It works in the main window and the call window, not while
//! typing in a text field. Wayland gives apps no global key grab, so it works only while a
//! Conflux window has focus.

use std::rc::Weak;

use calling::MuteCommand;
use gtk::prelude::*;
use gtk::{gdk, glib};

use super::CallUi;

/// Rusty Teams' chip on the stage while the keys are held.
pub const HINT: &str = "Unmuted – release Ctrl+Space to mute";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PushToTalk {
    held: bool,
}

impl PushToTalk {
    pub fn is_held(self) -> bool {
        self.held
    }

    /// The keys went down: unmutes a muted call once, key repeat included.
    pub fn press(&mut self, muted: bool, can_unmute: bool) -> Option<MuteCommand> {
        if self.held || !muted || !can_unmute {
            return None;
        }
        self.held = true;
        Some(MuteCommand::Unmute)
    }

    /// Mutes again what `press` unmuted.
    pub fn release(&mut self) -> Option<MuteCommand> {
        std::mem::take(&mut self.held).then_some(MuteCommand::Mute)
    }
}

/// Ctrl+Space, with no other modifier, as Rusty Teams binds it.
pub fn is_press(key: gdk::Key, state: gdk::ModifierType) -> bool {
    let modifiers = state
        & (gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::SHIFT_MASK
            | gdk::ModifierType::ALT_MASK
            | gdk::ModifierType::SUPER_MASK
            | gdk::ModifierType::META_MASK);
    key == gdk::Key::space && modifiers == gdk::ModifierType::CONTROL_MASK
}

/// Letting go of Space or of Ctrl ends it.
pub fn is_release(key: gdk::Key) -> bool {
    matches!(
        key,
        gdk::Key::space | gdk::Key::Control_L | gdk::Key::Control_R
    )
}

/// Push to talk in `window`: Ctrl+Space outside a text field unmutes the muted call; letting go
/// of Space or Ctrl, or the window losing focus, mutes it again.
pub fn connect(window: &impl IsA<gtk::Window>, calls: Weak<CallUi>) {
    let window = window.as_ref();
    let keys = gtk::EventControllerKey::new();
    // Before the focused widget, which may have a use for Ctrl+Space of its own.
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak_window = window.downgrade();
    let press_calls = calls.clone();
    keys.connect_key_pressed(move |_, key, _, state| {
        let typing = weak_window
            .upgrade()
            .and_then(|window| GtkWindowExt::focus(&window))
            .is_some_and(|focus| focus.is::<gtk::Text>() || focus.is::<gtk::TextView>());
        let taken = is_press(key, state)
            && !typing
            && press_calls
                .upgrade()
                .is_some_and(|calls| calls.press_push_to_talk());
        if taken {
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    let release_calls = calls.clone();
    keys.connect_key_released(move |_, key, _, _| {
        if is_release(key)
            && let Some(calls) = release_calls.upgrade()
        {
            calls.release_push_to_talk();
        }
    });
    window.add_controller(keys);
    window.connect_is_active_notify(move |window| {
        if !window.is_active()
            && let Some(calls) = calls.upgrade()
        {
            calls.release_push_to_talk();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressing_while_muted_unmutes_and_releasing_mutes_again() {
        let mut talk = PushToTalk::default();
        assert_eq!(talk.press(true, true), Some(MuteCommand::Unmute));
        assert!(talk.is_held());
        assert_eq!(talk.release(), Some(MuteCommand::Mute));
        assert!(!talk.is_held());
    }

    #[test]
    fn key_repeat_sends_one_unmute() {
        let mut talk = PushToTalk::default();
        assert!(talk.press(true, true).is_some());
        assert_eq!(talk.press(false, true), None);
        assert_eq!(talk.press(true, true), None);
    }

    #[test]
    fn pressing_while_unmuted_does_nothing_and_release_stays_quiet() {
        let mut talk = PushToTalk::default();
        assert_eq!(talk.press(false, true), None);
        assert_eq!(talk.release(), None);
    }

    #[test]
    fn listen_only_never_unmutes() {
        let mut talk = PushToTalk::default();
        assert_eq!(talk.press(true, false), None);
        assert_eq!(talk.release(), None);
    }

    #[test]
    fn only_ctrl_space_presses_and_either_key_lets_go() {
        use gdk::ModifierType as M;
        assert!(is_press(gdk::Key::space, M::CONTROL_MASK));
        // Caps Lock or a held mouse button do not matter.
        assert!(is_press(
            gdk::Key::space,
            M::CONTROL_MASK | M::LOCK_MASK | M::BUTTON1_MASK
        ));
        assert!(!is_press(gdk::Key::space, M::empty()));
        assert!(!is_press(gdk::Key::space, M::CONTROL_MASK | M::SHIFT_MASK));
        assert!(!is_press(gdk::Key::space, M::CONTROL_MASK | M::ALT_MASK));
        assert!(!is_press(gdk::Key::a, M::CONTROL_MASK));
        assert!(is_release(gdk::Key::space));
        assert!(is_release(gdk::Key::Control_L));
        assert!(is_release(gdk::Key::Control_R));
        assert!(!is_release(gdk::Key::Shift_L));
    }
}
