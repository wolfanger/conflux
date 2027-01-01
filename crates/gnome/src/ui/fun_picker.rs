//! The popover of the GIF button in the message box: GIFs and stickers, as the tabs of Rusty
//! Teams' `fun_picker.rs`. Emoji have GTK's own chooser.

use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::glib;
use teams_core::ImageRef;

use super::gif_picker::GifPicker;
use super::sticker_picker::StickerPicker;
use super::{Ctx, animation};
use crate::attachment::Attachment;
use crate::i18n::gettext;

const GIFS: &str = "gifs";
const STICKERS: &str = "stickers";

pub struct FunPicker {
    pub popover: gtk::Popover,
    tabs: adw::ToggleGroup,
    gifs: Rc<GifPicker>,
    stickers: Rc<StickerPicker>,
}

impl FunPicker {
    pub fn new(context: &Ctx, picked: impl Fn(Attachment) + 'static) -> Rc<Self> {
        let popover = gtk::Popover::new();
        let picked = {
            let popover = popover.downgrade();
            Rc::new(move |attachment| {
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                }
                picked(attachment);
            })
        };
        let gifs = {
            let picked = picked.clone();
            GifPicker::new(context, move |gif| picked(Attachment::Gif(Arc::new(gif))))
        };
        let stickers = StickerPicker::new(context, move |attachment| picked(attachment));
        let tabs = adw::ToggleGroup::builder().homogeneous(true).build();
        for (name, label) in [(GIFS, gettext("GIFs")), (STICKERS, gettext("Stickers"))] {
            tabs.add(adw::Toggle::builder().name(name).label(label).build());
        }
        let pages = gtk::Stack::new();
        pages.add_named(&gifs.widget, Some(GIFS));
        pages.add_named(&stickers.widget, Some(STICKERS));
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        content.append(&tabs);
        content.append(&pages);
        popover.set_child(Some(&content));
        let picker = Rc::new(Self {
            popover,
            tabs,
            gifs,
            stickers,
        });
        let weak = Rc::downgrade(&picker);
        picker.tabs.connect_active_name_notify(move |tabs| {
            pages.set_visible_child_name(&tabs.active_name().unwrap_or_default());
            if let Some(picker) = weak.upgrade().filter(|picker| picker.popover.is_visible()) {
                picker.stop();
                picker.start();
            }
        });
        let weak = Rc::downgrade(&picker);
        picker.popover.connect_show(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.start();
            }
        });
        let weak = Rc::downgrade(&picker);
        picker.popover.connect_closed(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.stop();
            }
        });
        picker
    }

    /// The tab chosen last comes up again.
    fn start(&self) {
        if self.tabs.active_name().as_deref() == Some(STICKERS) {
            self.stickers.start();
        } else {
            self.gifs.start();
        }
    }

    fn stop(&self) {
        self.gifs.stop();
        self.stickers.stop();
    }
}

/// Shows the preview of a GIF or sticker in `picture` once it is there. `width`: how wide at most.
pub fn load(context: &Ctx, image: ImageRef, picture: &gtk::Picture, width: i32) {
    let (context, weak) = (context.clone(), picture.downgrade());
    glib::spawn_future_local(async move {
        let file = super::files::picture_file(&context, &image).await;
        if let (Some(picture), Some(file)) = (weak.upgrade(), file) {
            picture.set_filename(Some(&file));
            animation::play(&picture, file, width);
        }
    });
}

/// Escape in a search closes the popover it is in.
pub fn close_by_escape(entry: &gtk::SearchEntry) {
    entry.connect_stop_search(|entry| {
        let popover = entry.ancestor(gtk::Popover::static_type());
        if let Some(popover) = popover.and_downcast::<gtk::Popover>() {
            popover.popdown();
        }
    });
}
