//! The incoming call window: who calls, Decline and Accept, plus Video for a video call. The
//! desktop notification carries the same buttons, in Teams' order; both go through the
//! `app.decline-call`, `app.accept-call` and `app.accept-video-call` actions.

use adw::prelude::*;
use calling::IncomingRing;

use crate::calls::Person;
use crate::i18n::{gettext, pgettext};
use crate::ui::Ctx;

/// Teams' texts.
pub fn subtitle(ring: &IncomingRing) -> String {
    match (ring.video, ring.is_group) {
        (true, _) => gettext("Incoming video call"),
        (false, true) => gettext("Incoming group audio call"),
        (false, false) => gettext("Incoming audio call"),
    }
}

/// A video ring offers Audio and Video, as Teams labels them; an audio ring just Accept.
pub fn accept_label(ring: &IncomingRing) -> String {
    if ring.video {
        pgettext("accept a call with", "Audio")
    } else {
        gettext("Accept")
    }
}

pub fn accept_video() -> String {
    pgettext("accept a call with", "Video")
}

pub struct RingWindow {
    pub window: adw::Window,
}

fn round_button(icon: &str, label: &str, class: &str, action: &str, ring_id: u64) -> gtk::Box {
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(label)
        .action_name(action)
        .action_target(&ring_id.to_variant())
        .width_request(56)
        .height_request(56)
        .halign(gtk::Align::Center)
        .css_classes(["circular", class, "ring-button"])
        .build();
    let caption = gtk::Label::builder()
        .label(label)
        .css_classes(["caption"])
        .build();
    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();
    column.append(&button);
    column.append(&caption);
    column
}

impl RingWindow {
    pub fn new(app: &adw::Application, context: &Ctx, ring: &IncomingRing) -> RingWindow {
        let caller = Person {
            mri: ring.caller.mri.clone(),
            name: ring.caller.display_name.clone(),
        };
        let avatar = context.avatar(caller.user_id(), &caller.name, 80);
        avatar.add_css_class("ringing");
        let name = gtk::Label::builder()
            .label(&caller.name)
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["title-2"])
            .build();
        let detail = gtk::Label::builder()
            .label(subtitle(ring))
            .css_classes(["dimmed"])
            .build();
        let buttons = gtk::Box::builder()
            .spacing(if ring.video { 32 } else { 48 })
            .halign(gtk::Align::Center)
            .margin_top(18)
            .build();
        buttons.append(&round_button(
            "call-stop-symbolic",
            &gettext("Decline"),
            "destructive-action",
            "app.decline-call",
            ring.ring_id,
        ));
        buttons.append(&round_button(
            "call-start-symbolic",
            &accept_label(ring),
            "success",
            "app.accept-call",
            ring.ring_id,
        ));
        if ring.video {
            buttons.append(&round_button(
                "camera-web-symbolic",
                &accept_video(),
                "success",
                "app.accept-video-call",
                ring.ring_id,
            ));
        }
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(6)
            .margin_bottom(24)
            .margin_start(24)
            .margin_end(24)
            .build();
        content.append(&avatar);
        content.append(&name);
        content.append(&detail);
        content.append(&buttons);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
        view.set_content(Some(&content));
        let window = adw::Window::builder()
            .application(app)
            .title(subtitle(ring))
            .icon_name(crate::APP_ID)
            .default_width(340)
            .resizable(false)
            .content(&view)
            .build();
        window.add_css_class("ring-window");
        window.present();
        RingWindow { window }
    }
}
