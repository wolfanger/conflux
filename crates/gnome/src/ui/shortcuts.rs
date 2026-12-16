//! Keyboard Shortcuts (Ctrl+?): every key the app answers to, as the HIG asks.
//! `GtkShortcutsWindow`: libadwaita 1.7 has no shortcuts dialog yet (that is 1.8).

use gtk::glib;

/// (group, [(what it does, accelerator)])
const GROUPS: &[(&str, &[(&str, &str)])] = &[
    (
        "General",
        &[
            ("Search", "<Control>f"),
            ("New Chat", "<Control>n"),
            ("Preferences", "<Control>comma"),
            ("Keyboard Shortcuts", "<Control>question"),
            ("Close Window", "<Control>w"),
            ("Quit", "<Control>q"),
        ],
    ),
    (
        "Conversation",
        &[
            ("Audio Call", "<Alt><Shift>a"),
            ("Video Call", "<Alt><Shift>v"),
            ("Shared Files and Media", "<Alt><Shift>s"),
        ],
    ),
    (
        "Writing",
        &[
            ("Send", "Return"),
            ("New Line", "<Shift>Return"),
            ("Show Formatting", "<Control><Shift>x"),
            ("Send With Formatting Shown", "<Control>Return"),
            ("Bold", "<Control>b"),
            ("Italic", "<Control>i"),
            ("Underline", "<Control>u"),
            ("Cancel Reply or Edit", "Escape"),
        ],
    ),
    (
        "Calls",
        &[
            ("Mute or Unmute", "<Control><Shift>m"),
            ("Hold to Talk While Muted", "<Control>space"),
            ("Camera On or Off", "<Control><Shift>o"),
            ("Share Screen", "<Control><Shift>e"),
            ("Raise or Lower Hand", "<Control><Shift>k"),
            ("Live Captions On or Off", "<Alt><Shift>c"),
            ("Zoom In on Shared Content", "<Alt><Shift>equal"),
            ("Zoom Out on Shared Content", "<Alt><Shift>minus"),
            ("Reset Zoom on Shared Content", "<Alt><Shift>0"),
            ("Leave or Hang Up", "<Control><Shift>h"),
            ("Accept Call", "<Control><Shift>s"),
            ("Accept With Video", "<Control><Shift>a"),
            ("Decline Call", "<Control><Shift>d"),
        ],
    ),
];

fn escape(text: &str) -> String {
    glib::markup_escape_text(text).to_string()
}

fn interface() -> String {
    let mut groups = String::new();
    for (title, keys) in GROUPS {
        groups.push_str(&format!(
            "<child><object class=\"GtkShortcutsGroup\"><property name=\"title\">{}</property>",
            escape(title)
        ));
        for (name, accelerator) in *keys {
            groups.push_str(&format!(
                "<child><object class=\"GtkShortcutsShortcut\">\
                 <property name=\"title\">{}</property>\
                 <property name=\"accelerator\">{}</property></object></child>",
                escape(name),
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

#[allow(deprecated)]
pub fn window() -> Option<gtk::ShortcutsWindow> {
    gtk::Builder::from_string(&interface()).object("shortcuts")
}
