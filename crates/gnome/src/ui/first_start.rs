//! The first start of an account folder that never signed in, and Switch Account: asks for the
//! email, so the app can tell a work or school account from a personal one before any browser
//! opens (Rusty Teams' `crates/app/src/views/cold_start_email.rs`, ADR 0031). Microsoft's user
//! realm answers; what follows is `switch_account::plan`'s. A folder that ran the work path before
//! starts without this page (`account::load_or_detect`).

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use session::RealmKind;

use crate::i18n::gettext;

/// Opens the page, for Switch Account over the window of the account that stays until then.
/// `chosen` gets the typed email and what Microsoft says about it (`None`: no answer); the page
/// takes another email unless it is closed. The demo asks nobody: `realm` is its answer.
pub fn show(
    app: &adw::Application,
    over: Option<&adw::ApplicationWindow>,
    realm: Option<RealmKind>,
    chosen: impl Fn(&adw::ApplicationWindow, Option<RealmKind>, String) + 'static,
) -> adw::ApplicationWindow {
    let email = adw::EntryRow::builder()
        .title(gettext("Email Address"))
        .input_purpose(gtk::InputPurpose::Email)
        .activates_default(true)
        .build();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.append(&email);
    let button = gtk::Button::builder()
        .label(gettext("Continue"))
        .halign(gtk::Align::Center)
        .css_classes(["pill", "suggested-action"])
        .sensitive(false)
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(24)
        .build();
    content.append(&list);
    content.append(&button);
    let clamp = adw::Clamp::builder()
        .maximum_size(400)
        .child(&content)
        .build();
    let page = adw::StatusPage::builder()
        .icon_name(crate::APP_ID)
        .title(if over.is_some() {
            gettext("Switch Account")
        } else {
            gettext("Sign In to Teams")
        })
        .description(gettext(
            "Enter your email so the app can tell a work or school account from a personal one.",
        ))
        .child(&clamp)
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
    view.set_content(Some(&page));
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(crate::APP_NAME)
        .icon_name(crate::APP_ID)
        .default_width(560)
        .default_height(660)
        .content(&view)
        .default_widget(&button)
        .build();
    if let Some(over) = over {
        window.set_transient_for(Some(over));
        window.set_modal(true);
    }

    email.connect_changed({
        let button = button.clone();
        move |email| button.set_sensitive(looks_like_email(&email.text()))
    });
    let chosen = Rc::new(chosen);
    button.connect_clicked({
        let email = email.clone();
        let window = window.downgrade();
        move |button| {
            let typed = email.text().trim().to_owned();
            if !looks_like_email(&typed) {
                return;
            }
            button.set_sensitive(false);
            button.set_label(&gettext("Checking…"));
            email.set_sensitive(false);
            let chosen = chosen.clone();
            let (button, email, window) = (button.clone(), email.clone(), window.clone());
            glib::spawn_future_local(async move {
                let realm = match realm {
                    Some(realm) => Some(realm),
                    None => ask_microsoft(typed.clone()).await,
                };
                button.set_label(&gettext("Continue"));
                button.set_sensitive(true);
                email.set_sensitive(true);
                // Closed in the meantime: nobody waits for the answer.
                if let Some(window) = window.upgrade().filter(|window| window.is_visible()) {
                    chosen(&window, realm, typed);
                }
            });
        }
    });
    window
}

async fn ask_microsoft(email: String) -> Option<RealmKind> {
    let lookup = async move { session::user_realm::lookup_realm(&email).await };
    let realm = crate::runtime::run(lookup).await.and_then(Result::ok);
    if realm.is_none() {
        // The error is a string with the request's URL, which names the email: never logged.
        log::info!("user realm not read");
    }
    realm
}

/// Enough of an email to ask Microsoft about: something before and after one `@`.
fn looks_like_email(text: &str) -> bool {
    let text = text.trim();
    match text.split_once('@') {
        Some((name, domain)) => {
            !name.is_empty() && domain.contains('.') && !domain.contains('@') && !text.contains(' ')
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continue_waits_for_an_email() {
        assert!(looks_like_email(" ada@contoso.example "));
        assert!(!looks_like_email("ada"));
        assert!(!looks_like_email("@contoso.example"));
        assert!(!looks_like_email("ada@localhost"));
        assert!(!looks_like_email("ada@@contoso.example"));
        assert!(!looks_like_email("ada lovelace@contoso.example"));
    }
}
