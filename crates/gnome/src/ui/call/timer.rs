//! The meeting's shared countdown timer, after Rusty Teams' `call_timer.rs`: everyone in the meeting
//! sees it in the header; organizers and presenters set it, pause it and take it away.

use std::cell::Cell;

use adw::prelude::*;
use calling::meeting_timer::{TimerStatus, TimerTone, format_countdown, now_epoch_ms};
use calling::{MeetingTimerAction, MeetingTimerState};
use gtk::{gio, glib};

use crate::i18n::gettext;

const MINUTE_MS: u64 = 60_000;
const LONGEST_MINUTES: f64 = (calling::MAX_TIMER_DURATION_MS / MINUTE_MS) as f64;
const DEFAULT_MINUTES: f64 = (calling::DEFAULT_TIMER_DURATION_MS / MINUTE_MS) as f64;

/// The countdown in the call's header: a menu for those who may change it, plain text for others.
pub struct TimerView {
    pub root: gtk::Box,
    button: gtk::MenuButton,
    label: gtk::Label,
    /// What the menu was built for: building it again would close it.
    shown: Cell<Option<TimerStatus>>,
    /// The timer (its sequence number) seen counting down here.
    counting: Cell<Option<u64>>,
}

impl TimerView {
    pub fn new() -> TimerView {
        let button = gtk::MenuButton::builder()
            .tooltip_text(gettext("Meeting Timer"))
            .css_classes(["flat", "numeric"])
            .build();
        let label = gtk::Label::builder()
            .tooltip_text(gettext("Meeting Timer"))
            .css_classes(["heading", "numeric"])
            .build();
        let root = gtk::Box::builder()
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        root.append(&button);
        root.append(&label);
        TimerView {
            root,
            button,
            label,
            shown: Cell::default(),
            counting: Cell::default(),
        }
    }

    /// After the timer, or who may change it, changed.
    pub fn refresh(&self, timer: Option<&MeetingTimerState>, can_edit: bool) {
        self.root.set_visible(timer.is_some());
        self.button.set_visible(can_edit);
        self.label.set_visible(!can_edit);
        let Some(timer) = timer else {
            self.button.popdown();
            self.counting.set(None);
            return;
        };
        if self.shown.replace(Some(timer.status)) != Some(timer.status) {
            self.button.set_menu_model(Some(&menu(timer.status)));
        }
        self.tick(timer);
    }

    /// True once, when a timer seen counting down here reaches zero: who joins or resumes it after
    /// that hears nothing.
    pub fn rings(&self, timer: &MeetingTimerState, now_ms: i64) -> bool {
        if timer.status != TimerStatus::InProgress {
            self.counting.set(None);
            return false;
        }
        rings(
            &self.counting,
            timer.sequence_number,
            timer.remaining_ms(now_ms),
        )
    }

    /// The time left now.
    pub fn tick(&self, timer: &MeetingTimerState) {
        let now = now_epoch_ms();
        let text = format_countdown(timer.remaining_ms(now));
        self.button.set_label(&text);
        self.label.set_label(&text);
        let tone = match timer.tone(now) {
            TimerTone::Normal => None,
            TimerTone::Warning => Some("warning"),
            TimerTone::Overtime => Some("error"),
        };
        for class in ["warning", "error"] {
            if tone == Some(class) {
                self.root.add_css_class(class);
            } else {
                self.root.remove_css_class(class);
            }
        }
    }
}

fn rings(counting: &Cell<Option<u64>>, timer: u64, remaining_ms: i64) -> bool {
    if remaining_ms > 0 {
        counting.set(Some(timer));
        return false;
    }
    counting.take() == Some(timer)
}

fn menu(status: TimerStatus) -> gio::Menu {
    let menu = gio::Menu::new();
    let entry = |label: &str, key: &str| {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some("call.timer"), Some(&key.to_variant()));
        menu.append_item(&item);
    };
    if status == TimerStatus::Paused {
        entry(&gettext("Resume"), "resume");
    } else {
        entry(&gettext("Pause"), "pause");
    }
    entry(&gettext("Reset"), "reset");
    entry(&gettext("Cancel Timer"), "cancel");
    menu
}

/// What an entry of the header's menu does.
pub fn action_from_key(key: &str) -> Option<MeetingTimerAction> {
    Some(match key {
        "pause" => MeetingTimerAction::Pause,
        "resume" => MeetingTimerAction::Resume,
        "reset" => MeetingTimerAction::Reset,
        "cancel" => MeetingTimerAction::Cancel,
        _ => return None,
    })
}

/// Asks for the minutes, then starts the timer for everyone.
pub fn ask(parent: &impl IsA<gtk::Widget>, start: impl Fn(MeetingTimerAction) + 'static) {
    let minutes = adw::SpinRow::with_range(1., LONGEST_MINUTES, 1.);
    minutes.set_title(&gettext("Minutes"));
    minutes.set_value(DEFAULT_MINUTES);
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.append(&minutes);
    let alert = adw::AlertDialog::new(
        Some(&gettext("Start a Timer")),
        Some(&gettext("Everyone in the meeting sees the time left.")),
    );
    alert.set_extra_child(Some(&list));
    alert.add_response("cancel", &gettext("Cancel"));
    alert.add_response("start", &gettext("Start"));
    alert.set_response_appearance("start", adw::ResponseAppearance::Suggested);
    alert.set_default_response(Some("start"));
    alert.set_close_response("cancel");
    alert.connect_response(
        Some("start"),
        glib::clone!(
            #[weak]
            minutes,
            move |_, _| {
                start(MeetingTimerAction::Start {
                    duration_ms: minutes.value() as u64 * MINUTE_MS,
                });
            }
        ),
    );
    alert.present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timer_seen_counting_down_rings_once_at_zero() {
        let counting = Cell::new(None);
        assert!(!rings(&counting, 1, 0), "it was over before");
        assert!(!rings(&counting, 1, 900));
        assert!(rings(&counting, 1, -100));
        assert!(!rings(&counting, 1, -1100));
        assert!(!rings(&counting, 2, 500));
        assert!(!rings(&counting, 3, -1), "another timer");
    }

    #[test]
    fn every_menu_entry_has_an_action() {
        for key in ["pause", "resume", "reset", "cancel"] {
            assert!(action_from_key(key).is_some(), "{key}");
        }
        assert_eq!(action_from_key("start"), None);
    }
}
