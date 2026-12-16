//! Files and pictures in messages, after Rusty Teams (`crates/app/src/views/attachments.rs`,
//! `crates/app-base/src/downloads.rs`): a file card downloads into the Downloads folder, shows
//! its progress, then "Show in folder"; its menu has "Open in Browser" and "Copy Link". Pictures
//! show in the message and open in the image viewer. Files of a channel's library download the
//! same way (`library_file_row`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::SystemTime;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use teams_core::{DriveEntry, FileCard, ImageRef};

use super::Ctx;
use crate::backend::DownloadEvent;
use crate::files;

/// The largest a picture shows in a message.
const IMAGE_MAX: (i32, i32) = (360, 270);
/// Pictures whose size the message does not say.
const IMAGE_DEFAULT: (i32, i32) = (320, 180);
const FILE_CARD_WIDTH: i32 = 280;
/// A link of a kind that is not opened (`open_link`); own text.
const LINK_REFUSED: &str = "This link can't be opened";

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Saving(u8),
    Saved(PathBuf),
    Failed(String),
}

/// A label that shows how a file's download goes, and the widget whose tooltip says more.
struct Watch {
    url: String,
    label: glib::WeakRef<gtk::Label>,
    /// What the label says before any download.
    idle: String,
    tip: glib::WeakRef<gtk::Widget>,
}

impl Watch {
    fn show(&self, state: Option<&State>) {
        let (Some(label), Some(tip)) = (self.label.upgrade(), self.tip.upgrade()) else {
            return;
        };
        let (text, tooltip) = match state {
            None => (self.idle.clone(), "Download".to_owned()),
            Some(State::Saving(percent)) => (format!("Saving {percent} %"), "Saving".to_owned()),
            Some(State::Saved(path)) => (
                "Show in folder".to_owned(),
                format!("Show in folder: {}", path.display()),
            ),
            Some(State::Failed(reason)) => (
                "Save failed".to_owned(),
                format!("Save failed: {reason}. Click to retry"),
            ),
        };
        label.set_label(&text);
        label.set_visible(!text.is_empty());
        tip.set_tooltip_text(Some(&tooltip));
    }
}

/// Downloads by file link, so a card shows the same state after the list is rebuilt.
#[derive(Default)]
pub struct Downloads {
    states: RefCell<HashMap<String, State>>,
    watches: RefCell<Vec<Watch>>,
}

impl Downloads {
    fn set(&self, url: &str, state: State) {
        self.states
            .borrow_mut()
            .insert(url.to_owned(), state.clone());
        self.watches
            .borrow_mut()
            .retain(|watch| watch.label.upgrade().is_some());
        for watch in self
            .watches
            .borrow()
            .iter()
            .filter(|watch| watch.url == url)
        {
            watch.show(Some(&state));
        }
    }

    fn state(&self, url: &str) -> Option<State> {
        self.states.borrow().get(url).cloned()
    }

    fn watch(&self, url: &str, label: &gtk::Label, idle: String, tip: &impl IsA<gtk::Widget>) {
        let watch = Watch {
            url: url.to_owned(),
            label: label.downgrade(),
            idle,
            tip: tip.upcast_ref::<gtk::Widget>().downgrade(),
        };
        watch.show(self.state(url).as_ref());
        let mut watches = self.watches.borrow_mut();
        watches.retain(|watch| watch.label.upgrade().is_some());
        watches.push(watch);
    }
}

/// Opens a link from Teams data (a message, a file, a recording, a call's whiteboard) in the
/// desktop's handler, after Rusty Teams' `open_url`: only links `open_link::openable_url`
/// allows; anything else (files, shares, local handlers) is refused with a toast.
pub(super) fn open_in_browser(widget: &impl IsA<gtk::Widget>, url: &str) {
    let Some(url) = crate::open_link::openable_url(url) else {
        log::info!(
            "refused to open a link: {}",
            crate::open_link::scheme_of(url)
        );
        toast_near(widget.upcast_ref(), LINK_REFUSED);
        return;
    };
    let window = widget.root().and_downcast::<gtk::Window>();
    gtk::UriLauncher::new(&url).launch(window.as_ref(), gio::Cancellable::NONE, |result| {
        if let Err(error) = result {
            log::warn!("link not opened: {error}");
        }
    });
}

/// A toast in the window that shows `widget`: its own overlay, or the window's when `widget` is
/// the window (the main and call windows have their overlay as content).
fn toast_near(widget: &gtk::Widget, text: &str) {
    let overlay = widget
        .ancestor(adw::ToastOverlay::static_type())
        .or_else(|| {
            widget
                .root()
                .and_downcast::<adw::ApplicationWindow>()
                .and_then(|window| window.content())
        })
        .and_downcast::<adw::ToastOverlay>();
    if let Some(overlay) = overlay {
        overlay.add_toast(adw::Toast::new(text));
    }
}

fn show_in_folder(widget: &impl IsA<gtk::Widget>, path: &std::path::Path) {
    let window = widget.root().and_downcast::<gtk::Window>();
    let file = gio::File::for_path(path);
    gtk::FileLauncher::new(Some(&file)).open_containing_folder(
        window.as_ref(),
        gio::Cancellable::NONE,
        |result| {
            if let Err(error) = result {
                log::warn!("folder not opened: {error}");
            }
        },
    );
}

fn start_download(context: &Ctx, url: &str, events: async_channel::Receiver<DownloadEvent>) {
    let url = url.to_owned();
    context.downloads.set(&url, State::Saving(0));
    let context = context.clone();
    glib::spawn_future_local(async move {
        while let Ok(event) = events.recv().await {
            match event {
                DownloadEvent::Progress(percent) => {
                    context.downloads.set(&url, State::Saving(percent))
                }
                DownloadEvent::Done(Ok(path)) => {
                    context.downloads.set(&url, State::Saved(path));
                    return;
                }
                DownloadEvent::Done(Err(reason)) => {
                    log::warn!("download failed: {reason}");
                    context.downloads.set(&url, State::Failed(reason));
                    return;
                }
            }
        }
        context
            .downloads
            .set(&url, State::Failed("the download stopped".to_owned()));
    });
}

/// Whether a click downloads the file. A personal account downloads none yet: its files open in
/// the browser, as Loop components do.
fn downloads(context: &Ctx, card: &FileCard) -> bool {
    files::downloadable(card) && context.backend.capabilities().files
}

/// A click on a file: download it (`download` starts it), or show it in its folder once it is
/// there. Loop components open in the browser.
fn activate(
    context: &Ctx,
    widget: &impl IsA<gtk::Widget>,
    card: &FileCard,
    download: impl FnOnce() -> async_channel::Receiver<DownloadEvent>,
) {
    if !downloads(context, card) {
        open_in_browser(widget, &card.open_url);
        return;
    }
    match context.downloads.state(&card.open_url) {
        Some(State::Saving(_)) => {}
        Some(State::Saved(path)) if path.exists() => show_in_folder(widget, &path),
        _ => start_download(context, &card.open_url, download()),
    }
}

/// "Open in Browser" and "Copy Link" for a file or link, as actions in the "item" group, with
/// "Download" between them when given.
fn link_menu(
    widget: &impl IsA<gtk::Widget>,
    url: &str,
    download: Option<Box<dyn Fn()>>,
) -> gtk::MenuButton {
    let actions = gio::SimpleActionGroup::new();
    let browser = gio::SimpleAction::new("open-in-browser", None);
    {
        let (url, widget) = (url.to_owned(), widget.clone().upcast::<gtk::Widget>());
        browser.connect_activate(move |_, _| open_in_browser(&widget, &url));
    }
    let copy = gio::SimpleAction::new("copy-link", None);
    {
        let (url, widget) = (url.to_owned(), widget.clone().upcast::<gtk::Widget>());
        copy.connect_activate(move |_, _| widget.clipboard().set_text(&url));
    }
    actions.add_action(&browser);
    actions.add_action(&copy);
    widget.insert_action_group("item", Some(&actions));
    let menu = gio::Menu::new();
    menu.append(Some("Open in Browser"), Some("item.open-in-browser"));
    if let Some(download) = download {
        let action = gio::SimpleAction::new("download", None);
        action.connect_activate(move |_, _| download());
        actions.add_action(&action);
        menu.append(Some("Download"), Some("item.download"));
    }
    menu.append(Some("Copy Link"), Some("item.copy-link"));
    gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text("More Options")
        .valign(gtk::Align::Center)
        .menu_model(&menu)
        .css_classes(["flat", "circular"])
        .build()
}

/// A file shared in a message: download, then show in folder.
pub fn file_card(context: &Ctx, card: &FileCard) -> gtk::Widget {
    let icon = gtk::Image::builder()
        .icon_name(files::icon_name(card.kind))
        .pixel_size(24)
        .build();
    let name = gtk::Label::builder()
        .label(&card.name)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .max_width_chars(32)
        .build();
    let description = files::description(card);
    let detail = gtk::Label::builder()
        .label(&description)
        .xalign(0.0)
        .css_classes(["caption", "dim-label"])
        .build();
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .valign(gtk::Align::Center)
        .build();
    text.append(&name);
    text.append(&detail);
    let content = gtk::Box::builder().spacing(10).build();
    content.append(&icon);
    content.append(&text);
    let main = gtk::Button::builder()
        .child(&content)
        .hexpand(true)
        .css_classes(["flat", "file-card-main"])
        .build();
    if downloads(context, card) {
        context
            .downloads
            .watch(&card.open_url, &detail, description, &main);
    } else {
        main.set_tooltip_text(Some("Open in Browser"));
    }
    {
        let (context, card) = (context.clone(), card.clone());
        main.connect_clicked(move |button| {
            activate(&context, button, &card, || context.backend.download(&card))
        });
    }
    let card_box = gtk::Box::builder()
        .spacing(2)
        .halign(gtk::Align::Start)
        .width_request(FILE_CARD_WIDTH)
        .css_classes(["card", "file-card"])
        .build();
    let more = link_menu(&card_box, &card.open_url, None);
    card_box.append(&main);
    card_box.append(&more);
    card_box.upcast()
}

/// The size a picture shows at: its own, shrunk to fit.
fn shown_size(image: &ImageRef) -> (i32, i32) {
    let (Some(width), Some(height)) = (image.width, image.height) else {
        return IMAGE_DEFAULT;
    };
    if width == 0 || height == 0 {
        return IMAGE_DEFAULT;
    }
    let scale = (IMAGE_MAX.0 as f64 / width as f64)
        .min(IMAGE_MAX.1 as f64 / height as f64)
        .min(1.0);
    (
        ((width as f64 * scale).round() as i32).max(1),
        ((height as f64 * scale).round() as i32).max(1),
    )
}

/// The demo's pictures: a test pattern written once to the temp folder.
fn demo_picture(image: &ImageRef) -> Option<PathBuf> {
    let directory = std::env::temp_dir().join(format!("{}-demo-images", crate::paths::scope()));
    std::fs::create_dir_all(&directory).ok()?;
    let path = directory.join(format!("{}.png", files::safe_file_name(&image.id)));
    if path.exists() {
        return Some(path);
    }
    let seed = image.url.bytes().map(u32::from).sum::<u32>();
    let frame =
        calling::video_pattern::pattern_frame(calling::video_pattern::PatternKind::Screen, seed);
    let picture = calling::video_frame::bgra_from_i420(frame);
    let bytes = glib::Bytes::from_owned(picture.bgra);
    let texture = gdk::MemoryTexture::new(
        picture.width as i32,
        picture.height as i32,
        gdk::MemoryFormat::B8g8r8a8,
        &bytes,
        picture.width as usize * 4,
    );
    texture.save_to_png(&path).ok()?;
    Some(path)
}

fn open_picture(widget: &impl IsA<gtk::Widget>, path: &std::path::Path) {
    let window = widget.root().and_downcast::<gtk::Window>();
    let file = gio::File::for_path(path);
    gtk::FileLauncher::new(Some(&file)).launch(window.as_ref(), gio::Cancellable::NONE, |result| {
        if let Err(error) = result {
            log::warn!("picture not opened: {error}");
        }
    });
}

/// A picture in a message; a click opens it in the image viewer.
pub fn image_widget(context: &Ctx, image: &ImageRef) -> gtk::Widget {
    let (width, height) = shown_size(image);
    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Contain)
        .can_shrink(true)
        .build();
    let spinner = adw::Spinner::builder()
        .width_request(24)
        .height_request(24)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    let stack = gtk::Stack::builder()
        .width_request(width)
        .height_request(height)
        .css_classes(["message-image"])
        .overflow(gtk::Overflow::Hidden)
        .build();
    stack.add_named(&spinner, Some("loading"));
    stack.add_named(&picture, Some("picture"));
    if let Some(alt) = image.alt.as_deref().filter(|alt| !alt.is_empty()) {
        stack.update_property(&[gtk::accessible::Property::Label(alt)]);
        stack.set_tooltip_text(Some(alt));
    }
    let button = gtk::Button::builder()
        .child(&stack)
        .halign(gtk::Align::Start)
        .css_classes(["flat", "image-button"])
        .sensitive(false)
        .build();
    let path: std::rc::Rc<RefCell<Option<PathBuf>>> = std::rc::Rc::default();
    {
        let path = path.clone();
        button.connect_clicked(move |button| {
            if let Some(path) = path.borrow().as_ref() {
                open_picture(button, path);
            }
        });
    }
    let (context, image) = (context.clone(), image.clone());
    let weak = button.downgrade();
    glib::spawn_future_local(async move {
        let file = if context.backend.demo {
            demo_picture(&image)
        } else {
            context.backend.image_file(&image).await
        };
        let Some(button) = weak.upgrade() else {
            return;
        };
        match file {
            Some(file) => {
                picture.set_filename(Some(&file));
                stack.set_visible_child_name("picture");
                button.set_sensitive(true);
                button.set_tooltip_text(Some("Open in Image Viewer"));
                *path.borrow_mut() = Some(file);
            }
            None => button.set_visible(false),
        }
    });
    button.upcast()
}

/// Messages read for the Shared view, as Rusty Teams does.
pub(super) const SHARED_SCAN: usize = 5000;
const EMPTY_SHARED: &str = "No files or links shared here yet.";
pub(super) const SHARED_WIDTH: i32 = 520;
pub(super) const SHARED_HEIGHT: i32 = 580;

/// What a chat or channel shared, after Rusty Teams' Shared tab (`views/shared_tab.rs`): "All",
/// "Files" and "Links", newest first under "This week" and "Earlier". A file downloads like its
/// card in the chat; a link opens in the browser.
///
/// A channel's dialog also lists its library, the channel's Files tab in Teams ("In Library", the
/// default, and "In Messages"; see `super::library`).
pub fn show_shared(context: &Ctx, parent: &impl IsA<gtk::Widget>, target: &super::Target) {
    let (filter, stack) = shared_in_messages(context, target);
    if target.channel {
        super::library::show(context, parent, target, &filter, &stack);
        return;
    }
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.add_top_bar(&filter);
    toolbar.set_content(Some(&stack));
    let dialog = adw::Dialog::builder()
        .title(format!("Shared in {}", target.title))
        .content_width(SHARED_WIDTH)
        .content_height(SHARED_HEIGHT)
        .child(&toolbar)
        .build();
    dialog.present(Some(parent));
}

/// The files and links of the messages, under their All, Files and Links switch.
fn shared_in_messages(context: &Ctx, target: &super::Target) -> (adw::ToggleGroup, gtk::Stack) {
    let records = context
        .backend
        .store
        .messages(&target.id, None, SHARED_SCAN)
        .unwrap_or_else(|error| {
            log::warn!("messages not read from the cache: {error}");
            Vec::new()
        });
    let items = std::rc::Rc::new(files::shared_items(&records));
    let channel = target.channel;

    let filter = adw::ToggleGroup::builder()
        .halign(gtk::Align::Center)
        .margin_bottom(6)
        .build();
    for (name, label) in [("all", "All"), ("files", "Files"), ("links", "Links")] {
        filter.add(adw::Toggle::builder().name(name).label(label).build());
    }
    filter.set_active_name(Some("all"));

    let page = adw::PreferencesPage::new();
    let empty = adw::StatusPage::builder()
        .icon_name("folder-documents-symbolic")
        .title(EMPTY_SHARED)
        .css_classes(["compact"])
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&page, Some("items"));
    stack.add_named(&empty, Some("empty"));

    let groups: std::rc::Rc<RefCell<Vec<adw::PreferencesGroup>>> = std::rc::Rc::default();
    let fill = {
        let (context, items, page, stack, groups) = (
            context.clone(),
            items.clone(),
            page.clone(),
            stack.clone(),
            groups.clone(),
        );
        move |filter: files::Filter| {
            for group in groups.borrow_mut().drain(..) {
                page.remove(&group);
            }
            let today = chrono::Local::now().date_naive();
            let now = chrono::Local::now();
            let mut current: Option<(&str, adw::PreferencesGroup)> = None;
            for item in items.iter().filter(|item| item.matches(filter)) {
                let label = files::group_label(item.created_at, today);
                if current.as_ref().is_none_or(|(shown, _)| *shown != label) {
                    let group = adw::PreferencesGroup::builder().title(label).build();
                    page.add(&group);
                    groups.borrow_mut().push(group.clone());
                    current = Some((label, group));
                }
                if let Some((_, group)) = &current {
                    group.add(&shared_row(&context, item, channel, now));
                }
            }
            stack.set_visible_child_name(if groups.borrow().is_empty() {
                "empty"
            } else {
                "items"
            });
        }
    };
    fill(files::Filter::All);
    filter.connect_active_name_notify(move |filter| {
        fill(match filter.active_name().as_deref() {
            Some("files") => files::Filter::Files,
            Some("links") => files::Filter::Links,
            _ => files::Filter::All,
        });
    });
    (filter, stack)
}

/// The file or link, who shared it and when; in a channel also the post: "Mei Lin in “Release
/// checklist”".
pub(super) fn shared_row(
    context: &Ctx,
    item: &files::SharedItem,
    channel: bool,
    now: chrono::DateTime<chrono::Local>,
) -> adw::ActionRow {
    let subtitle = if !channel || item.post_label.is_empty() {
        item.author.clone()
    } else {
        format!("{} in \u{201c}{}\u{201d}", item.author, item.post_label)
    };
    let row = adw::ActionRow::builder()
        .title(item.name())
        .subtitle(&subtitle)
        .use_markup(false)
        .title_lines(1)
        .subtitle_lines(1)
        .activatable(true)
        .build();
    let (icon, url) = match &item.content {
        files::Content::File(card) => (files::icon_name(card.kind), card.open_url.as_str()),
        files::Content::Link(url) => ("insert-link-symbolic", url.as_str()),
    };
    row.add_prefix(&gtk::Image::from_icon_name(icon));
    let when = gtk::Label::builder()
        .label(crate::format::list_time(item.created_at, now))
        .css_classes(["caption", "dim-label"])
        .build();
    row.add_suffix(&when);
    match &item.content {
        files::Content::File(card) => {
            if files::downloadable(card) {
                let state = gtk::Label::builder()
                    .css_classes(["caption", "accent"])
                    .visible(false)
                    .build();
                row.add_suffix(&state);
                context
                    .downloads
                    .watch(&card.open_url, &state, String::new(), &row);
            } else {
                row.set_tooltip_text(Some("Open in Browser"));
            }
            let (context, card) = (context.clone(), card.clone());
            row.connect_activated(move |row| {
                activate(&context, row, &card, || context.backend.download(&card))
            });
        }
        files::Content::Link(url) => {
            row.set_tooltip_text(Some("Open in Browser"));
            let url = url.clone();
            row.connect_activated(move |row| open_in_browser(row, &url));
        }
    }
    row.add_suffix(&link_menu(&row, url, None));
    row
}

/// After a failed download the listing's link may have expired: the retry looks the file up.
fn retry_at(
    context: &Ctx,
    entry: &DriveEntry,
    listed_at: Option<SystemTime>,
) -> Option<SystemTime> {
    match context.downloads.state(&entry.web_url) {
        Some(State::Failed(_)) => None,
        _ => listed_at,
    }
}

/// A file of a channel's library in its row, like its card in a message: a click downloads it
/// with the progress beside the name, the next shows it in its folder; the menu has Open in
/// Browser, Download and Copy Link. `listed_at` is when its folder was listed.
pub(super) fn library_file_row(
    context: &Ctx,
    row: &adw::ActionRow,
    entry: &DriveEntry,
    listed_at: Option<SystemTime>,
) {
    let card = files::library_card(entry);
    let downloadable = files::downloadable(&card);
    if downloadable {
        let state = gtk::Label::builder()
            .css_classes(["caption", "accent"])
            .visible(false)
            .build();
        row.add_suffix(&state);
        context
            .downloads
            .watch(&card.open_url, &state, String::new(), row);
    } else {
        row.set_tooltip_text(Some("Open in Browser"));
    }
    {
        let (context, card, entry) = (context.clone(), card.clone(), entry.clone());
        row.connect_activated(move |row| {
            activate(&context, row, &card, || {
                context
                    .backend
                    .download_library(&entry, retry_at(&context, &entry, listed_at))
            })
        });
    }
    let download = downloadable.then(|| {
        let (context, entry) = (context.clone(), entry.clone());
        Box::new(move || {
            if !matches!(
                context.downloads.state(&entry.web_url),
                Some(State::Saving(_))
            ) {
                let at = retry_at(&context, &entry, listed_at);
                let events = context.backend.download_library(&entry, at);
                start_download(&context, &entry.web_url, events);
            }
        }) as Box<dyn Fn()>
    });
    row.add_suffix(&link_menu(row, &card.open_url, download));
}
