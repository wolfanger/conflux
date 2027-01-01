//! The GIF button's popover: what is popular now, and a search, as the GIF tab of Rusty Teams'
//! `fun_picker.rs`.

use std::cell::Cell;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::glib;
use teams_core::Gif;

use super::{Ctx, animation};
use crate::gifs::{self, GifError};
use crate::i18n::{gettext, tr};

const COLUMNS: usize = 2;
const COLUMN_WIDTH: i32 = 160;
const HEIGHT: i32 = 360;
/// The search waits for a pause in the typing, in milliseconds.
const SEARCH_DELAY: u32 = 400;

type Picked = Box<dyn Fn(Gif)>;

pub struct GifPicker {
    context: Ctx,
    pub popover: gtk::Popover,
    entry: gtk::SearchEntry,
    stack: gtk::Stack,
    status: adw::StatusPage,
    scroller: gtk::ScrolledWindow,
    columns: Vec<gtk::Box>,
    /// Answers of an older search are dropped.
    serial: Cell<u64>,
    picked: Picked,
}

impl GifPicker {
    pub fn new(context: &Ctx, picked: impl Fn(Gif) + 'static) -> Rc<Self> {
        let entry = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Search GIFs"))
            .search_delay(SEARCH_DELAY)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label(&gettext("Search GIFs"))]);
        let row = gtk::Box::builder().spacing(6).homogeneous(true).build();
        let columns: Vec<gtk::Box> = (0..COLUMNS)
            .map(|_| {
                let column = gtk::Box::builder()
                    .orientation(gtk::Orientation::Vertical)
                    .spacing(6)
                    .width_request(COLUMN_WIDTH)
                    .build();
                row.append(&column);
                column
            })
            .collect();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&row)
            .build();
        let status = adw::StatusPage::builder().css_classes(["compact"]).build();
        let spinner = adw::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        let stack = gtk::Stack::builder()
            .width_request(COLUMN_WIDTH * COLUMNS as i32 + 24)
            .height_request(HEIGHT)
            .build();
        stack.add_named(&spinner, Some("loading"));
        stack.add_named(&scroller, Some("gifs"));
        stack.add_named(&status, Some("status"));
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        content.append(&entry);
        content.append(&stack);
        content.append(
            &gtk::Label::builder()
                // GIPHY's own words, the same in every language.
                .label("Powered by GIPHY")
                .css_classes(["caption", "dimmed"])
                .build(),
        );
        let popover = gtk::Popover::builder().child(&content).build();
        let picker = Rc::new(Self {
            context: context.clone(),
            popover,
            entry,
            stack,
            status,
            scroller,
            columns,
            serial: Cell::default(),
            picked: Box::new(picked),
        });
        let weak = Rc::downgrade(&picker);
        picker.popover.connect_show(move |_| {
            if let Some(picker) = weak.upgrade() {
                if picker.entry.text().is_empty() {
                    picker.search();
                } else {
                    // Starts over, and searches by that.
                    picker.entry.set_text("");
                }
                picker.entry.grab_focus();
            }
        });
        let weak = Rc::downgrade(&picker);
        picker.popover.connect_closed(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.serial.set(picker.serial.get() + 1);
                picker.clear();
            }
        });
        let weak = Rc::downgrade(&picker);
        picker.entry.connect_search_changed(move |_| {
            if let Some(picker) = weak.upgrade().filter(|picker| picker.popover.is_visible()) {
                picker.search();
            }
        });
        let popover = picker.popover.downgrade();
        picker.entry.connect_stop_search(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
        });
        picker
    }

    fn clear(&self) {
        for column in &self.columns {
            while let Some(child) = column.first_child() {
                column.remove(&child);
            }
        }
    }

    fn search(self: &Rc<Self>) {
        let serial = self.serial.get() + 1;
        self.serial.set(serial);
        self.stack.set_visible_child_name("loading");
        let query = self.entry.text().trim().to_owned();
        let (weak, context) = (Rc::downgrade(self), self.context.clone());
        glib::spawn_future_local(async move {
            let found = context.backend.search_gifs(&query).await;
            if let Some(picker) = weak
                .upgrade()
                .filter(|picker| picker.serial.get() == serial)
            {
                picker.show(&query, found);
            }
        });
    }

    fn show(self: &Rc<Self>, query: &str, found: Result<Vec<Gif>, GifError>) {
        self.clear();
        let gifs = match found {
            Ok(gifs) if !gifs.is_empty() => gifs,
            answer => {
                self.status.set_title(&match answer {
                    Err(GifError::Disabled) => gettext("GIFs Are Turned Off"),
                    Err(GifError::Failed) => gettext("Could Not Load GIFs"),
                    Ok(_) => gettext("No GIFs Found"),
                });
                let hint = match answer {
                    Err(GifError::Disabled) => gettext("Your organization does not allow them"),
                    Err(GifError::Failed) => gettext("Try again later"),
                    Ok(_) if query.is_empty() => String::new(),
                    Ok(_) => tr!("Nothing matches “{query}”", query = query),
                };
                self.status
                    .set_description(Some(&glib::markup_escape_text(&hint)));
                self.stack.set_visible_child_name("status");
                return;
            }
        };
        let mut heights = [0; COLUMNS];
        for gif in gifs {
            let (width, height) = (gif.preview_width.max(1), gif.preview_height.max(1));
            let height =
                (COLUMN_WIDTH as u64 * u64::from(height) / u64::from(width)).clamp(40, 320) as i32;
            let shortest = (0..COLUMNS).min_by_key(|column| heights[*column]);
            let column = shortest.unwrap_or_default();
            heights[column] += height;
            self.columns[column].append(&self.tile(gif, height));
        }
        self.scroller.vadjustment().set_value(0.0);
        self.stack.set_visible_child_name("gifs");
    }

    /// Shows the GIF's preview in the picture once it is there. `width`: how wide at most.
    pub fn load(&self, gif: &Gif, picture: &gtk::Picture, width: i32) {
        let (context, image) = (self.context.clone(), gifs::preview(gif));
        let weak = picture.downgrade();
        glib::spawn_future_local(async move {
            let file = super::files::picture_file(&context, &image).await;
            if let (Some(picture), Some(file)) = (weak.upgrade(), file) {
                picture.set_filename(Some(&file));
                animation::play(&picture, file, width);
            }
        });
    }

    fn tile(self: &Rc<Self>, gif: Gif, height: i32) -> gtk::Button {
        let title = match gif.title.trim() {
            "" => "GIF",
            title => title,
        };
        // Its title, until the picture is there over it. The picture's own size does not count.
        let place = gtk::Label::builder()
            .label(title)
            .wrap(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .lines(2)
            .max_width_chars(1)
            .width_request(COLUMN_WIDTH)
            .height_request(height)
            .css_classes(["caption", "dimmed"])
            .build();
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .build();
        let frame = gtk::Overlay::builder()
            .child(&place)
            .css_classes(["message-image"])
            .overflow(gtk::Overflow::Hidden)
            .build();
        frame.add_overlay(&picture);
        let button = gtk::Button::builder()
            .child(&frame)
            .css_classes(["flat", "image-button"])
            .build();
        button.set_tooltip_text(Some(title));
        button.update_property(&[gtk::accessible::Property::Label(title)]);
        self.load(&gif, &picture, COLUMN_WIDTH);
        let weak: Weak<Self> = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.popover.popdown();
                (picker.picked)(gif.clone());
            }
        });
        button
    }
}
