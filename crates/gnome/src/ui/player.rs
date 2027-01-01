//! The video player: a window of its own for a video file or a clip from a message, played by
//! GTK's media support (GStreamer). Space plays and pauses, Left and Right skip, F or F11 fills
//! the screen, Escape leaves it or closes.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Once;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use super::files::{open_outside, show_in_folder};
use crate::i18n::gettext;

/// Skipped by Left and Right, as in Rusty Teams' `video_viewer.rs`.
const SKIP: Duration = Duration::from_secs(5);
/// Some damaged files are never ready, without any error.
const READY: Duration = Duration::from_secs(5);
/// The window opens in the video's shape, this large at most.
const LARGEST: (i32, i32) = (1000, 640);
const SMALLEST: (i32, i32) = (360, 240);
/// On the full screen the header bar shows while the pointer is this close to the top.
const TOP_EDGE: f64 = 60.0;

thread_local! {
    /// The open players by file: a second click brings one to the front.
    static OPEN: RefCell<Vec<(PathBuf, glib::WeakRef<adw::Window>)>> = const { RefCell::new(Vec::new()) };
}

/// Videos come from other people, and some formats can name an address to load. Conflux plays
/// files only, so GStreamer's other sources are taken out of this program. `files::is_video`
/// refuses the known cases before.
fn play_files_only() {
    static DONE: Once = Once::new();
    DONE.call_once(|| {
        use gst::prelude::*;
        if let Err(error) = gst::init() {
            log::warn!("GStreamer not started: {error}");
            return;
        }
        let registry = gst::Registry::get();
        for feature in registry.features(gst::ElementFactory::static_type()) {
            let other = feature
                .downcast_ref::<gst::ElementFactory>()
                .is_some_and(|factory| factory.uri_type() == gst::URIType::Src)
                && feature.name() != "filesrc";
            if other {
                registry.remove_feature(&feature);
            }
        }
    });
}

/// An error without its text, which can hold the file's name.
pub(super) fn reason(error: &glib::Error) -> String {
    format!("{} {}", error.domain().as_str(), error.code())
}

pub enum Source {
    /// A file in the downloads folder.
    Saved,
    /// A clip kept with the message pictures: it can be saved.
    Clip,
}

/// The window's size for a video of this size.
fn window_size(width: i32, height: i32) -> Option<(i32, i32)> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let (width, height) = (f64::from(width), f64::from(height));
    let scale = (f64::from(LARGEST.0) / width)
        .min(f64::from(LARGEST.1) / height)
        .min(1.0);
    Some((
        ((width * scale).round() as i32).max(SMALLEST.0),
        ((height * scale).round() as i32).max(SMALLEST.1),
    ))
}

fn skip(stream: &gtk::MediaStream, forward: bool) {
    if !stream.is_seekable() {
        return;
    }
    let step = SKIP.as_micros() as i64;
    let to = (stream.timestamp() + if forward { step } else { -step }).max(0);
    // 0: not known.
    let end = stream.duration();
    stream.seek(if end > 0 { to.min(end) } else { to });
}

/// Opens the player next to `widget`'s window, or shows the one that has the file open.
pub fn open(widget: &impl IsA<gtk::Widget>, path: PathBuf, title: &str, source: Source) {
    let open = OPEN.with_borrow_mut(|open| {
        open.retain(|(_, window)| window.upgrade().is_some());
        let same = open.iter().find(|(file, _)| *file == path);
        same.and_then(|(_, window)| window.upgrade())
    });
    if let Some(window) = open {
        window.present();
        return;
    }
    play_files_only();
    let parent = widget.root().and_downcast::<gtk::Window>();
    let media = gtk::MediaFile::for_filename(&path);
    let video = gtk::Video::builder()
        .media_stream(&media)
        .autoplay(true)
        .focusable(true)
        .css_classes(["video-player"])
        .build();
    let video_focus = video.clone();
    let (problem, elsewhere) = problem_page(&path);
    let stack = gtk::Stack::new();
    stack.add_named(&video, Some("video"));
    stack.add_named(&problem, Some("problem"));
    let header = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new(title, ""))
        .build();
    header.pack_start(&match source {
        Source::Saved => folder_button(&path),
        Source::Clip => save_button(&path),
    });
    let fullscreen = gtk::Button::builder()
        .icon_name("view-fullscreen-symbolic")
        .focus_on_click(false)
        .tooltip_text(gettext("Full Screen (F11)"))
        .build();
    header.pack_end(&fullscreen);
    let view = adw::ToolbarView::builder().content(&stack).build();
    view.add_top_bar(&header);
    let window = adw::Window::builder()
        .title(title)
        .default_width(LARGEST.0 * 4 / 5)
        .default_height(LARGEST.1 * 4 / 5)
        .width_request(SMALLEST.0)
        .height_request(SMALLEST.1)
        .content(&view)
        .build();
    let app = parent.as_ref().and_then(|parent| parent.application());
    window.set_application(app.as_ref());
    OPEN.with_borrow_mut(|open| open.push((path, window.downgrade())));
    // It does not keep Conflux open without its main window.
    if let Some(parent) = &parent {
        let weak = window.downgrade();
        parent.connect_destroy(move |_| {
            if let Some(window) = weak.upgrade() {
                window.close();
            }
        });
    }
    let cannot_play = {
        let (stack, button) = (stack.downgrade(), elsewhere.downgrade());
        Rc::new(move || {
            if let (Some(stack), Some(button)) = (stack.upgrade(), button.upgrade()) {
                stack.set_visible_child_name("problem");
                button.grab_focus();
            }
        })
    };

    // Here, not in `clone!`: xgettext does not read inside macros.
    let (fill, leave) = (
        gettext("Full Screen (F11)"),
        gettext("Leave Full Screen (F11)"),
    );
    let playing = gettext("Playing a video");
    let weak = window.downgrade();
    fullscreen.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            window.set_fullscreened(!window.is_fullscreen());
        }
    });
    window.connect_fullscreened_notify(glib::clone!(
        #[weak]
        view,
        #[weak]
        fullscreen,
        move |window| {
            let full = window.is_fullscreen();
            // The bar lies over the picture then, which keeps its place when it shows.
            view.set_extend_content_to_top_edge(full);
            view.set_reveal_top_bars(!full);
            fullscreen.set_icon_name(if full {
                "view-restore-symbolic"
            } else {
                "view-fullscreen-symbolic"
            });
            fullscreen.set_tooltip_text(Some(if full { &leave } else { &fill }));
        }
    ));
    let motion = gtk::EventControllerMotion::new();
    motion.connect_motion(glib::clone!(
        #[weak]
        window,
        #[weak]
        view,
        move |_, _, y| {
            if window.is_fullscreen() {
                view.set_reveal_top_bars(y < TOP_EDGE);
            }
        }
    ));
    view.add_controller(motion);
    // Without a pointer, a tap shows and hides the bar.
    let tap = gtk::GestureClick::builder().touch_only(true).build();
    tap.set_propagation_phase(gtk::PropagationPhase::Capture);
    tap.connect_released(glib::clone!(
        #[weak]
        window,
        #[weak]
        view,
        move |_, _, _, y| {
            let on_bar = view.reveals_top_bars() && y < TOP_EDGE;
            if window.is_fullscreen() && !on_bar {
                view.set_reveal_top_bars(!view.reveals_top_bars());
            }
        }
    ));
    view.add_controller(tap);
    window.add_controller(keys(&window, &media));

    let no_picture = cannot_play.clone();
    media.connect_prepared_notify(glib::clone!(
        #[weak]
        window,
        #[weak]
        header,
        #[weak]
        stack,
        move |media| {
            if !media.is_prepared() || media.error().is_some() {
                return;
            }
            // Its sound alone plays without an error when only the picture's decoder is missing.
            if !media.has_video() || media.intrinsic_width() <= 0 {
                log::warn!("video not played: no picture");
                media.pause();
                no_picture();
                return;
            }
            stack.set_visible_child_name("video");
            let size = window_size(media.intrinsic_width(), media.intrinsic_height());
            if let Some((width, height)) = size {
                window.set_default_size(width, height + header.height());
            }
        }
    ));
    {
        let cannot_play = cannot_play.clone();
        media.connect_error_notify(move |media| {
            if let Some(error) = media.error() {
                log::warn!("video not played: {}", reason(&error));
                cannot_play();
            }
        });
    }
    {
        let media = media.downgrade();
        glib::timeout_add_local_once(READY, move || {
            if media.upgrade().is_some_and(|media| !media.is_prepared()) {
                log::warn!("video not played: not ready in time");
                cannot_play();
            }
        });
    }
    // The screen stays on while it plays.
    let inhibited: Rc<Cell<u32>> = Rc::default();
    media.connect_playing_notify(glib::clone!(
        #[weak]
        window,
        #[strong]
        inhibited,
        move |media| {
            let Some(app) = window.application() else {
                return;
            };
            allow_idle(&app, &inhibited);
            if media.is_playing() {
                inhibited.set(app.inhibit(
                    Some(&window),
                    gtk::ApplicationInhibitFlags::IDLE,
                    Some(&playing),
                ));
            }
        }
    ));
    window.connect_close_request(move |window| {
        if let Some(app) = window.application() {
            allow_idle(&app, &inhibited);
        }
        media.pause();
        video.set_media_stream(None::<&gtk::MediaStream>);
        media.clear();
        glib::Propagation::Proceed
    });
    // Not on a header button, which Space would press.
    gtk::prelude::GtkWindowExt::set_focus(&window, Some(&video_focus));
    window.present();
}

fn allow_idle(app: &gtk::Application, inhibited: &Cell<u32>) {
    let cookie = inhibited.take();
    if cookie != 0 {
        app.uninhibit(cookie);
    }
}

fn keys(window: &adw::Window, media: &gtk::MediaFile) -> gtk::EventControllerKey {
    let keys = gtk::EventControllerKey::new();
    // Before the controls, whose sliders take the arrows too.
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(glib::clone!(
        #[weak]
        window,
        #[weak]
        media,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, key, _, modifiers| {
            let held = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK;
            if modifiers.intersects(held) {
                return glib::Propagation::Proceed;
            }
            let focus = gtk::prelude::GtkWindowExt::focus(&window);
            // An open dialog or the volume takes its own keys.
            let in_popover = focus
                .as_ref()
                .is_some_and(|focus| focus.ancestor(gtk::Popover::static_type()).is_some());
            if in_popover || window.visible_dialog().is_some() {
                return glib::Propagation::Proceed;
            }
            let on_button = focus
                .as_ref()
                .is_some_and(|focus| focus.is::<gtk::Button>());
            let on_slider = focus.as_ref().is_some_and(|focus| focus.is::<gtk::Range>());
            match key {
                gdk::Key::space if !on_button => media.set_playing(!media.is_playing()),
                gdk::Key::Left if !on_slider => skip(media.upcast_ref(), false),
                gdk::Key::Right if !on_slider => skip(media.upcast_ref(), true),
                gdk::Key::m | gdk::Key::M => media.set_muted(!media.is_muted()),
                gdk::Key::f | gdk::Key::F | gdk::Key::F11 => {
                    window.set_fullscreened(!window.is_fullscreen());
                }
                gdk::Key::Escape if window.is_fullscreen() => window.set_fullscreened(false),
                gdk::Key::Escape => window.close(),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        }
    ));
    keys
}

fn problem_page(path: &Path) -> (adw::StatusPage, gtk::Button) {
    let button = gtk::Button::builder()
        .label(gettext("Open in Another App"))
        .halign(gtk::Align::Center)
        .css_classes(["pill"])
        .build();
    let path = path.to_owned();
    button.connect_clicked(move |button| open_outside(button, &path));
    let page = adw::StatusPage::builder()
        .icon_name("video-x-generic-symbolic")
        .title(gettext("Could Not Play the Video"))
        .description(gettext("This computer may not support this kind of video"))
        .child(&button)
        .build();
    (page, button)
}

fn folder_button(path: &Path) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name("folder-symbolic")
        .focus_on_click(false)
        .tooltip_text(gettext("Show in folder"))
        .build();
    let path = path.to_owned();
    button.connect_clicked(move |button| show_in_folder(button, &path));
    button
}

fn save_button(path: &Path) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name("document-save-symbolic")
        .focus_on_click(false)
        .tooltip_text(gettext("Save As…"))
        .build();
    let path = path.to_owned();
    button.connect_clicked(move |button| {
        let window = button.root().and_downcast::<gtk::Window>();
        let (path, button) = (path.clone(), button.downgrade());
        glib::spawn_future_local(async move {
            let dialog = gtk::FileDialog::builder()
                .initial_name(format!("video.{}", crate::files::video_extension(&path)))
                .build();
            let target = match dialog.save_future(window.as_ref()).await {
                Ok(target) => target,
                Err(error) => {
                    let chosen_not_to = error.matches(gtk::DialogError::Dismissed)
                        || error.matches(gtk::DialogError::Cancelled);
                    if !chosen_not_to {
                        not_saved(button.upgrade().as_ref(), &error);
                    }
                    return;
                }
            };
            let (copied, _) = gio::File::for_path(&path).copy_future(
                &target,
                gio::FileCopyFlags::OVERWRITE,
                glib::Priority::DEFAULT,
            );
            if let Err(error) = copied.await {
                not_saved(button.upgrade().as_ref(), &error);
            }
        });
    });
    button
}

fn not_saved(button: Option<&gtk::Button>, error: &glib::Error) {
    log::warn!("video not saved: {}", reason(error));
    if let Some(button) = button {
        let alert = adw::AlertDialog::new(
            Some(&gettext("Could Not Save the Video")),
            Some(error.message()),
        );
        alert.add_response("close", &gettext("Close"));
        alert.present(Some(button));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_takes_the_videos_shape() {
        assert_eq!(window_size(1920, 1080), Some((1000, 563)));
        assert_eq!(window_size(1080, 1920), Some((360, 640)));
        assert_eq!(window_size(640, 360), Some((640, 360)));
        // Sound only.
        assert_eq!(window_size(0, 0), None);
    }
}
