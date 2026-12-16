//! The camera's background and effects, after Rusty Teams (`set_call_background`,
//! `set_call_effects`, `add_call_background`, `turn_off_call_effects` in
//! `crates/app-state/src/call/`, the camera menu in `crates/app/src/views/call_extras.rs`): one
//! choice shared by the call, the pre-join screen and Preferences › Devices, saved in the
//! account's cache. The pictures are picked in a grid of thumbnails ("Background"), the GNOME
//! way, where Rusty Teams lists them in its camera menu.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use calling::{BackgroundChoice, CallCommand, CameraEffects};
use gtk::{gdk, gio, glib};

use super::CallUi;
use crate::calls::effects::{self, BackgroundPick, Library};

const TITLE: &str = "Background";
const ADD_IMAGE: &str = "Add Image…";
const BACKGROUND_FAILED: &str = "That background image could not be used";
const THUMBNAIL: (i32, i32) = (128, 72);

/// What the camera looks like: the background, the effects, your own pictures and Microsoft's.
pub struct Look {
    pub pick: BackgroundPick,
    pub effects: CameraEffects,
    pub customs: Vec<PathBuf>,
    pub library: Library,
}

impl Look {
    pub fn load(store: &store::Store, demo: bool) -> Look {
        Look {
            pick: effects::load_background(store),
            effects: effects::load_effects(store),
            customs: effects::load_customs(store),
            library: if demo {
                effects::demo_library()
            } else {
                Library::in_data_dir()
            },
        }
    }

    /// The tiles of the picker, in Rusty Teams' order: None, Blur, Microsoft's, your own.
    fn tiles(&self) -> Vec<(BackgroundPick, String, Option<PathBuf>)> {
        let mut tiles = vec![
            (BackgroundPick::None, effects::NONE.to_owned(), None),
            (BackgroundPick::Blur, effects::BLUR.to_owned(), None),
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
                None => this.notice(BACKGROUND_FAILED),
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
        filter.set_name(Some("Pictures"));
        for mime in ["image/png", "image/jpeg"] {
            filter.add_mime_type(mime);
        }
        for suffix in ["png", "jpg", "jpeg"] {
            filter.add_suffix(suffix);
        }
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title("Add Image")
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
                this.notice(effects::PICK_IMAGE);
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
        grid.update_property(&[gtk::accessible::Property::Label(TITLE)]);
        let picks: Rc<RefCell<Vec<BackgroundPick>>> = Rc::default();
        fill(&grid, &picks, &self.look.borrow());
        {
            let (this, picks) = (Rc::downgrade(self), picks.clone());
            grid.connect_child_activated(move |_, child| {
                let pick = usize::try_from(child.index())
                    .ok()
                    .and_then(|index| picks.borrow().get(index).cloned());
                if let (Some(this), Some(pick)) = (this.upgrade(), pick)
                    && this.look.borrow().pick != pick
                {
                    this.set_background(pick);
                }
            });
        }
        {
            let (weak_grid, weak_calls, picks) =
                (grid.downgrade(), Rc::downgrade(self), picks.clone());
            self.watch_look(move || {
                let (Some(grid), Some(calls)) = (weak_grid.upgrade(), weak_calls.upgrade()) else {
                    return false;
                };
                fill(&grid, &picks, &calls.look.borrow());
                true
            });
        }
        let add = gtk::Button::builder()
            .label(ADD_IMAGE)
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
            .title(TITLE)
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

/// The picker's tiles again, the current pick selected.
fn fill(grid: &gtk::FlowBox, picks: &RefCell<Vec<BackgroundPick>>, look: &Look) {
    grid.remove_all();
    let tiles = look.tiles();
    for (pick, name, picture) in &tiles {
        let child = gtk::FlowBoxChild::builder()
            .child(&tile(pick, name, picture.as_deref(), *pick == look.pick))
            .tooltip_text(name)
            .build();
        child.update_property(&[gtk::accessible::Property::Label(name)]);
        child.update_state(&[gtk::accessible::State::Selected(Some(*pick == look.pick))]);
        grid.append(&child);
        if *pick == look.pick {
            grid.select_child(&child);
        }
    }
    *picks.borrow_mut() = tiles.into_iter().map(|(pick, _, _)| pick).collect();
}

fn tile(
    pick: &BackgroundPick,
    name: &str,
    picture: Option<&std::path::Path>,
    chosen: bool,
) -> gtk::Widget {
    let frame = gtk::Overlay::builder()
        .width_request(THUMBNAIL.0)
        .height_request(THUMBNAIL.1)
        .halign(gtk::Align::Center)
        .overflow(gtk::Overflow::Hidden)
        .css_classes(["card", "background-tile"])
        .build();
    if chosen {
        frame.add_css_class("chosen");
        frame.add_overlay(
            &gtk::Image::builder()
                .icon_name("object-select-symbolic")
                .halign(gtk::Align::End)
                .valign(gtk::Align::Start)
                .margin_top(4)
                .margin_end(4)
                .css_classes(["background-chosen"])
                .build(),
        );
    }
    let icon = match pick {
        BackgroundPick::None => Some("action-unavailable-symbolic"),
        BackgroundPick::Blur => Some("weather-fog-symbolic"),
        _ => None,
    };
    let texture = picture.and_then(|path| {
        gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, THUMBNAIL.0, THUMBNAIL.1, true)
            .ok()
            .map(|pixbuf| gdk::Texture::for_pixbuf(&pixbuf))
    });
    match (icon, texture) {
        (Some(icon), _) => frame.set_child(Some(
            &gtk::Image::builder().icon_name(icon).pixel_size(32).build(),
        )),
        (None, Some(texture)) => frame.set_child(Some(
            &gtk::Picture::builder()
                .paintable(&texture)
                .content_fit(gtk::ContentFit::Cover)
                .build(),
        )),
        // Not in the cache (yet): a picture sign until the thumbnail arrives.
        (None, None) => frame.set_child(Some(
            &gtk::Image::builder()
                .icon_name("image-x-generic-symbolic")
                .pixel_size(32)
                .build(),
        )),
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
            .label(name)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(14)
            .css_classes(["caption"])
            .build(),
    );
    column.upcast()
}
