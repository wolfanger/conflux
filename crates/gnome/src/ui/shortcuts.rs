//! Keyboard Shortcuts (Ctrl+?): every key the app answers to, as the HIG asks.
//! `GtkShortcutsWindow`: libadwaita 1.7 has no shortcuts dialog yet (that is 1.8).

use crate::i18n::{gettext, gettext_noop};
use gtk::glib;

/// (group, [(what it does, accelerator)]), in English: `interface` translates them.
const GROUPS: &[(&str, &[(&str, &str)])] = &[
    (
        gettext_noop("General"),
        &[
            (gettext_noop("Search"), "<Control>f"),
            (gettext_noop("New Chat"), "<Control>n"),
            (gettext_noop("Mark All as Read"), "<Shift>Escape"),
            (gettext_noop("Chat Menu"), "Menu <Shift>F10"),
            (gettext_noop("Preferences"), "<Control>comma"),
            (gettext_noop("Keyboard Shortcuts"), "<Control>question"),
            (gettext_noop("Close Window"), "<Control>w"),
            (gettext_noop("Quit"), "<Control>q"),
        ],
    ),
    (
        gettext_noop("Conversation"),
        &[
            (gettext_noop("Audio Call"), "<Alt><Shift>a"),
            (gettext_noop("Video Call or Meet Now"), "<Alt><Shift>v"),
            (gettext_noop("Shared Files and Links"), "<Alt><Shift>s"),
        ],
    ),
    (
        gettext_noop("Messages"),
        &[
            (gettext_noop("Previous or Next Message"), "Up Down"),
            (gettext_noop("Message Menu"), "Menu <Shift>F10"),
        ],
    ),
    (
        gettext_noop("Writing"),
        &[
            (gettext_noop("Send"), "Return"),
            (gettext_noop("New Line"), "<Shift>Return"),
            (gettext_noop("Show Formatting"), "<Control><Shift>x"),
            (
                gettext_noop("Send With Formatting Shown"),
                "<Control>Return",
            ),
            (gettext_noop("Bold"), "<Control>b"),
            (gettext_noop("Italic"), "<Control>i"),
            (gettext_noop("Underline"), "<Control>u"),
            (gettext_noop("Cancel Reply or Edit"), "Escape"),
        ],
    ),
    (
        gettext_noop("Calls"),
        &[
            (gettext_noop("Mute or Unmute"), "<Control><Shift>m"),
            (gettext_noop("Hold to Talk While Muted"), "<Control>space"),
            (gettext_noop("Camera On or Off"), "<Control><Shift>o"),
            (
                gettext_noop("Background Blur On or Off"),
                "<Control><Shift>p",
            ),
            (gettext_noop("Share Screen"), "<Control><Shift>e"),
            (gettext_noop("Raise or Lower Hand"), "<Control><Shift>k"),
            (gettext_noop("Live Captions On or Off"), "<Alt><Shift>c"),
            (
                gettext_noop("Zoom In on Shared Content"),
                "<Alt><Shift>plus",
            ),
            (
                gettext_noop("Zoom Out on Shared Content"),
                "<Alt><Shift>minus",
            ),
            (
                gettext_noop("Reset Zoom on Shared Content"),
                "<Alt><Shift>0",
            ),
            (gettext_noop("Leave or Hang Up"), "<Control><Shift>h"),
            (gettext_noop("Accept Call"), "<Control><Shift>s"),
            (gettext_noop("Accept With Video"), "<Control><Shift>a"),
            (gettext_noop("Decline Call"), "<Control><Shift>d"),
        ],
    ),
];

/// What a personal account does not have here: these keys do nothing there, so they are left out.
const WORK_ONLY: &[&str] = &[
    "New Chat",
    "Chat Menu",
    "Audio Call",
    "Video Call or Meet Now",
    "Shared Files and Links",
];
const WORK_ONLY_GROUPS: &[&str] = &["Calls"];

fn escape(text: &str) -> String {
    glib::markup_escape_text(text).to_string()
}

fn interface(personal: bool) -> String {
    let mut groups = String::new();
    for (title, keys) in GROUPS {
        let keys: Vec<_> = keys
            .iter()
            .filter(|(name, _)| !(personal && WORK_ONLY.contains(name)))
            .collect();
        if keys.is_empty() || (personal && WORK_ONLY_GROUPS.contains(title)) {
            continue;
        }
        groups.push_str(&format!(
            "<child><object class=\"GtkShortcutsGroup\"><property name=\"title\">{}</property>",
            escape(&gettext(*title))
        ));
        for (name, accelerator) in keys {
            groups.push_str(&format!(
                "<child><object class=\"GtkShortcutsShortcut\">\
                 <property name=\"title\">{}</property>\
                 <property name=\"accelerator\">{}</property></object></child>",
                escape(&gettext(*name)),
                escape(accelerator)
            ));
        }
        groups.push_str("</object></child>");
    }
    format!(
        "<interface><object class=\"GtkShortcutsWindow\" id=\"shortcuts\">\
         <property name=\"modal\">True</property>\
         <child><object class=\"GtkShortcutsSection\">\
         <property name=\"section-name\">shortcuts</property>\
         <property name=\"max-height\">12</property>{groups}</object></child>\
         </object></interface>"
    )
}

/// `personal`: a personal account's keys, without calls and new chats.
#[allow(deprecated)]
pub fn window(personal: bool) -> Option<gtk::ShortcutsWindow> {
    gtk::Builder::from_string(&interface(personal)).object("shortcuts")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_personal_account_lists_no_call_keys() {
        let work = interface(false);
        let personal = interface(true);
        for name in [
            "Audio Call",
            "New Chat",
            "Chat Menu",
            "Mute or Unmute",
            ">Conversation<",
        ] {
            assert!(work.contains(name), "{name}");
            assert!(!personal.contains(name), "{name}");
        }
        assert!(personal.contains("Bold") && personal.contains("Search"));
    }
}
