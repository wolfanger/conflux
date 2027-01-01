//! The stickers of the GIF button's popover, by category or search, as the sticker tab of Rusty
//! Teams' `fun_picker.rs`. Those with a text of your own (memes and some others) open
//! `sticker_editor.rs` first.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;

use super::Ctx;
use super::fun_picker::close_by_escape;
use super::sticker_editor::StickerEditor;
use crate::attachment::Attachment;
use crate::i18n::{gettext, tr};
use crate::stickers::{self, Sticker};

const COLUMNS: u32 = 4;
const TILE: i32 = 76;
const HEIGHT: i32 = 350;
/// The stickers are here already: the search waits for the typing only a little, in milliseconds.
const SEARCH_DELAY: u32 = 150;
const FOCUS_DELAY: Duration = Duration::from_millis(100);

pub struct StickerPicker {
    context: Ctx,
    /// The list, and the editor over it.
    pub widget: gtk::Stack,
    entry: gtk::SearchEntry,
    category: gtk::DropDown,
    stack: gtk::Stack,
    status: adw::StatusPage,
    grid: gtk::GridView,
    /// The stickers shown, by id.
    shown: gtk::StringList,
    open: Cell<bool>,
    editor: RefCell<Option<Rc<StickerEditor>>>,
    picked: Box<dyn Fn(Attachment)>,
}

fn sticker_of(item: Option<glib::Object>) -> Option<&'static Sticker> {
    let id = item.and_downcast::<gtk::StringObject>()?.string();
    stickers::search(&id)
        .into_iter()
        .find(|sticker| sticker.id == id)
}

impl StickerPicker {
    pub fn new(context: &Ctx, picked: impl Fn(Attachment) + 'static) -> Rc<Self> {
        let entry = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Search Stickers"))
            .search_delay(SEARCH_DELAY)
            .hexpand(true)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label(&gettext(
            "Search Stickers",
        ))]);
        close_by_escape(&entry);
        // The categories are names in every language, as in Teams.
        let names: Vec<String> = std::iter::once(gettext("Popular"))
            .chain(
                stickers::categories()
                    .into_iter()
                    .map(stickers::category_label),
            )
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let category = gtk::DropDown::from_strings(&names);
        category.set_tooltip_text(Some(&gettext("Category")));
        category.update_property(&[gtk::accessible::Property::Label(&gettext("Category"))]);
        let bar = gtk::Box::builder().spacing(6).build();
        bar.append(&entry);
        bar.append(&category);

        let shown = gtk::StringList::new(&[]);
        let grid = gtk::GridView::builder()
            .model(&gtk::NoSelection::new(Some(shown.clone())))
            .factory(&tiles(context))
            .min_columns(COLUMNS)
            .max_columns(COLUMNS)
            .single_click_activate(true)
            .css_classes(["sticker-grid"])
            .build();
        grid.update_property(&[gtk::accessible::Property::Label(&gettext("Stickers"))]);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&grid)
            .build();
        let status = adw::StatusPage::builder()
            .title(gettext("No Stickers Found"))
            .css_classes(["compact"])
            .build();
        let stack = gtk::Stack::builder()
            .height_request(HEIGHT)
            .vexpand(true)
            .build();
        stack.add_named(&scroller, Some("stickers"));
        stack.add_named(&status, Some("status"));
        let list = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        list.append(&bar);
        list.append(&stack);
        let widget = gtk::Stack::new();
        widget.add_named(&list, Some("list"));

        let picker = Rc::new(Self {
            context: context.clone(),
            widget,
            entry,
            category,
            stack,
            status,
            grid,
            shown,
            open: Cell::default(),
            editor: RefCell::default(),
            picked: Box::new(picked),
        });
        let weak = Rc::downgrade(&picker);
        picker.entry.connect_search_changed(move |_| {
            if let Some(picker) = weak.upgrade().filter(|picker| picker.open.get()) {
                picker.refresh();
            }
        });
        let weak = Rc::downgrade(&picker);
        picker.category.connect_selected_notify(move |_| {
            if let Some(picker) = weak.upgrade() {
                // A search looks through all of them.
                picker.start_over();
                // Once the list of categories is closed: it gives the focus to the GIF button.
                let entry = picker.entry.clone();
                glib::timeout_add_local_once(FOCUS_DELAY, move || {
                    if entry.is_mapped() {
                        entry.grab_focus();
                    }
                });
            }
        });
        let weak = Rc::downgrade(&picker);
        picker.grid.connect_activate(move |_, position| {
            if let Some(picker) = weak.upgrade()
                && let Some(sticker) = sticker_of(picker.shown.item(position))
            {
                picker.pick(sticker);
            }
        });
        picker
    }

    pub fn start(&self) {
        self.open.set(true);
        self.start_over();
        self.entry.grab_focus();
    }

    /// The category without a search.
    fn start_over(&self) {
        if self.entry.text().is_empty() {
            self.refresh();
        } else {
            // Refreshes by that.
            self.entry.set_text("");
        }
    }

    pub fn stop(&self) {
        self.open.set(false);
        self.leave_editor();
        self.shown.splice(0, self.shown.n_items(), &[]);
    }

    fn refresh(&self) {
        let query = self.entry.text().trim().to_owned();
        let found = match self.category.selected().checked_sub(1) {
            _ if !query.is_empty() => stickers::search(&query),
            None => stickers::popular(),
            Some(index) => stickers::categories()
                .get(index as usize)
                .map(|category| stickers::in_category(category))
                .unwrap_or_default(),
        };
        let ids: Vec<&str> = found.iter().map(|sticker| sticker.id).collect();
        self.shown.splice(0, self.shown.n_items(), &ids);
        let hint = tr!("Nothing matches “{query}”", query = query);
        self.status
            .set_description(Some(&glib::markup_escape_text(&hint)));
        let page = if ids.is_empty() { "status" } else { "stickers" };
        self.stack.set_visible_child_name(page);
        if !ids.is_empty() {
            self.grid
                .scroll_to(0, gtk::ListScrollFlags::NONE, None::<gtk::ScrollInfo>);
        }
    }

    fn pick(self: &Rc<Self>, sticker: &'static Sticker) {
        let Some(edit) = &sticker.edit else {
            (self.picked)(Attachment::Sticker(sticker));
            return;
        };
        let weak = Rc::downgrade(self);
        let editor = StickerEditor::new(&self.context, sticker, edit, move |picture| {
            let Some(picker) = weak.upgrade() else {
                return;
            };
            picker.leave_editor();
            match picture {
                Some(picture) => (picker.picked)(Attachment::Picture(Arc::new(picture))),
                None => {
                    picker.entry.grab_focus();
                }
            }
        });
        self.leave_editor();
        self.widget.add_named(&editor.widget, Some("editor"));
        self.widget.set_visible_child(&editor.widget);
        editor.focus();
        self.editor.replace(Some(editor));
    }

    fn leave_editor(&self) {
        self.widget.set_visible_child_name("list");
        if let Some(editor) = self.editor.take() {
            self.widget.remove(&editor.widget);
        }
    }
}

/// Tiles with a sticker's name until its picture is there.
fn tiles(context: &Ctx) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let name = gtk::Label::builder()
            .wrap(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .lines(2)
            .max_width_chars(1)
            .width_request(TILE)
            .height_request(TILE)
            .css_classes(["caption", "dimmed"])
            .build();
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Contain)
            .build();
        let tile = gtk::Overlay::builder().child(&name).build();
        tile.add_overlay(&picture);
        item.set_child(Some(&tile));
    });
    let context = context.clone();
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let tile = item.child().and_downcast::<gtk::Overlay>();
        let name = tile.as_ref().and_then(|tile| tile.child());
        let picture = tile.as_ref().and_then(|tile| tile.last_child());
        let (Some(sticker), Some(tile), Some(name), Some(picture)) = (
            sticker_of(item.item()),
            tile,
            name.and_downcast::<gtk::Label>(),
            picture.and_downcast::<gtk::Picture>(),
        ) else {
            return;
        };
        item.set_accessible_label(sticker.name);
        tile.set_tooltip_text(Some(sticker.name));
        name.set_label(sticker.name);
        name.set_opacity(1.0);
        picture.set_paintable(gtk::gdk::Paintable::NONE);
        let (context, item) = (context.clone(), item.downgrade());
        let picture = picture.downgrade();
        glib::spawn_future_local(async move {
            let shows = |item: &gtk::ListItem| sticker_of(item.item()) == Some(sticker);
            // Not for a tile that is another one again at once.
            glib::timeout_future(Duration::ZERO).await;
            if !item.upgrade().is_some_and(|item| shows(&item)) {
                return;
            }
            let preview = crate::gifs::sticker_preview(sticker);
            let file = super::files::picture_file(&context, &preview).await;
            // The tile may show another one by now.
            let (Some(item), Some(picture), Some(file)) = (item.upgrade(), picture.upgrade(), file)
            else {
                return;
            };
            if shows(&item) {
                picture.set_filename(Some(&file));
                // It would show through a picture with clear parts.
                name.set_opacity(if picture.paintable().is_some() {
                    0.0
                } else {
                    1.0
                });
            }
        });
    });
    factory
}
