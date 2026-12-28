//! The camera's background and effects, after Rusty Teams (`set_call_background`,
//! `set_call_effects`, `add_call_background`, `turn_off_call_effects` in
//! `crates/app-state/src/call/`, the camera menu in `crates/app/src/views/call_extras.rs`): one
//! choice shared by the call, the pre-join screen and Preferences › Devices, saved in the
//! account's cache. The pictures are picked in a grid of thumbnails ("Background"), the GNOME
//! way, where Rusty Teams lists them in its camera menu.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use calling::{BackgroundChoice, CallCommand, CameraEffects};
use gtk::{gdk, gio, glib};

use super::CallUi;
use crate::calls::effects::{self, BackgroundPick, Library};
use crate::i18n::gettext;

fn title() -> String {
    gettext("Background")
}

fn add_image() -> String {
    gettext("Add Image…")
}

fn background_failed() -> String {
    gettext("That background image could not be used")
}
const THUMBNAIL: (i32, i32) = (128, 72);

/// What the camera looks like: the background, the effects, your own pictures and Microsoft's.
pub struct Look {
    pub pick: BackgroundPick,
    pub effects: CameraEffects,
    pub customs: Vec<PathBuf>,
    pub library: Library,
}

impl Look {
    /// `demo_folder`: the demo's folder of this process, where its pictures are painted.
    pub fn load(store: &store::Store, demo_folder: Option<&Path>) -> Look {
        Look {
            pick: effects::load_background(store),
            effects: effects::load_effects(store),
            customs: effects::load_customs(store),
            library: demo_folder.map_or_else(Library::in_data_dir, effects::demo_library),
        }
    }

    /// The tiles of the picker, in Rusty Teams' order: None, Blur, Microsoft's, your own.
    fn tiles(&self) -> Vec<(BackgroundPick, String, Option<PathBuf>)> {
        let mut tiles = vec![
            (BackgroundPick::None, effects::none(), None),
            (BackgroundPick::Blur, effects::blur(), None),
        ];
        for image in self.library.shown() {
            tiles.push((
                BackgroundPick::Default(image.id.clone()),
                image.name.clone(),
                self.library.thumbnail(image),
            ));
        }
        for path in &self.customs {
            tiles.push((
                BackgroundPick::Custom(path.clone()),
                effects::file_name(path),
                Some(path.clone()),
            ));
        }
        tiles
    }
}

impl CallUi {
    pub fn look(&self) -> std::cell::Ref<'_, Look> {
        self.look.borrow()
    }

    /// Goes up with every change, so previews know to apply it again.
    pub(super) fn look_revision(&self) -> u64 {
        self.look_revision.get()
    }

    /// Called after every change until it returns false (its widget is gone).
    pub(crate) fn watch_look(&self, watcher: impl Fn() -> bool + 'static) {
        self.look_watchers.borrow_mut().push(Box::new(watcher));
    }

    fn look_changed(&self) {
        self.look_revision.set(self.look_revision.get() + 1);
        if let Some(call) = self.current.borrow().as_ref() {
            call.refresh_effects();
        }
        let mut watchers = std::mem::take(&mut *self.look_watchers.borrow_mut());
        watchers.retain(|watcher| watcher());
        let mut list = self.look_watchers.borrow_mut();
        watchers.append(&mut list);
        *list = watchers;
    }

    /// What the camera gets now; a default picture not downloaded yet keeps it covered while
    /// it downloads.
    pub(crate) fn background_choice(self: &Rc<Self>) -> BackgroundChoice {
        let choice = {
            let look = self.look.borrow();
            look.library.choice_for(&look.pick)
        };
        choice.unwrap_or_else(|| {
            self.download_background();
            BackgroundChoice::Pending
        })
    }

    fn send_to_call(&self, command: CallCommand) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.send(command);
        }
    }

    pub fn set_background(self: &Rc<Self>, pick: BackgroundPick) {
        effects::save_background(self.store(), &pick);
        self.look.borrow_mut().pick = pick;
        let choice = self.background_choice();
        self.send_to_call(CallCommand::SetBackground(choice));
        self.look_changed();
    }

    pub fn set_effects(&self, changed: CameraEffects) {
        effects::save_effects(self.store(), changed);
        self.look.borrow_mut().effects = changed;
        self.send_to_call(CallCommand::SetCameraEffects(changed));
        self.look_changed();
    }

    /// Ctrl+Shift+P in a call: Blur on, or off again.
    pub fn toggle_blur(self: &Rc<Self>) {
        if self.current.borrow().is_none() {
            return;
        }
        let pick = if self.look.borrow().pick == BackgroundPick::Blur {
            BackgroundPick::None
        } else {
            BackgroundPick::Blur
        };
        self.set_background(pick);
    }

    /// The overloaded-computer banner's "Turn Off Effects".
    pub fn turn_off_effects(self: &Rc<Self>) {
        let effects = effects::turned_off(self.look.borrow().effects);
        self.set_background(BackgroundPick::None);
        self.set_effects(effects);
    }

    fn download_background(self: &Rc<Self>) {
        let (image, cache) = {
            let mut look = self.look.borrow_mut();
            let pick = look.pick.clone();
            let Some(image) = look.library.begin_download(&pick) else {
                return;
            };
            (image, look.library.cache.clone())
        };
        let this = self.clone();
        let service = self.context.backend.calls.clone();
        glib::spawn_future_local(async move {
            let id = image.id.clone();
            let path = service.download_background(cache, image).await;
            this.look.borrow_mut().library.finish_download(&id);
            if this.look.borrow().pick != BackgroundPick::Default(id) {
                return;
            }
            match path {
                Some(path) => {
                    this.send_to_call(CallCommand::SetBackground(BackgroundChoice::Image(path)));
                    this.look_changed();
                }
                None => this.notice(&background_failed()),
            }
        });
    }

    /// Microsoft's pictures, when the cache lacks the list or a thumbnail (not in the demo).
    pub(crate) fn refresh_backgrounds(self: &Rc<Self>) {
        if self.context.backend.demo || !self.look.borrow().library.needs_refresh() {
            return;
        }
        let cache = {
            let mut look = self.look.borrow_mut();
            look.library.refreshing = true;
            look.library.cache.clone()
        };
        let this = self.clone();
        let service = self.context.backend.calls.clone();
        glib::spawn_future_local(async move {
            let catalog = service.refresh_backgrounds(cache).await;
            let mut look = this.look.borrow_mut();
            look.library.refreshing = false;
            let Some(catalog) = catalog else {
                return;
            };
            look.library.images = catalog;
            let waiting = matches!(&look.pick, BackgroundPick::Default(_))
                && look.library.choice_for(&look.pick).is_none();
            drop(look);
            if waiting {
                this.download_background();
            }
            this.look_changed();
        });
    }

    /// "Add Image…": a JPG or PNG from the file chooser becomes the background and is kept in
    /// the list (newest first, six at most).
    pub fn add_background_image(self: &Rc<Self>, parent: &impl IsA<gtk::Widget>) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&gettext("Pictures")));
        for mime in ["image/png", "image/jpeg"] {
            filter.add_mime_type(mime);
        }
        for suffix in ["png", "jpg", "jpeg"] {
            filter.add_suffix(suffix);
        }
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Add Image"))
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let window = parent.root().and_downcast::<gtk::Window>();
        let this = self.clone();
        dialog.open(window.as_ref(), gio::Cancellable::NONE, move |result| {
            let Some(path) = result.ok().and_then(|file| file.path()) else {
                return;
            };
            if !effects::is_image_file(&path) {
                this.notice(&effects::pick_image());
                return;
            }
            let customs = {
                let mut look = this.look.borrow_mut();
                effects::add_custom(&mut look.customs, path.clone());
                look.customs.clone()
            };
            effects::save_customs(this.store(), &customs);
            this.set_background(BackgroundPick::Custom(path));
        });
    }

    /// The background picker: None, Blur, Microsoft's pictures and your own as a grid of
    /// thumbnails, and Add Image….
    pub fn show_backgrounds(self: &Rc<Self>, parent: &impl IsA<gtk::Widget>) {
        self.refresh_backgrounds();
        let grid = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .homogeneous(true)
            .min_children_per_line(3)
            .max_children_per_line(4)
            .column_spacing(12)
            .row_spacing(12)
            .valign(gtk::Align::Start)
            .build();
        grid.update_property(&[gtk::accessible::Property::Label(&title())]);
        let shown: Rc<RefCell<Vec<Tile>>> = Rc::default();
        self.fill_picker(&grid, &shown);
        {
            let (this, shown) = (Rc::downgrade(self), shown.clone());
            grid.connect_child_activated(move |_, child| {
                let pick = usize::try_from(child.index())
                    .ok()
                    .and_then(|index| Some(shown.borrow().get(index)?.pick.clone()));
                if let (Some(this), Some(pick)) = (this.upgrade(), pick)
                    && this.look.borrow().pick != pick
                {
                    this.set_background(pick);
                }
            });
        }
        {
            let (weak_grid, weak_calls, shown) =
                (grid.downgrade(), Rc::downgrade(self), shown.clone());
            self.watch_look(move || {
                let (Some(grid), Some(calls)) = (weak_grid.upgrade(), weak_calls.upgrade()) else {
                    return false;
                };
                calls.fill_picker(&grid, &shown);
                true
            });
        }
        let add = gtk::Button::builder()
            .label(add_image())
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        {
            let this = Rc::downgrade(self);
            add.connect_clicked(move |button| {
                if let Some(this) = this.upgrade() {
                    this.add_background_image(button);
                }
            });
        }
        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(12)
            .margin_bottom(24)
            .margin_start(18)
            .margin_end(18)
            .build();
        column.append(&grid);
        column.append(&add);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&column)
            .build();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&scroller));
        let dialog = adw::Dialog::builder()
            .title(title())
            .content_width(600)
            .content_height(520)
            .child(&view)
            .build();
        dialog.present(Some(parent));
        if let Some(child) = grid.selected_children().first() {
            child.grab_focus();
        }
    }
}

/// A tile of the picker: what it picks, and the parts that show whether it is the chosen one.
struct Tile {
    pick: BackgroundPick,
    name: String,
    picture: Option<PathBuf>,
    child: gtk::FlowBoxChild,
    frame: gtk::Overlay,
    check: gtk::Image,
}

impl Tile {
    fn show_chosen(&self, grid: &gtk::FlowBox, chosen: bool) {
        if chosen {
            self.frame.add_css_class("chosen");
            grid.select_child(&self.child);
        } else {
            self.frame.remove_css_class("chosen");
            grid.unselect_child(&self.child);
        }
        self.check.set_visible(chosen);
        self.child
            .update_state(&[gtk::accessible::State::Selected(Some(chosen))]);
    }
}

impl CallUi {
    /// The picker after a change of the look: a new choice only moves the mark, so keyboard focus
    /// stays on the tile; the tiles are built again only when they changed (a picture added,
    /// Microsoft's list or a thumbnail arrived), and focus then goes to the chosen one.
    fn fill_picker(self: &Rc<Self>, grid: &gtk::FlowBox, shown: &RefCell<Vec<Tile>>) {
        let (tiles, chosen) = {
            let look = self.look.borrow();
            (look.tiles(), look.pick.clone())
        };
        let same = {
            let shown = shown.borrow();
            shown.len() == tiles.len()
                && shown
                    .iter()
                    .zip(&tiles)
                    .all(|(tile, (pick, name, picture))| {
                        tile.pick == *pick && tile.name == *name && tile.picture == *picture
                    })
        };
        let refocus = !same && grid.focus_child().is_some();
        if !same {
            grid.remove_all();
            let built: Vec<Tile> = tiles
                .into_iter()
                .map(|(pick, name, picture)| self.tile(pick, name, picture))
                .collect();
            for tile in &built {
                grid.append(&tile.child);
            }
            *shown.borrow_mut() = built;
        }
        for tile in shown.borrow().iter() {
            let is_chosen = tile.pick == chosen;
            tile.show_chosen(grid, is_chosen);
            if is_chosen && refocus {
                tile.child.grab_focus();
            }
        }
    }

    fn tile(self: &Rc<Self>, pick: BackgroundPick, name: String, picture: Option<PathBuf>) -> Tile {
        let frame = gtk::Overlay::builder()
            .width_request(THUMBNAIL.0)
            .height_request(THUMBNAIL.1)
            .halign(gtk::Align::Center)
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["card", "background-tile"])
            .build();
        let check = gtk::Image::builder()
            .icon_name("object-select-symbolic")
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .margin_top(4)
            .margin_end(4)
            .visible(false)
            .css_classes(["background-chosen"])
            .build();
        frame.add_overlay(&check);
        let icon = match pick {
            BackgroundPick::None => Some("action-unavailable-symbolic"),
            BackgroundPick::Blur => Some("weather-fog-symbolic"),
            _ => None,
        };
        let cached = picture
            .as_ref()
            .and_then(|path| self.thumbnails.borrow().get(path).cloned());
        match (icon, cached, &picture) {
            (Some(icon), _, _) => frame.set_child(Some(
                &gtk::Image::builder().icon_name(icon).pixel_size(32).build(),
            )),
            (None, Some(texture), _) => frame.set_child(Some(&thumbnail(&texture))),
            // Not decoded yet (or not in the cache yet): a picture sign until it is.
            (None, None, path) => {
                frame.set_child(Some(
                    &gtk::Image::builder()
                        .icon_name("image-x-generic-symbolic")
                        .pixel_size(32)
                        .build(),
                ));
                if let Some(path) = path {
                    self.load_thumbnail(path, &frame);
                }
            }
        }
        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        column.append(&frame);
        column.append(
            &gtk::Label::builder()
                .label(&name)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(14)
                .css_classes(["caption"])
                .build(),
        );
        let child = gtk::FlowBoxChild::builder()
            .child(&column)
            .tooltip_text(&name)
            .build();
        child.update_property(&[gtk::accessible::Property::Label(&name)]);
        Tile {
            pick,
            name,
            picture,
            child,
            frame,
            check,
        }
    }

    /// Decodes a thumbnail off the main thread (your own pictures can be large) and keeps it, so
    /// the picker does not decode it again.
    fn load_thumbnail(self: &Rc<Self>, path: &Path, frame: &gtk::Overlay) {
        let (this, frame, path) = (Rc::downgrade(self), frame.downgrade(), path.to_owned());
        glib::spawn_future_local(async move {
            let file = path.clone();
            // A pixbuf stays on its thread: its pixels come over.
            let decoded = gio::spawn_blocking(move || {
                let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(
                    &file,
                    THUMBNAIL.0,
                    THUMBNAIL.1,
                    true,
                )
                .ok()?;
                Some((
                    pixbuf.width(),
                    pixbuf.height(),
                    pixbuf.has_alpha(),
                    pixbuf.rowstride(),
                    pixbuf.read_pixel_bytes(),
                ))
            })
            .await
            .ok()
            .flatten();
            let Some((width, height, alpha, stride, pixels)) = decoded else {
                return;
            };
            let format = if alpha {
                gdk::MemoryFormat::R8g8b8a8
            } else {
                gdk::MemoryFormat::R8g8b8
            };
            let texture: gdk::Texture =
                gdk::MemoryTexture::new(width, height, format, &pixels, stride as usize).upcast();
            if let Some(this) = this.upgrade() {
                this.thumbnails.borrow_mut().insert(path, texture.clone());
            }
            if let Some(frame) = frame.upgrade() {
                frame.set_child(Some(&thumbnail(&texture)));
            }
        });
    }
}

fn thumbnail(texture: &gdk::Texture) -> gtk::Picture {
    gtk::Picture::builder()
        .paintable(texture)
        .content_fit(gtk::ContentFit::Cover)
        .build()
}
