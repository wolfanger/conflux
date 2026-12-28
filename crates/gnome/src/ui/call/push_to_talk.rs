//! Push to talk, as Rusty Teams (`crates/app-call-model/src/push_to_talk.rs`, the "Hold to talk
//! while muted" shortcut in `crates/app/src/views/shortcuts.rs`): hold Ctrl+Space while muted to
//! talk, let go to be muted again. It works in the main window and the call window, not while
//! typing in a text field. Wayland gives apps no global key grab, so it works only while a
//! Conflux window has focus.

use crate::i18n::gettext;
use std::cell::Cell;
use std::rc::{Rc, Weak};

use calling::MuteCommand;
use gtk::prelude::*;
use gtk::{gdk, glib};

use super::CallUi;

/// Rusty Teams' chip on the stage while the keys are held.
pub fn hint() -> String {
    gettext("Unmuted – release Ctrl+Space to mute")
}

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

/// The keys of push to talk in one window. Once a Ctrl+Space press was taken, Space is push to
/// talk's until it comes up: letting go of Ctrl first mutes, and Space's key repeat must not
/// reach the focused widget (on the microphone button it would toggle mute).
#[derive(Debug, Clone, Copy, Default)]
pub struct Keys {
    space_taken: bool,
}

impl Keys {
    /// A key went down or repeats. `take` asks the call to take a Ctrl+Space press.
    pub fn pressed(
        &mut self,
        key: gdk::Key,
        state: gdk::ModifierType,
        take: impl FnOnce() -> bool,
    ) -> glib::Propagation {
        if is_press(key, state) && take() {
            self.space_taken = true;
        }
        if key == gdk::Key::space && self.space_taken {
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    }

    /// A key came up: true when it ends push to talk.
    pub fn released(&mut self, key: gdk::Key) -> bool {
        if key == gdk::Key::space {
            self.space_taken = false;
        }
        is_release(key)
    }
}

/// Push to talk in `window`: Ctrl+Space outside a text field unmutes the muted call; letting go
/// of Space or Ctrl, or the window losing focus, mutes it again.
pub fn connect(window: &impl IsA<gtk::Window>, calls: Weak<CallUi>) {
    let window = window.as_ref();
    let controller = gtk::EventControllerKey::new();
    // Before the focused widget, which may have a use for Ctrl+Space of its own.
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let keys = Rc::new(Cell::new(Keys::default()));
    let weak_window = window.downgrade();
    let (press_keys, press_calls) = (keys.clone(), calls.clone());
    controller.connect_key_pressed(move |_, key, _, state| {
        let mut current = press_keys.get();
        let propagation = current.pressed(key, state, || {
            let typing = weak_window
                .upgrade()
                .and_then(|window| GtkWindowExt::focus(&window))
                .is_some_and(|focus| focus.is::<gtk::Text>() || focus.is::<gtk::TextView>());
            !typing
                && press_calls
                    .upgrade()
                    .is_some_and(|calls| calls.press_push_to_talk())
        });
        press_keys.set(current);
        propagation
    });
    let (release_keys, release_calls) = (keys.clone(), calls.clone());
    controller.connect_key_released(move |_, key, _, _| {
        let mut current = release_keys.get();
        let ends = current.released(key);
        release_keys.set(current);
        if ends && let Some(calls) = release_calls.upgrade() {
            calls.release_push_to_talk();
        }
    });
    window.add_controller(controller);
    window.connect_is_active_notify(move |window| {
        if !window.is_active() {
            // Space comes up in another window.
            keys.set(Keys::default());
            if let Some(calls) = calls.upgrade() {
                calls.release_push_to_talk();
            }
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

    #[test]
    fn space_repeating_after_ctrl_was_let_go_stays_with_push_to_talk() {
        use gdk::ModifierType as M;
        use glib::Propagation::{Proceed, Stop};
        let (mut keys, mut talk) = (Keys::default(), PushToTalk::default());
        let mut sent = Vec::new();
        // Ctrl+Space goes down while muted: unmuted, and the focused widget does not see it.
        let down = keys.pressed(gdk::Key::space, M::CONTROL_MASK, || {
            sent.extend(talk.press(true, true));
            true
        });
        assert_eq!(down, Stop);
        // Ctrl comes up first: muted again.
        assert!(keys.released(gdk::Key::Control_L));
        sent.extend(talk.release());
        // Space repeats without Ctrl: still push to talk's, not the microphone button's.
        for _ in 0..3 {
            assert_eq!(keys.pressed(gdk::Key::space, M::empty(), || false), Stop);
        }
        // Space comes up: nothing more to mute, and the next Space is the focused widget's.
        assert!(keys.released(gdk::Key::space));
        sent.extend(talk.release());
        assert_eq!(keys.pressed(gdk::Key::space, M::empty(), || false), Proceed);
        assert_eq!(sent, [MuteCommand::Unmute, MuteCommand::Mute]);
    }

    #[test]
    fn a_press_the_call_does_not_take_leaves_space_alone() {
        use gdk::ModifierType as M;
        use glib::Propagation::Proceed;
        let mut keys = Keys::default();
        // Typing in a text field, or no call: Ctrl+Space and the Space after it go on.
        assert_eq!(
            keys.pressed(gdk::Key::space, M::CONTROL_MASK, || false),
            Proceed
        );
        assert!(keys.released(gdk::Key::Control_L));
        assert_eq!(keys.pressed(gdk::Key::space, M::empty(), || false), Proceed);
    }
}
