//! Change Picture: your own picture, as everybody in the organization sees it.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib};
use teams_core::GroupPicture;

use super::Ctx;
use super::form::{Form, PictureOf, pick_picture, went_wrong};
use crate::backend::Command;
use crate::calls::meeting::not_connected;
use crate::i18n::gettext;

#[derive(Clone)]
enum Change {
    Picture(GroupPicture),
    Remove,
}

/// What Save would do, or why there is nothing to save.
#[derive(Default)]
struct State {
    /// The organization's answer: none until it came, or why the picture stays as it is.
    allowed: Option<Result<(), String>>,
    change: Option<Change>,
}

impl State {
    fn ready(&self) -> Result<bool, String> {
        match &self.allowed {
            None => Ok(false),
            Some(Err(problem)) => Err(problem.clone()),
            Some(Ok(())) => Ok(self.change.is_some()),
        }
    }
}

/// Why it did not work. The other reasons are in the log.
fn problem(error: String) -> String {
    if error == not_connected() {
        error
    } else {
        went_wrong()
    }
}

/// What the organization's answer means here.
fn permission(answer: Result<bool, String>) -> Result<(), String> {
    match answer {
        Ok(true) => Ok(()),
        Ok(false) => Err(gettext(
            "Your organization doesn't allow changing your picture.",
        )),
        Err(error) => Err(problem(error)),
    }
}

async fn may_change(context: &Ctx) -> Result<(), String> {
    let (reply, answer) = async_channel::bounded(1);
    context.backend.send(Command::MayChangePicture(reply));
    permission(
        answer
            .recv()
            .await
            .unwrap_or_else(|error| Err(error.to_string())),
    )
}

async fn save(context: &Ctx, change: Change) -> Result<(), String> {
    let (reply, answer) = async_channel::bounded(1);
    let picture = match change {
        Change::Picture(picture) => Some(picture),
        Change::Remove => None,
    };
    context
        .backend
        .send(Command::ChangeOwnPicture { picture, reply });
    match answer.recv().await {
        Ok(answer) => answer.map_err(problem),
        Err(_) => Err(went_wrong()),
    }
}

pub fn open(context: &Ctx, near: &gtk::Widget) {
    let form = Form::new(&gettext("Change Picture"), &gettext("Save"));
    // Room for the line that says what is wrong.
    form.dialog.set_content_height(380);
    let state = Rc::new(RefCell::new(State::default()));

    let name = context.backend.my_name().unwrap_or_default();
    let preview = context.avatar(context.me().as_deref(), &name, 128);
    let had_picture = preview.custom_image().is_some();
    preview.set_halign(gtk::Align::Center);
    let choose = gtk::Button::builder()
        .label(gettext("Choose Picture…"))
        .css_classes(["pill"])
        .sensitive(false)
        .build();
    let remove = gtk::Button::builder()
        .label(gettext("Remove Picture"))
        .css_classes(["pill"])
        .sensitive(false)
        .build();
    let buttons = adw::WrapBox::builder()
        .child_spacing(12)
        .line_spacing(12)
        .align(0.5)
        .build();
    buttons.append(&choose);
    buttons.append(&remove);
    let note = gtk::Label::builder()
        .label(gettext("Everyone in your organization sees your picture."))
        .wrap(true)
        .justify(gtk::Justification::Center)
        .css_classes(["dimmed"])
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .build();
    content.append(&preview);
    content.append(&buttons);
    content.append(&note);
    form.group("").add(&content);

    let ready = state.clone();
    form.set_ready(move || ready.borrow().ready());

    let weak = Rc::downgrade(&form);
    let (chosen, shown, removes) = (state.clone(), preview.clone(), remove.clone());
    choose.connect_clicked(move |button| {
        let (weak, chosen) = (weak.clone(), chosen.clone());
        let (shown, removes) = (shown.clone(), removes.clone());
        pick_picture(button.upcast_ref(), PictureOf::Profile, move |picked| {
            // A picture chosen while another is saved would be lost with the dialog.
            let Some(form) = weak.upgrade().filter(|form| !form.busy.get()) else {
                return;
            };
            let picked = picked.and_then(|picture| {
                gdk::Texture::from_bytes(&glib::Bytes::from(&picture.jpeg))
                    .map(|texture| (picture, texture))
                    .map_err(|_| went_wrong())
            });
            match picked {
                Ok((picture, texture)) => {
                    shown.set_custom_image(Some(&texture));
                    removes.set_sensitive(true);
                    chosen.borrow_mut().change = Some(Change::Picture(picture));
                    form.check();
                }
                Err(problem) => form.say(Some(&problem)),
            }
        });
    });

    let weak = Rc::downgrade(&form);
    let removed = state.clone();
    remove.connect_clicked(move |button| {
        preview.set_custom_image(gdk::Paintable::NONE);
        let picked = matches!(removed.borrow().change, Some(Change::Picture(_)));
        // Without a picture before, this only takes back the one just chosen.
        let undo = picked && !had_picture;
        button.set_sensitive(undo);
        removed.borrow_mut().change = (!undo).then_some(Change::Remove);
        if let Some(form) = weak.upgrade() {
            form.check();
        }
    });

    let (sender, saved) = (context.clone(), state.clone());
    form.submit(move || {
        let (context, change) = (sender.clone(), saved.borrow().change.clone()?);
        let buttons = buttons.clone();
        buttons.set_sensitive(false);
        Some(async move {
            let answer = save(&context, change).await;
            buttons.set_sensitive(true);
            answer
        })
    });
    form.present(near);

    let (weak, context) = (Rc::downgrade(&form), context.clone());
    glib::spawn_future_local(async move {
        let allowed = may_change(&context).await;
        let Some(form) = weak.upgrade() else {
            return;
        };
        choose.set_sensitive(allowed.is_ok());
        // Also without a picture here: it may have been set elsewhere since this one was fetched.
        remove.set_sensitive(allowed.is_ok());
        state.borrow_mut().allowed = Some(allowed);
        form.check();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_waits_for_the_organization_and_for_a_change() {
        let mut state = State {
            change: Some(Change::Remove),
            ..State::default()
        };
        assert_eq!(state.ready(), Ok(false), "not known yet");
        state.allowed = Some(permission(Ok(true)));
        assert_eq!(state.ready(), Ok(true));
        state.change = None;
        assert_eq!(state.ready(), Ok(false), "nothing to save");
        state.allowed = Some(permission(Ok(false)));
        assert_eq!(
            state.ready().unwrap_err(),
            "Your organization doesn't allow changing your picture."
        );
        state.allowed = Some(permission(Err("offline".to_owned())));
        assert_eq!(state.ready(), Err(went_wrong()));
        state.allowed = Some(permission(Err(not_connected())));
        assert_eq!(state.ready(), Err(not_connected()));
    }
}
