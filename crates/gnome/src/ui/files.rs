//! Files and pictures in messages, after Rusty Teams (`crates/app/src/views/attachments.rs`,
//! `crates/app-base/src/downloads.rs`): a file card downloads into the Downloads folder, shows
//! its progress, then "Show in folder"; its menu has "Open in Browser" and "Copy Link". An Office
//! document opens in Office for the web instead (`files::browser_url`), with "Download" in its
//! menu. Pictures show in the message and open in the image viewer; videos and the clips sent in
//! Teams play in `player.rs`. Files of a channel's library
//! download the same way (`library_file_row`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use teams_core::{DriveEntry, FileCard, ImageRef};

use super::{Ctx, player};
use crate::backend::DownloadEvent;
use crate::files;
use crate::format::{Clock, list_time};
use crate::i18n::{gettext, gettext_noop, tr};

/// The largest a picture shows in a message.
const IMAGE_MAX: (i32, i32) = (360, 270);
/// Pictures whose size the message does not say.
const IMAGE_DEFAULT: (i32, i32) = (320, 180);
/// The least width of a file card, and of a picture that would be wider: with the avatar beside
/// it, it fits a window of 360 px.
const LEAST_WIDTH: i32 = 256;
/// A link of a kind that is not opened (`open_link`); own text.
fn link_refused() -> String {
    gettext("This link can't be opened")
}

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
    /// A click opens the file in the browser, the image viewer or the video player rather than
    /// only downloading it (`activate`): what the click does.
    opens: Option<&'static str>,
}

/// What a click does, in English: `Watch::show` translates it.
const OPEN_IN_BROWSER: &str = gettext_noop("Open in Browser");
const OPEN_IN_VIEWER: &str = gettext_noop("Open in Image Viewer");
const PLAY: &str = gettext_noop("Play Video");

impl Watch {
    fn show(&self, state: Option<&State>) {
        let (Some(label), Some(tip)) = (self.label.upgrade(), self.tip.upgrade()) else {
            return;
        };
        let (text, tooltip) = match (state, self.opens) {
            (None, Some(opens)) => (self.idle.clone(), gettext(opens)),
            (None, None) => (self.idle.clone(), gettext("Download")),
            (Some(State::Saving(percent)), Some(opens)) => (
                tr!("Saving {percent} %", percent = percent),
                tr!(
                    "{opens} (saving {percent} %)",
                    opens = gettext(opens),
                    percent = percent,
                ),
            ),
            (Some(State::Saving(percent)), None) => (
                tr!("Saving {percent} %", percent = percent),
                gettext("Saving"),
            ),
            // A saved picture still opens in the viewer.
            (Some(State::Saved(path)), Some(OPEN_IN_VIEWER)) => (
                gettext("Saved"),
                tr!(
                    "Open in Image Viewer (saved to {path})",
                    path = path.display(),
                ),
            ),
            (Some(State::Saved(path)), Some(PLAY)) => (
                gettext("Saved"),
                tr!("Play Video (saved to {path})", path = path.display()),
            ),
            (Some(State::Saved(path)), _) => (
                gettext("Show in folder"),
                tr!("Show in folder: {path}", path = path.display()),
            ),
            (Some(State::Failed(reason)), Some(opens)) => (
                gettext("Save failed"),
                tr!(
                    "{opens} (save failed: {reason})",
                    opens = gettext(opens),
                    reason = reason,
                ),
            ),
            (Some(State::Failed(reason)), None) => (
                gettext("Save failed"),
                tr!("Save failed: {reason}. Click to retry", reason = reason),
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

    /// A card of the file that is on the page now.
    fn card_in_view(&self, url: &str) -> Option<gtk::Widget> {
        self.watches
            .borrow()
            .iter()
            .filter(|watch| watch.url == url)
            .filter_map(|watch| watch.tip.upgrade())
            .find(|card| card.is_mapped())
    }

    /// `card` is the file whose download `label` shows.
    fn watch(
        &self,
        card: &FileCard,
        label: &gtk::Label,
        idle: String,
        tip: &impl IsA<gtk::Widget>,
    ) {
        let watch = Watch {
            url: card.open_url.clone(),
            label: label.downgrade(),
            idle,
            tip: tip.upcast_ref::<gtk::Widget>().downgrade(),
            opens: if files::opens_in_viewer(card) {
                Some(OPEN_IN_VIEWER)
            } else if files::plays_here(card) {
                Some(PLAY)
            } else {
                office_url(card).map(|_| OPEN_IN_BROWSER)
            },
        };
        watch.show(self.state(&card.open_url).as_ref());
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
        toast_near(widget.upcast_ref(), &link_refused());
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
        overlay.add_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }
}

pub(super) fn show_in_folder(widget: &impl IsA<gtk::Widget>, path: &std::path::Path) {
    let window = widget.root().and_downcast::<gtk::Window>();
    let file = gio::File::for_path(path);
    gtk::FileLauncher::new(Some(&file)).open_containing_folder(
        window.as_ref(),
        gio::Cancellable::NONE,
        |result| {
            if let Err(error) = result {
                log::warn!("folder not opened: {}", player::reason(&error));
            }
        },
    );
}

fn start_download(context: &Ctx, url: &str, events: async_channel::Receiver<DownloadEvent>) {
    download_then(context, url, events, |_| {});
}

/// Downloads, and hands the saved file to `done`.
fn download_then(
    context: &Ctx,
    url: &str,
    events: async_channel::Receiver<DownloadEvent>,
    done: impl FnOnce(&std::path::Path) + 'static,
) {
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
                    context.downloads.set(&url, State::Saved(path.clone()));
                    done(&path);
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
            .set(&url, State::Failed(gettext("the download stopped")));
    });
}

/// Whether a click downloads the file. A personal account downloads none yet: its files open in
/// the browser, as Loop components do.
fn downloads(context: &Ctx, card: &FileCard) -> bool {
    files::downloadable(card) && context.backend.capabilities().files
}

/// The Office for the web link of an Office document (`files::office_web_url`).
fn office_url(card: &FileCard) -> Option<String> {
    files::office_web_url(&card.name, &card.open_url)
}

/// What a file's Open in Browser opens: an Office document in Office for the web.
fn browser_url(card: &FileCard) -> String {
    files::browser_url(&card.name, &card.open_url)
}

/// A click on a file: download it (`download` starts it), or show it in its folder once it is
/// there. Loop components open in the browser, and so do Office documents with an Office for the
/// web link, also while one downloads from the menu: Teams opens those in its own Office viewer,
/// which Conflux does not have. A picture opens in the image viewer, a video plays.
/// `download` fetches the file into the folder it is given.
fn activate(
    context: &Ctx,
    widget: &impl IsA<gtk::Widget>,
    card: &FileCard,
    download: impl FnOnce(PathBuf) -> async_channel::Receiver<DownloadEvent>,
) {
    if !downloads(context, card) {
        open_in_browser(widget, &browser_url(card));
        return;
    }
    // A picture opens in the image viewer, as in Rusty Teams (#972): fetched again on every
    // click, into the account's picture folder rather than Downloads. One that turned out to be
    // no picture was saved to Downloads: it shows there, as another saved file.
    if files::opens_in_viewer(card) {
        let saved = match context.downloads.state(&card.open_url) {
            Some(State::Saved(path)) if path.exists() && !files::is_raster_picture(&path) => {
                Some(path)
            }
            _ => None,
        };
        if context.backend.demo {
            if let Some(path) = demo_picture(&card.name) {
                open_outside(widget, &path);
            }
        } else if let Some(path) = saved {
            show_in_folder(widget, &path);
        } else {
            view_picture(
                context,
                widget,
                &card.open_url,
                download(context.backend.picture_directory()),
            );
        }
        return;
    }
    if files::plays_here(card) {
        play_file(context, widget, card, download);
        return;
    }
    let office = office_url(card);
    match (context.downloads.state(&card.open_url), office) {
        (Some(State::Saved(path)), _) if path.exists() => show_in_folder(widget, &path),
        (_, Some(url)) => open_in_browser(widget, &url),
        (Some(State::Saving(_)), None) => {}
        (_, None) => start_download(
            context,
            &card.open_url,
            download(context.backend.downloads_directory()),
        ),
    }
}

/// Opens the picture once it is in, or says it could not be fetched. A file whose bytes are no
/// raster picture is not launched: it moves to the downloads folder, as a Download of `url`,
/// and a toast says so.
fn view_picture(
    context: &Ctx,
    widget: &impl IsA<gtk::Widget>,
    url: &str,
    events: async_channel::Receiver<DownloadEvent>,
) {
    let (context, url) = (context.clone(), url.to_owned());
    let widget = widget.upcast_ref::<gtk::Widget>().downgrade();
    glib::spawn_future_local(async move {
        let outcome = loop {
            match events.recv().await {
                Ok(DownloadEvent::Progress(_)) => {}
                Ok(DownloadEvent::Done(outcome)) => break outcome,
                Err(_) => break Err(gettext("the download stopped")),
            }
        };
        let Some(widget) = widget.upgrade() else {
            return;
        };
        match outcome {
            Ok(path) if files::is_raster_picture(&path) => open_outside(&widget, &path),
            Ok(path) => {
                log::warn!("not a picture by its bytes: kept as a download");
                let moved = move_to_downloads(&context, &path);
                if let Ok(saved) = &moved {
                    let name = saved.file_name().unwrap_or_default().to_string_lossy();
                    toast_near(&widget, &tr!("{name} was saved to Downloads", name = name));
                }
                let (sender, events) = async_channel::bounded(1);
                let _ = sender.try_send(DownloadEvent::Done(moved));
                start_download(&context, &url, events);
            }
            Err(reason) => {
                log::warn!("picture not fetched: {reason}");
                toast_near(&widget, &gettext("The picture could not be opened"));
            }
        }
    });
}

/// Plays a video file: it is saved to Downloads first, as other files are, with its progress on
/// the card.
fn play_file(
    context: &Ctx,
    widget: &impl IsA<gtk::Widget>,
    card: &FileCard,
    download: impl FnOnce(PathBuf) -> async_channel::Receiver<DownloadEvent>,
) {
    match context.downloads.state(&card.open_url) {
        Some(State::Saved(path)) if path.exists() && files::is_video(&path) => {
            play_saved(widget, path, &card.name);
        }
        Some(State::Saved(path)) if path.exists() => show_in_folder(widget, &path),
        Some(State::Saving(_)) => {}
        _ => {
            let window = widget.root().and_downcast::<gtk::Window>();
            let window = window.map(|window| window.downgrade());
            let (downloads, url) = (context.clone(), card.open_url.clone());
            let (name, clicked) = (card.name.clone(), Instant::now());
            download_then(
                context,
                &card.open_url,
                download(context.backend.downloads_directory()),
                move |path| {
                    // The card may be another one than was clicked: its message is drawn again
                    // when it changes, as one just sent does. A quick download plays in any
                    // case; after a long one, when you have gone elsewhere, another click does.
                    let window = window.and_then(|window| window.upgrade());
                    let window = window.filter(|_| clicked.elapsed() < STILL_WAITING);
                    let card = downloads.downloads.card_in_view(&url);
                    let Some(widget) = card.or(window.and_upcast()) else {
                        log::info!("video saved, not played: its message is out of view");
                        return;
                    };
                    if files::is_video(path) {
                        play_saved(&widget, path.to_owned(), &name);
                    } else {
                        log::warn!("not a video by its bytes: kept as a download");
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        toast_near(&widget, &tr!("{name} was saved to Downloads", name = name));
                    }
                },
            );
        }
    }
}

/// So soon after the click, a video plays wherever you are in Conflux.
const STILL_WAITING: Duration = Duration::from_secs(15);

fn play_saved(widget: &impl IsA<gtk::Widget>, path: PathBuf, name: &str) {
    player::open(widget, path, name, player::Source::Saved);
}

/// Clips sent in Teams that are being fetched, by address, with the buttons that wait for them:
/// a list drawn again meanwhile has a new one.
#[derive(Default)]
pub struct Clips {
    waiting: RefCell<HashMap<String, Vec<ClipButton>>>,
}

struct ClipButton {
    button: glib::WeakRef<gtk::Button>,
    /// The play sign, or a spinner.
    sign: glib::WeakRef<gtk::Stack>,
}

impl ClipButton {
    fn show(&self, waiting: bool) {
        if let (Some(button), Some(sign)) = (self.button.upgrade(), self.sign.upgrade()) {
            button.set_sensitive(!waiting);
            sign.set_visible_child_name(if waiting { "loading" } else { "play" });
        }
    }
}

impl Clips {
    /// Whether the clip is being fetched: the button then waits for it too.
    fn join(&self, url: &str, button: &gtk::Button, sign: &gtk::Stack) -> bool {
        let mut waiting = self.waiting.borrow_mut();
        let Some(buttons) = waiting.get_mut(url) else {
            return false;
        };
        let joined = ClipButton {
            button: button.downgrade(),
            sign: sign.downgrade(),
        };
        joined.show(true);
        buttons.push(joined);
        true
    }
}

/// Plays a clip sent in Teams, kept with the message pictures.
fn play_clip(context: &Ctx, button: &gtk::Button, sign: &gtk::Stack, url: &str) {
    if context.clips.join(url, button, sign) {
        return;
    }
    context
        .clips
        .waiting
        .borrow_mut()
        .insert(url.to_owned(), Vec::new());
    context.clips.join(url, button, sign);
    let clip = ImageRef {
        id: url.to_owned(),
        url: url.to_owned(),
        width: None,
        height: None,
        alt: None,
    };
    let context = context.clone();
    glib::spawn_future_local(async move {
        let file = picture_file(&context, &clip).await;
        let waiting = context.clips.waiting.borrow_mut().remove(&clip.url);
        let waiting = waiting.unwrap_or_default();
        for button in &waiting {
            button.show(false);
        }
        // None: you have gone elsewhere meanwhile, and another click plays it.
        let Some(button) = waiting
            .iter()
            .filter_map(|waiting| waiting.button.upgrade())
            .find(|button| button.is_mapped())
        else {
            return;
        };
        match file {
            Some(path) if files::is_video(&path) => {
                player::open(&button, path, &gettext("Video"), player::Source::Clip);
            }
            _ => toast_near(
                button.upcast_ref(),
                &gettext("The video could not be opened"),
            ),
        }
    });
}

/// Moves a fetched file into the downloads folder under a free name.
fn move_to_downloads(context: &Ctx, path: &std::path::Path) -> Result<PathBuf, String> {
    let directory = context.backend.downloads_directory();
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("download");
    let target = directory.join(files::free_name(&directory, name));
    std::fs::rename(path, &target)
        .or_else(|_| std::fs::copy(path, &target).and_then(|_| std::fs::remove_file(path)))
        .map_err(|error| error.to_string())?;
    Ok(target)
}

/// A menu's Download: `download` starts it unless the file at `url` is being saved already.
fn download_item(
    context: &Ctx,
    url: &str,
    download: impl Fn() -> async_channel::Receiver<DownloadEvent> + 'static,
) -> Box<dyn Fn()> {
    let (context, url) = (context.clone(), url.to_owned());
    Box::new(move || {
        if !matches!(context.downloads.state(&url), Some(State::Saving(_))) {
            start_download(&context, &url, download());
        }
    })
}

/// Download in the menu of a message's file when a click opens it in the browser or the image
/// viewer, or plays it, instead.
fn menu_download(context: &Ctx, card: &FileCard) -> Option<Box<dyn Fn()>> {
    let elsewhere =
        office_url(card).is_some() || files::opens_in_viewer(card) || files::plays_here(card);
    (downloads(context, card) && elsewhere).then(|| {
        let (backend, file) = (context.backend.clone(), card.clone());
        download_item(context, &card.open_url, move || backend.download(&file))
    })
}

/// Rename… and Delete… below a menu's other entries.
pub(super) fn add_section(button: &gtk::MenuButton, section: Option<&gio::Menu>) {
    let menu = button.menu_model().and_downcast::<gio::Menu>();
    if let (Some(menu), Some(section)) = (menu, section) {
        menu.append_section(None, section);
    }
}

/// "Open in Browser" (`open`) and "Copy Link" (`link`) for a file or link, as actions in the
/// "item" group, with "Download" between them when given.
fn link_menu(
    widget: &impl IsA<gtk::Widget>,
    open: &str,
    link: &str,
    download: Option<Box<dyn Fn()>>,
) -> gtk::MenuButton {
    let actions = gio::SimpleActionGroup::new();
    // The widget owns these actions: they hold it weakly, or it would never be freed.
    let browser = gio::SimpleAction::new("open-in-browser", None);
    {
        let (url, widget) = (
            open.to_owned(),
            widget.upcast_ref::<gtk::Widget>().downgrade(),
        );
        browser.connect_activate(move |_, _| {
            if let Some(widget) = widget.upgrade() {
                open_in_browser(&widget, &url);
            }
        });
    }
    let copy = gio::SimpleAction::new("copy-link", None);
    {
        let (url, widget) = (
            link.to_owned(),
            widget.upcast_ref::<gtk::Widget>().downgrade(),
        );
        copy.connect_activate(move |_, _| {
            if let Some(widget) = widget.upgrade() {
                widget.clipboard().set_text(&url);
            }
        });
    }
    actions.add_action(&browser);
    actions.add_action(&copy);
    widget.insert_action_group("item", Some(&actions));
    let menu = gio::Menu::new();
    menu.append(
        Some(gettext("Open in Browser").as_str()),
        Some("item.open-in-browser"),
    );
    if let Some(download) = download {
        let action = gio::SimpleAction::new("download", None);
        action.connect_activate(move |_, _| download());
        actions.add_action(&action);
        menu.append(Some(gettext("Download").as_str()), Some("item.download"));
    }
    menu.append(Some(gettext("Copy Link").as_str()), Some("item.copy-link"));
    gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text(gettext("More Options"))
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
        .css_classes(["caption", "dimmed"])
        .build();
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .valign(gtk::Align::Center)
        .build();
    text.append(&name);
    text.append(&detail);
    let content = gtk::Box::builder().spacing(12).build();
    content.append(&icon);
    content.append(&text);
    let main = gtk::Button::builder()
        .child(&content)
        .hexpand(true)
        .css_classes(["flat", "file-card-main"])
        .build();
    if downloads(context, card) {
        context.downloads.watch(card, &detail, description, &main);
    } else {
        main.set_tooltip_text(Some(&gettext(OPEN_IN_BROWSER)));
    }
    {
        let (context, card) = (context.clone(), card.clone());
        main.connect_clicked(move |button| {
            activate(&context, button, &card, |directory| {
                context.backend.download_to(&card, directory)
            })
        });
    }
    let card_box = gtk::Box::builder()
        .spacing(2)
        .halign(gtk::Align::Start)
        .width_request(LEAST_WIDTH)
        .css_classes(["card", "file-card"])
        .build();
    let more = link_menu(
        &card_box,
        &browser_url(card),
        &card.open_url,
        menu_download(context, card),
    );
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

/// Gives its child the size a picture shows at, less where there is no room for its width.
mod picture_layout {
    use std::cell::Cell;

    use gtk::glib;
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

    #[derive(Default)]
    pub struct PictureLayout {
        pub size: Cell<(i32, i32)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PictureLayout {
        const NAME: &'static str = "ConfluxPictureLayout";
        type Type = super::PictureLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for PictureLayout {}

    impl LayoutManagerImpl for PictureLayout {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            _: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let (width, height) = self.size.get();
            let least = width.min(super::LEAST_WIDTH);
            if orientation == gtk::Orientation::Horizontal {
                return (least, width, -1, -1);
            }
            let at = |available| super::scaled_height((width, height), available);
            // For any width: the height at the least one is enough.
            let min = at(if for_size < 0 { least } else { for_size });
            (min, at(for_size), -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, baseline: i32) {
            if let Some(child) = widget.first_child() {
                child.allocate(width, height, baseline, None);
            }
        }
    }
}

glib::wrapper! {
    pub struct PictureLayout(ObjectSubclass<picture_layout::PictureLayout>)
        @extends gtk::LayoutManager;
}

impl PictureLayout {
    fn new(width: i32, height: i32) -> Self {
        use gtk::subclass::prelude::ObjectSubclassIsExt;
        let layout: Self = glib::Object::new();
        layout.imp().size.set((width, height));
        layout
    }
}

/// The height of a picture of this size when only `available` px (-1: any) are there for its width.
fn scaled_height((width, height): (i32, i32), available: i32) -> i32 {
    if (0..width).contains(&available) {
        (f64::from(height) * f64::from(available) / f64::from(width)).round() as i32
    } else {
        height
    }
}

/// The demo's pictures: a made-up whiteboard, drawn once into the temp folder.
fn demo_picture(id: &str) -> Option<PathBuf> {
    let path = files::demo_picture_path(id)?;
    if path.exists() {
        return Some(path);
    }
    let (width, height) = (1280, 720);
    let mut surface =
        gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, width, height).ok()?;
    {
        let cr = gtk::cairo::Context::new(&surface).ok()?;
        draw_whiteboard(&cr, f64::from(width), f64::from(height)).ok()?;
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let bytes = glib::Bytes::from(&*surface.data().ok()?);
    let texture = gdk::MemoryTexture::new(
        width,
        height,
        gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &bytes,
        stride,
    );
    texture.save_to_png(&path).ok()?;
    Some(path)
}

type Rgb = (f64, f64, f64);

fn hex(rgb: u32) -> Rgb {
    let channel = |shift: u32| f64::from((rgb >> shift) & 0xff) / 255.;
    (channel(16), channel(8), channel(0))
}

/// A whiteboard after a planning session: sticky notes joined by marker arrows.
fn draw_whiteboard(
    cr: &gtk::cairo::Context,
    width: f64,
    height: f64,
) -> Result<(), gtk::cairo::Error> {
    use gtk::cairo::{FontSlant, FontWeight, LineCap};
    let ink = hex(0x24324a);
    let marker = hex(0x3b6fd4);
    // Frame, board and a faint dot grid.
    cr.set_source_rgb(0.79, 0.81, 0.84);
    cr.paint()?;
    cr.set_source_rgb(0.992, 0.992, 0.988);
    cr.rectangle(14., 14., width - 28., height - 28.);
    cr.fill()?;
    cr.set_source_rgb(0.89, 0.9, 0.92);
    for x in (40..width as i32 - 20).step_by(40) {
        for y in (40..height as i32 - 20).step_by(40) {
            cr.arc(f64::from(x), f64::from(y), 1.6, 0., std::f64::consts::TAU);
            cr.fill()?;
        }
    }
    // Title, underlined in marker.
    cr.select_font_face("Sans", FontSlant::Normal, FontWeight::Bold);
    cr.set_font_size(50.);
    cr.set_source_rgb(ink.0, ink.1, ink.2);
    cr.move_to(70., 112.);
    cr.show_text("Release 1.4 plan")?;
    cr.set_line_cap(LineCap::Round);
    cr.set_line_width(6.);
    cr.set_source_rgb(marker.0, marker.1, marker.2);
    cr.move_to(72., 132.);
    cr.curve_to(180., 126., 300., 136., 470., 127.);
    cr.stroke()?;

    let notes: [(&str, f64, f64, f64, f64, u32, f64); 5] = [
        ("Tests", 100., 230., 220., 160., 0xa8d8ff, -2.5),
        ("QA on Wed", 520., 215., 220., 160., 0xffe680, 2.),
        ("Ship 1.4", 930., 240., 240., 180., 0xb8efb0, -1.5),
        ("Docs", 180., 470., 220., 160., 0xffb8cc, 3.),
        ("Changelog", 540., 480., 220., 160., 0xffcf99, -2.),
    ];
    for (text, x, y, w, h, color, degrees) in notes {
        sticky_note(cr, text, (x, y, w, h), hex(color), degrees)?;
    }
    let arrows = [
        [(335., 300.), (390., 255.), (445., 255.), (505., 290.)],
        [(755., 290.), (800., 265.), (835., 280.), (868., 305.)],
        [(415., 555.), (450., 590.), (490., 590.), (525., 560.)],
        [(775., 545.), (850., 540.), (920., 510.), (962., 470.)],
    ];
    for points in arrows {
        arrow(cr, points, marker)?;
    }
    // A red ring around the goal, as drawn by hand: a little open where the pen started.
    cr.save()?;
    cr.translate(1050., 330.);
    cr.scale(1.33, 1.);
    cr.arc(0., 0., 128., 0.35, std::f64::consts::TAU + 0.15);
    cr.restore()?;
    cr.set_source_rgb(0.88, 0.28, 0.31);
    cr.set_line_width(4.);
    cr.stroke()?;
    // A tick for the done tests.
    cr.set_source_rgb(0.18, 0.62, 0.33);
    cr.set_line_width(7.);
    cr.move_to(118., 205.);
    cr.line_to(138., 225.);
    cr.line_to(176., 180.);
    cr.stroke()?;
    Ok(())
}

fn sticky_note(
    cr: &gtk::cairo::Context,
    text: &str,
    (x, y, w, h): (f64, f64, f64, f64),
    (r, g, b): Rgb,
    degrees: f64,
) -> Result<(), gtk::cairo::Error> {
    cr.save()?;
    cr.translate(x + w / 2., y + h / 2.);
    cr.rotate(degrees.to_radians());
    cr.set_source_rgba(0., 0., 0., 0.1);
    cr.rectangle(-w / 2. + 5., -h / 2. + 8., w, h);
    cr.fill()?;
    cr.set_source_rgb(r, g, b);
    cr.rectangle(-w / 2., -h / 2., w, h);
    cr.fill()?;
    cr.set_source_rgba(0., 0., 0., 0.05);
    cr.rectangle(-w / 2., -h / 2., w, h * 0.18);
    cr.fill()?;
    cr.select_font_face(
        "Sans",
        gtk::cairo::FontSlant::Normal,
        gtk::cairo::FontWeight::Bold,
    );
    cr.set_font_size(if w > 230. { 42. } else { 34. });
    let extents = cr.text_extents(text)?;
    cr.set_source_rgb(0.17, 0.2, 0.27);
    cr.move_to(
        -extents.width() / 2. - extents.x_bearing(),
        -extents.height() / 2. - extents.y_bearing() + h * 0.06,
    );
    cr.show_text(text)?;
    cr.restore()
}

/// A marker arrow along a curve, with its head at the last point.
fn arrow(
    cr: &gtk::cairo::Context,
    points: [(f64, f64); 4],
    (r, g, b): Rgb,
) -> Result<(), gtk::cairo::Error> {
    let [(x0, y0), (x1, y1), (x2, y2), (x3, y3)] = points;
    cr.set_source_rgb(r, g, b);
    cr.set_line_width(6.);
    cr.move_to(x0, y0);
    cr.curve_to(x1, y1, x2, y2, x3, y3);
    cr.stroke()?;
    let angle = (y3 - y2).atan2(x3 - x2);
    for side in [-1., 1.] {
        let head = angle + side * 2.6;
        cr.move_to(x3, y3);
        cr.line_to(x3 + 22. * head.cos(), y3 + 22. * head.sin());
    }
    cr.stroke()
}

/// Opens a file in the app the desktop has for it.
pub(super) fn open_outside(widget: &impl IsA<gtk::Widget>, path: &std::path::Path) {
    let window = widget.root().and_downcast::<gtk::Window>();
    let file = gio::File::for_path(path);
    gtk::FileLauncher::new(Some(&file)).launch(window.as_ref(), gio::Cancellable::NONE, |result| {
        if let Err(error) = result {
            log::warn!("file not opened: {}", player::reason(&error));
        }
    });
}

/// The file of a picture in a message or of a GIF's preview.
pub(super) async fn picture_file(context: &Ctx, image: &ImageRef) -> Option<PathBuf> {
    if context.backend.demo {
        if image.url == crate::demo_video::CLIP {
            return demo_clip().await;
        }
        if let Some(path) = crate::gifs::demo_sticker(&image.url) {
            return Some(path);
        }
        // A GIF is the same file in the search and in a message, where its id is another.
        match crate::gifs::demo_path(&image.url) {
            Some(path) => Some(path),
            None => demo_picture(&image.id),
        }
    } else {
        context.backend.image_file(image).await
    }
}

async fn demo_clip() -> Option<PathBuf> {
    let path = files::demo_picture_path("clip")?.with_extension("webm");
    if !path.exists() {
        let made = path.clone();
        let written = gio::spawn_blocking(move || {
            // Under its name only when it is whole.
            let part = made.with_extension("part");
            crate::demo_video::write(&part)?;
            std::fs::rename(&part, &made).map_err(|error| error.to_string())
        });
        if let Err(error) = written.await.ok()? {
            log::warn!("{error}");
            return None;
        }
    }
    Some(path)
}

/// A picture in a message; a click opens it in the image viewer. The picture of a clip sent in
/// Teams has a play sign, and a click plays the clip.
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
        .css_classes(["message-image"])
        .overflow(gtk::Overflow::Hidden)
        .build();
    stack.add_named(&spinner, Some("loading"));
    stack.add_named(&picture, Some("picture"));
    if let Some(alt) = image.alt.as_deref().filter(|alt| !alt.is_empty()) {
        stack.update_property(&[gtk::accessible::Property::Label(alt)]);
        stack.set_tooltip_text(Some(alt));
    }
    let clip = image.video_url();
    let shown = gtk::Overlay::builder().child(&stack).build();
    let sign = gtk::Stack::new();
    if clip.is_some() {
        let play = gtk::Image::builder()
            .icon_name("media-playback-start-symbolic")
            .pixel_size(24)
            .build();
        sign.add_named(&play, Some("play"));
        sign.add_named(&adw::Spinner::new(), Some("loading"));
        sign.set_halign(gtk::Align::Center);
        sign.set_valign(gtk::Align::Center);
        sign.add_css_class("clip-play");
        shown.add_overlay(&sign);
    }
    // The size is kept while the picture loads; in a narrow window it shrinks in proportion.
    let frame = adw::Bin::builder().child(&shown).build();
    frame.set_layout_manager(Some(PictureLayout::new(width, height)));
    let button = gtk::Button::builder()
        .child(&frame)
        .halign(gtk::Align::Start)
        .css_classes(["flat", "image-button"])
        .sensitive(false)
        .build();
    let path: std::rc::Rc<RefCell<Option<PathBuf>>> = std::rc::Rc::default();
    {
        let path = path.clone();
        let (context, clip, sign) = (context.clone(), clip.clone(), sign.clone());
        button.connect_clicked(move |button| {
            if let Some(clip) = &clip {
                play_clip(&context, button, &sign, clip);
            } else if let Some(path) = path.borrow().as_ref() {
                open_outside(button, path);
            }
        });
    }
    if let Some(clip) = &clip {
        // It can be played without its picture too.
        button.set_sensitive(true);
        context.clips.join(clip, &button, &sign);
        if let Some(alt) = image.alt.as_deref().filter(|alt| !alt.is_empty()) {
            button.update_property(&[gtk::accessible::Property::Description(alt)]);
        }
        button.set_tooltip_text(Some(&gettext(PLAY)));
        button.update_property(&[gtk::accessible::Property::Label(&gettext(PLAY))]);
    }
    let (context, image) = (context.clone(), image.clone());
    let weak = button.downgrade();
    glib::spawn_future_local(async move {
        let file = picture_file(&context, &image).await;
        let Some(button) = weak.upgrade() else {
            return;
        };
        match file {
            Some(file) => {
                picture.set_filename(Some(&file));
                super::animation::play(&picture, file.clone(), width);
                stack.set_visible_child_name("picture");
                if clip.is_none() {
                    button.set_sensitive(true);
                    button.set_tooltip_text(Some(&gettext(OPEN_IN_VIEWER)));
                }
                *path.borrow_mut() = Some(file);
            }
            None if clip.is_some() => spinner.set_visible(false),
            None => button.set_visible(false),
        }
    });
    button.upcast()
}

/// Messages read for the Shared view, as Rusty Teams does.
pub(super) const SHARED_SCAN: usize = 5000;
fn empty_shared() -> String {
    gettext("No files or links shared here yet.")
}
pub(super) const SHARED_WIDTH: i32 = 520;
pub(super) const SHARED_HEIGHT: i32 = 580;
/// The search's own texts: Microsoft's support pages describe searching the Shared tab, but its
/// strings are not in the sources Conflux follows (its keyword search was announced as coming,
/// MC800850 and MC1025217).
pub(super) fn search_shared() -> String {
    gettext("Search files and links")
}

fn no_results_title() -> String {
    gettext("No Results Found")
}

fn no_results_hint() -> String {
    gettext("Try a different search")
}

/// A list's search, the GNOME way: the header bar's button (Ctrl+F) shows the bar and its entry;
/// Escape hides it and clears what was typed. With `capture_keys`, typing anywhere in the page
/// searches, and Escape from the list closes the search before the dialog.
pub(super) struct Search {
    pub button: gtk::ToggleButton,
    pub bar: gtk::SearchBar,
    pub entry: gtk::SearchEntry,
}

impl Search {
    pub fn new(placeholder: &str) -> Search {
        let button = gtk::ToggleButton::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text(gettext("Search (Ctrl+F)"))
            .build();
        button.update_property(&[gtk::accessible::Property::Label(&gettext("Search"))]);
        let entry = gtk::SearchEntry::builder().hexpand(true).build();
        let bar = gtk::SearchBar::builder()
            .child(&adw::Clamp::builder().child(&entry).build())
            .build();
        bar.connect_entry(&entry);
        button
            .bind_property("active", &bar, "search-mode-enabled")
            .bidirectional()
            .sync_create()
            .build();
        let search = Search { button, bar, entry };
        search.set_placeholder(placeholder);
        search
    }

    /// What the entry says while empty, and its name for a screen reader.
    pub fn set_placeholder(&self, placeholder: &str) {
        self.entry.set_placeholder_text(Some(placeholder));
        self.entry
            .update_property(&[gtk::accessible::Property::Label(placeholder)]);
    }

    /// Ctrl+F: the bar, its entry focused.
    pub fn start(&self) {
        self.bar.set_search_mode(true);
        self.entry.grab_focus();
    }

    pub fn query(&self) -> files::Query {
        files::Query::new(&self.entry.text())
    }

    /// Text typed in `page` goes to the search, which opens for it; Escape there closes an
    /// open search.
    pub fn capture_keys(&self, page: &impl IsA<gtk::Widget>) {
        self.bar.set_key_capture_widget(Some(page));
        let keys = gtk::EventControllerKey::new();
        let bar = self.bar.downgrade();
        keys.connect_key_pressed(move |_, key, _, _| match bar.upgrade() {
            Some(bar) if key == gdk::Key::Escape && bar.is_search_mode() => {
                bar.set_search_mode(false);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        page.add_controller(keys);
    }

    /// Down in the entry moves into `list` while it is shown: to its first row.
    pub fn down_into(&self, list: &impl IsA<gtk::Widget>) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let list = list.upcast_ref::<gtk::Widget>().downgrade();
        keys.connect_key_pressed(move |_, key, _, _| {
            let moved = key == gdk::Key::Down
                && list.upgrade().is_some_and(|list| {
                    list.is_mapped() && list.child_focus(gtk::DirectionType::TabForward)
                });
            if moved {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.entry.add_controller(keys);
    }
}

/// Ctrl+F in `dialog` runs `start`.
pub(super) fn search_shortcut(dialog: &adw::Dialog, start: impl Fn() + 'static) {
    let keys = gtk::ShortcutController::new();
    keys.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("<Control>f"),
        Some(gtk::CallbackAction::new(move |_, _| {
            start();
            glib::Propagation::Stop
        })),
    ));
    dialog.add_controller(keys);
}

/// What a search that finds nothing shows.
pub(super) fn no_results() -> adw::StatusPage {
    adw::StatusPage::builder()
        .icon_name("system-search-symbolic")
        .title(no_results_title())
        .description(no_results_hint())
        .css_classes(["compact"])
        .build()
}

/// What a chat or channel shared, after Rusty Teams' Shared tab (`views/shared_tab.rs`): "All",
/// "Files" and "Links", newest first under "This week" and "Earlier". A file downloads like its
/// card in the chat; a link opens in the browser. The search (Ctrl+F) narrows the list as you
/// type, together with the switch.
///
/// A channel's dialog also lists its library, the channel's Files tab in Teams ("In Library", the
/// default, and "In Messages"; see `super::library`).
pub fn show_shared(context: &Ctx, parent: &impl IsA<gtk::Widget>, target: &super::Target) {
    if target.channel {
        super::library::show(context, parent, target);
        return;
    }
    let search = Search::new(&search_shared());
    let (filter, stack) = shared_in_messages(context, target, &search.entry);
    search.down_into(&stack);
    let header = adw::HeaderBar::new();
    header.pack_start(&search.button);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&search.bar);
    toolbar.add_top_bar(&filter);
    toolbar.set_content(Some(&stack));
    search.capture_keys(&toolbar);
    let dialog = adw::Dialog::builder()
        .title(tr!("Shared in {name}", name = target.title))
        .content_width(SHARED_WIDTH)
        .content_height(SHARED_HEIGHT)
        .child(&toolbar)
        .build();
    search_shortcut(&dialog, move || search.start());
    dialog.present(Some(parent));
}

/// The files and links of the messages, under their All, Files and Links switch, narrowed to
/// what `entry` searches for.
pub(super) fn shared_in_messages(
    context: &Ctx,
    target: &super::Target,
    entry: &gtk::SearchEntry,
) -> (adw::ToggleGroup, gtk::Stack) {
    let records = context
        .backend
        .store
        .messages(&target.id, None, SHARED_SCAN)
        .unwrap_or_else(|error| {
            log::warn!("messages not read from the cache: {error}");
            Vec::new()
        });
    let channel = target.channel;

    let filter = adw::ToggleGroup::builder()
        .halign(gtk::Align::Center)
        .margin_bottom(6)
        .build();
    for (name, label) in [
        ("all", gettext("All")),
        ("files", gettext("Files")),
        ("links", gettext("Links")),
    ] {
        filter.add(adw::Toggle::builder().name(name).label(label).build());
    }
    filter.set_active_name(Some("all"));

    let page = adw::PreferencesPage::new();
    let empty = adw::StatusPage::builder()
        .icon_name("folder-documents-symbolic")
        .title(empty_shared())
        .css_classes(["compact"])
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&page, Some("items"));
    stack.add_named(&empty, Some("empty"));
    stack.add_named(&no_results(), Some("no-results"));

    // Each row is made once, in its group; the switch and the search only show or hide rows.
    type Rows = Vec<(adw::ActionRow, files::SharedItem, String)>;
    let mut groups: Vec<(String, adw::PreferencesGroup, Rows)> = Vec::new();
    let now = chrono::Local::now();
    for item in files::shared_items(&records) {
        let label = files::group_label(item.created_at, now.date_naive());
        if groups.last().is_none_or(|(shown, _, _)| *shown != label) {
            let group = adw::PreferencesGroup::builder().title(&label).build();
            page.add(&group);
            groups.push((label, group, Vec::new()));
        }
        let row = shared_row(context, &item, channel, now);
        let text = item.search_text();
        if let Some((_, group, rows)) = groups.last_mut() {
            group.add(&row);
            rows.push((row, item, text));
        }
    }
    stack.set_visible_child_name(if groups.is_empty() { "empty" } else { "items" });

    // Only while the list is shown: a channel's "In Library" types into the same search.
    let refill = {
        let (filter, entry, stack) = (filter.downgrade(), entry.downgrade(), stack.downgrade());
        move || {
            let (Some(filter), Some(entry), Some(stack)) =
                (filter.upgrade(), entry.upgrade(), stack.upgrade())
            else {
                return;
            };
            if !stack.is_mapped() {
                return;
            }
            let shown = match filter.active_name().as_deref() {
                Some("files") => files::Filter::Files,
                Some("links") => files::Filter::Links,
                _ => files::Filter::All,
            };
            let query = files::Query::new(&entry.text());
            let mut found = false;
            for (_, group, rows) in &groups {
                let mut in_group = false;
                for (row, item, text) in rows {
                    let visible = item.matches(shown) && query.finds(text);
                    row.set_visible(visible);
                    in_group |= visible;
                }
                group.set_visible(in_group);
                found |= in_group;
            }
            stack.set_visible_child_name(match (found, query.is_empty()) {
                (true, _) => "items",
                (false, true) => "empty",
                (false, false) => "no-results",
            });
        }
    };
    let refill = std::rc::Rc::new(refill);
    {
        let refill = refill.clone();
        filter.connect_active_name_notify(move |_| refill());
    }
    {
        let refill = refill.clone();
        stack.connect_map(move |_| refill());
    }
    entry.connect_search_changed(move |_| refill());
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
        tr!(
            "{author} in \u{201c}{post}\u{201d}",
            author = item.author,
            post = item.post_label,
        )
    };
    let row = adw::ActionRow::builder()
        .title(item.name())
        .subtitle(&subtitle)
        .use_markup(false)
        .title_lines(1)
        .subtitle_lines(1)
        .activatable(true)
        .build();
    let icon = match &item.content {
        files::Content::File(card) => files::icon_name(card.kind),
        files::Content::Link(_) => "insert-link-symbolic",
    };
    row.add_prefix(&gtk::Image::from_icon_name(icon));
    let when = gtk::Label::builder()
        .label(list_time(item.created_at, now, Clock::current()))
        .css_classes(["caption", "dimmed"])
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
                context.downloads.watch(card, &state, String::new(), &row);
            } else {
                row.set_tooltip_text(Some(&gettext(OPEN_IN_BROWSER)));
            }
            let menu = link_menu(
                &row,
                &browser_url(card),
                &card.open_url,
                menu_download(context, card),
            );
            let (context, card) = (context.clone(), card.clone());
            row.connect_activated(move |row| {
                activate(&context, row, &card, |directory| {
                    context.backend.download_to(&card, directory)
                })
            });
            row.add_suffix(&menu);
        }
        files::Content::Link(url) => {
            row.set_tooltip_text(Some(&gettext(OPEN_IN_BROWSER)));
            row.add_suffix(&link_menu(&row, url, url, None));
            let url = url.clone();
            row.connect_activated(move |row| open_in_browser(row, &url));
        }
    }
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
    change: Option<&gio::Menu>,
) {
    let card = files::library_card(entry);
    let downloadable = files::downloadable(&card);
    if downloadable {
        let state = gtk::Label::builder()
            .css_classes(["caption", "accent"])
            .visible(false)
            .build();
        row.add_suffix(&state);
        context.downloads.watch(&card, &state, String::new(), row);
    } else {
        row.set_tooltip_text(Some(&gettext(OPEN_IN_BROWSER)));
    }
    {
        let (context, card, entry) = (context.clone(), card.clone(), entry.clone());
        row.connect_activated(move |row| {
            activate(&context, row, &card, |directory| {
                context.backend.download_library_to(
                    &entry,
                    retry_at(&context, &entry, listed_at),
                    directory,
                )
            })
        });
    }
    let download = downloadable.then(|| {
        let (inner, file) = (context.clone(), entry.clone());
        download_item(context, &entry.web_url, move || {
            let at = retry_at(&inner, &file, listed_at);
            inner.backend.download_library(&file, at)
        })
    });
    let more = link_menu(row, &browser_url(&card), &card.open_url, download);
    add_section(&more, change);
    row.add_suffix(&more);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_shrinks_in_proportion_and_never_grows() {
        assert_eq!(scaled_height((360, 270), -1), 270);
        assert_eq!(scaled_height((360, 270), 360), 270);
        assert_eq!(scaled_height((360, 270), 900), 270);
        assert_eq!(scaled_height((360, 270), 256), 192);
        assert_eq!(scaled_height((360, 203), 180), 102);
    }
}
