//! The first start of an account folder that never signed in: asks for the email, so the app can
//! tell a work or school account from a personal one before any browser opens (Rusty Teams'
//! `crates/app/src/views/cold_start_email.rs`, ADR 0031). Microsoft's user realm answers; with no
//! answer the work path starts, as in the Teams web client. A folder that ran the work path
//! before never shows this page (`account::load_or_detect`).

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::account::TeamsContext;
use crate::i18n::gettext;

/// Opens the page. `chosen` gets the account kind and the typed email once Microsoft answered.
pub fn show(
    app: &adw::Application,
    chosen: impl Fn(TeamsContext, String) + 'static,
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
        .title(gettext("Sign in to Teams"))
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

    email.connect_changed({
        let button = button.clone();
        move |email| button.set_sensitive(looks_like_email(&email.text()))
    });
    let chosen = Rc::new(chosen);
    button.connect_clicked({
        let email = email.clone();
        move |button| {
            let typed = email.text().trim().to_owned();
            if !looks_like_email(&typed) {
                return;
            }
            button.set_sensitive(false);
            button.set_label(&gettext("Checking…"));
            email.set_sensitive(false);
            let chosen = chosen.clone();
            glib::spawn_future_local(async move {
                let lookup = typed.clone();
                let realm =
                    crate::runtime::run(
                        async move { session::user_realm::lookup_realm(&lookup).await },
                    )
                    .await;
                // Offline or no answer: the work path, as an `Unknown` realm.
                let realm = match realm {
                    Some(Ok(realm)) => realm,
                    // The error is a string with the request's URL, which names the email:
                    // never logged.
                    Some(Err(_)) | None => {
                        log::info!("user realm not read: starting as a work account");
                        session::RealmKind::Unknown
                    }
                };
                chosen(TeamsContext::of_realm(realm), typed);
            });
        }
    });
    window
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
