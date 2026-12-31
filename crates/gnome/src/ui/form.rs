//! What dialogs share: a form with one button that sends it, questions, notices and the choice of a
//! picture.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use teams_core::{GroupPicture, MAX_GROUP_PICTURE_BYTES};

use crate::i18n::gettext;

pub fn went_wrong() -> String {
    gettext("Something went wrong. Please try again.")
}

/// Whether the form can be sent, or what is wrong with it.
type Ready = dyn Fn() -> Result<bool, String>;

/// A dialog with rows, a line for problems and one button that does it.
pub struct Form {
    pub dialog: adw::Dialog,
    page: adw::PreferencesPage,
    problem: gtk::Label,
    pub action: gtk::Button,
    pub busy: Cell<bool>,
    ready: RefCell<Option<Box<Ready>>>,
    near: RefCell<Option<gtk::Widget>>,
    closed: Cell<bool>,
}

impl Form {
    pub fn new(title: &str, action: &str) -> Rc<Form> {
        let page = adw::PreferencesPage::new();
        let problem = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .margin_start(24)
            .margin_end(24)
            .margin_bottom(18)
            .visible(false)
            .css_classes(["error"])
            .accessible_role(gtk::AccessibleRole::Alert)
            .build();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.set_vexpand(true);
        body.append(&page);
        body.append(&problem);
        let action = gtk::Button::builder()
            .label(action)
            .css_classes(["suggested-action"])
            .build();
        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .build();
        header.pack_start(&cancel);
        header.pack_end(&action);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&body));
        let dialog = adw::Dialog::builder()
            .title(title)
            .child(&view)
            .content_width(460)
            .default_widget(&action)
            .build();
        let closing = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = closing.upgrade() {
                dialog.close();
            }
        });
        Rc::new(Form {
            dialog,
            page,
            problem,
            action,
            busy: Cell::new(false),
            ready: RefCell::default(),
            near: RefCell::default(),
            closed: Cell::new(false),
        })
    }

    pub fn present(&self, near: &gtk::Widget) {
        self.near.replace(Some(near.clone()));
        self.dialog.present(Some(near));
    }

    /// Beside the button, or as a notice when the dialog was closed in the meantime.
    fn fail(&self, problem: &str) {
        let near = self.near.borrow().clone();
        match near.filter(|_| self.closed.get()) {
            Some(near) => toast(&near, problem),
            None => self.say(Some(problem)),
        }
    }

    pub fn group(&self, title: &str) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title(title).build();
        self.page.add(&group);
        group
    }

    pub fn say(&self, problem: Option<&str>) {
        self.problem.set_label(problem.unwrap_or_default());
        self.problem.set_visible(problem.is_some());
    }

    /// `ready`: whether it can be done now, or what is wrong with what was typed.
    pub fn set_ready(self: &Rc<Self>, ready: impl Fn() -> Result<bool, String> + 'static) {
        self.ready.replace(Some(Box::new(ready)));
        self.check();
    }

    pub fn check(&self) {
        let ready = match self.ready.borrow().as_ref() {
            Some(ready) => ready(),
            None => Ok(true),
        };
        self.say(ready.as_ref().err().map(String::as_str));
        let on = !self.busy.get() && ready.unwrap_or(false);
        self.action.set_sensitive(on);
    }

    pub fn checks(self: &Rc<Self>, row: &impl IsA<gtk::Editable>) {
        let form = Rc::downgrade(self);
        row.connect_changed(move |_| {
            if let Some(form) = form.upgrade() {
                form.check();
            }
        });
    }

    /// The dialog keeps the form while it is open; its button knows it only weakly.
    pub fn keep(self: &Rc<Self>) {
        let kept = RefCell::new(Some(self.clone()));
        self.dialog.connect_closed(move |_| {
            if let Some(form) = kept.take() {
                form.closed.set(true);
            }
        });
    }

    /// The button sends what `send` starts, one at a time: none closes the dialog, and so does an
    /// answer without a problem.
    pub fn submit<F>(self: &Rc<Self>, send: impl Fn() -> Option<F> + 'static)
    where
        F: Future<Output = Result<(), String>> + 'static,
    {
        let weak = Rc::downgrade(self);
        self.action.connect_clicked(move |_| {
            let Some(form) = weak.upgrade() else {
                return;
            };
            let Some(sent) = send() else {
                form.dialog.close();
                return;
            };
            form.busy.set(true);
            form.check();
            glib::spawn_future_local(async move {
                let answer = sent.await;
                form.busy.set(false);
                form.check();
                match answer {
                    Ok(()) => {
                        form.dialog.close();
                    }
                    Err(problem) => form.fail(&problem),
                }
            });
        });
        self.keep();
    }
}

pub fn entry(title: &str, text: &str) -> adw::EntryRow {
    adw::EntryRow::builder()
        .title(title)
        .text(text)
        .activates_default(true)
        .build()
}

/// Rows of which one is chosen.
pub fn choice(
    group: &adw::PreferencesGroup,
    options: &[(String, String)],
    selected: usize,
) -> Vec<gtk::CheckButton> {
    let mut checks: Vec<gtk::CheckButton> = Vec::new();
    for (index, (title, subtitle)) in options.iter().enumerate() {
        let check = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .active(index == selected)
            .build();
        check.set_group(checks.first());
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(title))
            .subtitle(glib::markup_escape_text(subtitle))
            .activatable_widget(&check)
            .build();
        row.add_prefix(&check);
        group.add(&row);
        checks.push(check);
    }
    checks
}

/// A question with one button that goes on.
pub fn confirm(
    near: &gtk::Widget,
    title: &str,
    text: &str,
    action: &str,
    extra: Option<&gtk::CheckButton>,
    then: impl Fn() + 'static,
) -> adw::AlertDialog {
    let alert = adw::AlertDialog::new(Some(title), Some(text));
    alert.add_responses(&[("cancel", &gettext("Cancel")), ("go", action)]);
    alert.set_response_appearance("go", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    if let Some(extra) = extra {
        alert.set_extra_child(Some(extra));
    }
    alert.connect_response(Some("go"), move |_, _| then());
    alert.present(Some(near));
    alert
}

/// A short notice over the window of this widget.
pub fn toast(near: &gtk::Widget, text: &str) {
    let overlay = near
        .ancestor(adw::ToastOverlay::static_type())
        .and_downcast::<adw::ToastOverlay>();
    match overlay {
        Some(overlay) => overlay.add_toast(
            adw::Toast::builder()
                .title(glib::markup_escape_text(text))
                .build(),
        ),
        None => log::warn!("no place for the notice: {text}"),
    }
}

/// Whose picture it is: Teams takes other files for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureOf {
    Chat,
    /// Yours or a team's.
    Profile,
}

/// Why these bytes are no picture for Teams, or the picture as it takes it.
fn picture_of(image: &[u8], whose: PictureOf) -> Result<GroupPicture, String> {
    let known = image.starts_with(b"\x89PNG") || image.starts_with(&[0xFF, 0xD8]);
    let prepared = match whose {
        PictureOf::Chat if !known => return Err(gettext("Choose a PNG or JPEG picture.")),
        PictureOf::Profile if !known && !image.starts_with(b"GIF8") => {
            return Err(gettext("Choose a PNG, JPEG or GIF picture."));
        }
        PictureOf::Chat => teams_core::prepare_group_picture(image),
        PictureOf::Profile => teams_core::prepare_profile_picture(image),
    };
    prepared.map_err(|error| {
        log::warn!("picture not usable: {error}");
        match error {
            teams_core::Error::ChatPicture(teams_core::PICTURE_TOO_SMALL) => {
                gettext("Choose a picture of at least 48 × 48 pixels.")
            }
            _ => gettext("This picture can't be used. Choose another one."),
        }
    })
}

async fn read_picture(file: gio::File, whose: PictureOf) -> Result<GroupPicture, String> {
    let unreadable = |error: glib::Error| {
        log::warn!("picture not read: {error}");
        gettext("The picture could not be opened.")
    };
    let info = file
        .query_info_future(
            gio::FILE_ATTRIBUTE_STANDARD_SIZE,
            gio::FileQueryInfoFlags::NONE,
            glib::Priority::DEFAULT,
        )
        .await
        .map_err(unreadable)?;
    if usize::try_from(info.size()).is_ok_and(|size| size > MAX_GROUP_PICTURE_BYTES) {
        return Err(gettext("Choose a picture smaller than 4 MB."));
    }
    let (image, _) = file.load_bytes_future().await.map_err(unreadable)?;
    gio::spawn_blocking(move || picture_of(&image, whose))
        .await
        .unwrap_or_else(|_| Err(went_wrong()))
}

/// Asks for a picture file; `then` gets it as Teams takes it, and a notice says why not.
pub fn choose_picture(
    near: &gtk::Widget,
    whose: PictureOf,
    then: impl Fn(&gtk::Widget, GroupPicture) + 'static,
) {
    let beside = near.clone();
    pick_picture(near, whose, move |picked| match picked {
        Ok(picture) => then(&beside, picture),
        Err(problem) => toast(&beside, &problem),
    });
}

/// Asks for a picture file; `then` gets it as Teams takes it, or why it does not. Not called when
/// nothing is chosen.
pub fn pick_picture(
    near: &gtk::Widget,
    whose: PictureOf,
    then: impl Fn(Result<GroupPicture, String>) + 'static,
) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&gettext("Pictures")));
    filter.add_mime_type("image/png");
    filter.add_mime_type("image/jpeg");
    if whose == PictureOf::Profile {
        filter.add_mime_type("image/gif");
    }
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let chooser = gtk::FileDialog::builder()
        .title(gettext("Change Picture"))
        .filters(&filters)
        .build();
    let window = near.root().and_downcast::<gtk::Window>();
    glib::spawn_future_local(async move {
        let Ok(file) = chooser.open_future(window.as_ref()).await else {
            return;
        };
        then(read_picture(file, whose).await);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn teams_takes_other_pictures_for_a_chat_than_for_a_person() {
        use PictureOf::{Chat, Profile};

        let pixels = image::RgbImage::new(30, 20);
        let mut png = Vec::new();
        pixels
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert!(picture_of(&png, Chat).is_ok());
        assert_eq!(
            picture_of(&png, Profile).unwrap_err(),
            "Choose a picture of at least 48 × 48 pixels."
        );
        assert_eq!(
            picture_of(b"RIFF", Profile).unwrap_err(),
            "Choose a PNG, JPEG or GIF picture."
        );
        assert_eq!(
            picture_of(b"GIF89a", Chat).unwrap_err(),
            "Choose a PNG or JPEG picture."
        );
        assert_eq!(
            picture_of(&png[..40], Chat).unwrap_err(),
            "This picture can't be used. Choose another one."
        );
    }
}
