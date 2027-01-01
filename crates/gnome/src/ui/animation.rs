//! Moving pictures (GIF, animated WebP): GTK shows their first frame only.
//!
//! Frames are decoded as they are needed, a few ahead, on a thread of their own, so a long GIF does
//! not fill the memory. Out of sight, in a window you do not see, or with GNOME's animations turned
//! off, a picture stands still and its thread ends.

use std::cell::{Cell, RefCell};
use std::io::{Cursor, Read};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, gio, glib, graphene};
use image::codecs::{gif::GifDecoder, webp::WebPDecoder};
use image::metadata::LoopCount;
use image::{AnimationDecoder, ImageDecoder, RgbaImage};

/// Decoded ahead of the one shown.
const AHEAD: usize = 2;
/// What was scrolled or changed is in its place after this.
const SETTLE: Duration = Duration::from_millis(60);
/// The next frame is not ready yet.
const WAIT: Duration = Duration::from_millis(15);
/// Browsers show frames that ask for less than 20 ms for 100 ms.
const SHORTEST: Duration = Duration::from_millis(20);
const INSTEAD: Duration = Duration::from_millis(100);
/// A larger picture stays still rather than being decoded into gigabytes.
const PIXELS_MAX: u64 = 2048 * 2048;

struct Frame {
    pixels: RgbaImage,
    delay: Duration,
}

struct Player {
    picture: glib::WeakRef<gtk::Picture>,
    path: PathBuf,
    /// The widest a frame has to be.
    width: u32,
    frames: RefCell<Option<Receiver<Frame>>>,
    timer: RefCell<Option<glib::SourceId>>,
    /// What tells that it may have come into sight, while the picture is on the page.
    signals: RefCell<Vec<(glib::Object, glib::SignalHandlerId)>>,
    /// A frame was shown. The first one is shown even if nothing may move: GTK cannot read every
    /// WebP picture itself.
    shown: Cell<bool>,
    /// It played to its end, has one frame only, or is not readable.
    ended: Cell<bool>,
}

/// Lets the picture move if its file does. `width`: how wide it is shown at most.
pub fn play(picture: &gtk::Picture, path: PathBuf, width: i32) {
    let picture = picture.downgrade();
    glib::spawn_future_local(async move {
        let file = path.clone();
        let moves = gio::spawn_blocking(move || can_move(&file)).await;
        let Some(shown) = picture.upgrade().filter(|_| moves.unwrap_or(false)) else {
            return;
        };
        let player = Rc::new(Player {
            picture,
            path,
            width: (width.max(1) * shown.scale_factor().max(1)) as u32,
            frames: RefCell::default(),
            timer: RefCell::default(),
            signals: RefCell::default(),
            shown: Cell::default(),
            ended: Cell::default(),
        });
        let mapped = player.clone();
        shown.connect_map(move |picture| mapped.watch(picture));
        let unmapped = player.clone();
        shown.connect_unmap(move |_| unmapped.leave());
        if shown.is_mapped() {
            player.watch(&shown);
        }
    });
}

impl Player {
    /// Looks again whenever it may have come into sight, rather than every so often.
    fn watch(self: &Rc<Self>, picture: &gtk::Picture) {
        self.leave();
        if self.ended.get() {
            return;
        }
        let mut signals = Vec::new();
        let settings = picture.settings();
        let id = settings.connect_gtk_enable_animations_notify(self.waker());
        signals.push((settings.upcast(), id));
        if let Some(window) = picture.root().and_downcast::<gtk::Window>() {
            let id = window.connect_suspended_notify(self.waker());
            signals.push((window.upcast(), id));
        }
        if let Some(view) = view_of(picture) {
            let scrolled = view.vadjustment();
            let id = scrolled.connect_value_changed(self.waker());
            signals.push((scrolled.clone().upcast(), id));
            let id = scrolled.connect_changed(self.waker());
            signals.push((scrolled.upcast(), id));
        }
        self.signals.replace(signals);
        self.again(SETTLE);
    }

    fn waker<T>(self: &Rc<Self>) -> impl Fn(&T) + 'static {
        let weak = Rc::downgrade(self);
        move |_| {
            if let Some(player) = weak.upgrade()
                && player.timer.borrow().is_none()
            {
                player.again(SETTLE);
            }
        }
    }

    /// Off the page: nothing is left running.
    fn leave(&self) {
        self.stop();
        for (object, id) in self.signals.take() {
            object.disconnect(id);
        }
    }

    fn stop(&self) {
        // The thread ends when nobody takes its frames.
        self.frames.take();
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
    }

    fn step(self: &Rc<Self>) {
        let Some(picture) = self.picture.upgrade() else {
            return self.stop();
        };
        let still = !picture.settings().is_gtk_enable_animations();
        if self.ended.get() || (still && self.shown.get()) || !in_sight(&picture) {
            return self.stop();
        }
        let next = {
            let mut frames = self.frames.borrow_mut();
            let frames = frames.get_or_insert_with(|| decoder(self.path.clone(), self.width));
            frames.try_recv()
        };
        match next {
            Ok(frame) => {
                let delay = frame.delay;
                picture.set_paintable(Some(&texture(frame.pixels)));
                self.shown.set(true);
                self.again(delay);
            }
            Err(TryRecvError::Empty) => self.again(WAIT),
            Err(TryRecvError::Disconnected) => {
                self.ended.set(true);
                self.stop();
            }
        }
    }

    fn again(self: &Rc<Self>, after: Duration) {
        let weak: Weak<Self> = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(after, move || {
            if let Some(player) = weak.upgrade() {
                // It is gone once it ran.
                player.timer.take();
                player.step();
            }
        });
        if let Some(old) = self.timer.replace(Some(timer)) {
            old.remove();
        }
    }
}

fn view_of(picture: &gtk::Picture) -> Option<gtk::ScrolledWindow> {
    picture
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast()
}

/// Whether it can be seen: on a window in view, and scrolled into view.
fn in_sight(picture: &gtk::Picture) -> bool {
    let window = picture.root().and_downcast::<gtk::Window>();
    if !picture.is_mapped() || window.is_some_and(|window| window.is_suspended()) {
        return false;
    }
    let Some(view) = view_of(picture) else {
        return true;
    };
    let seen = graphene::Rect::new(0.0, 0.0, view.width() as f32, view.height() as f32);
    picture
        .compute_bounds(&view)
        .is_some_and(|bounds| bounds.intersection(&seen).is_some())
}

fn texture(pixels: RgbaImage) -> gdk::MemoryTexture {
    let (width, height) = pixels.dimensions();
    gdk::MemoryTexture::new(
        width as i32,
        height as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(pixels.into_raw()),
        width as usize * 4,
    )
}

fn is_gif(start: &[u8]) -> bool {
    start.starts_with(b"GIF8")
}

fn is_webp(start: &[u8]) -> bool {
    start.starts_with(b"RIFF") && start.get(8..12) == Some(b"WEBP")
}

fn can_move(path: &Path) -> bool {
    let mut start = [0; 12];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok_and(|()| is_gif(&start) || is_webp(&start))
}

fn decoder(path: PathBuf, width: u32) -> Receiver<Frame> {
    let (sender, receiver) = sync_channel(AHEAD);
    // Without a thread the sender is gone at once, and the picture stands still.
    let _ = std::thread::Builder::new()
        .name("animation".to_owned())
        .spawn(move || {
            if let Ok(bytes) = std::fs::read(&path) {
                decode(&bytes, width, &sender);
            }
        });
    receiver
}

/// Sends the frames as often as the file says, mostly over and over, until nobody takes them. A
/// single one goes out once.
fn decode(bytes: &[u8], width: u32, sender: &SyncSender<Frame>) {
    let mut rounds = 0;
    loop {
        let Some((frames, repeat)) = frames(bytes) else {
            return;
        };
        let mut count = 0;
        for frame in frames {
            let Ok(frame) = frame else {
                break;
            };
            count += 1;
            let delay = match Duration::from(frame.delay()) {
                delay if delay < SHORTEST => INSTEAD,
                delay => delay,
            };
            let pixels = fitted(frame.into_buffer(), width);
            if sender.send(Frame { pixels, delay }).is_err() {
                return;
            }
        }
        rounds += 1;
        let over = matches!(repeat, LoopCount::Finite(times) if rounds >= times.get());
        if count < 2 || over {
            return;
        }
    }
}

/// Whether the GIF has the extension with its loop count.
fn says_how_often(bytes: &[u8]) -> bool {
    bytes
        .windows(11)
        .any(|part| part == b"NETSCAPE2.0" || part == b"ANIMEXTS1.0")
}

fn frames(bytes: &[u8]) -> Option<(image::Frames<'_>, LoopCount)> {
    let fits = |(width, height): (u32, u32)| u64::from(width) * u64::from(height) <= PIXELS_MAX;
    if is_gif(bytes) {
        let decoder = GifDecoder::new(Cursor::new(bytes)).ok()?;
        // The decoder calls one that says nothing endless; a browser plays it once.
        let repeat = if says_how_often(bytes) {
            decoder.loop_count()
        } else {
            LoopCount::Finite(NonZeroU32::MIN)
        };
        fits(decoder.dimensions()).then(|| (decoder.into_frames(), repeat))
    } else {
        let decoder = WebPDecoder::new(Cursor::new(bytes)).ok()?;
        let repeat = decoder.loop_count();
        let moves = decoder.has_animation() && fits(decoder.dimensions());
        moves.then(|| (decoder.into_frames(), repeat))
    }
}

/// Much larger than it is shown, a frame is made smaller here rather than each time it is drawn.
fn fitted(pixels: RgbaImage, width: u32) -> RgbaImage {
    let (real, height) = pixels.dimensions();
    if real <= width.saturating_mul(3) / 2 {
        return pixels;
    }
    let height = (u64::from(height) * u64::from(width) / u64::from(real)).max(1) as u32;
    image::imageops::thumbnail(&pixels, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Delay, Rgba};

    fn gif(shades: &[u8], delay_ms: u32) -> Vec<u8> {
        repeating(shades, delay_ms, Some(Repeat::Infinite))
    }

    fn repeating(shades: &[u8], delay_ms: u32, repeat: Option<Repeat>) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            if let Some(repeat) = repeat {
                encoder.set_repeat(repeat).unwrap();
            }
            for shade in shades {
                let pixels = RgbaImage::from_pixel(40, 20, Rgba([*shade, 0, 0, 255]));
                let delay = Delay::from_numer_denom_ms(delay_ms, 1);
                encoder
                    .encode_frame(image::Frame::from_parts(pixels, 0, 0, delay))
                    .unwrap();
            }
        }
        bytes
    }

    fn sent(bytes: Vec<u8>, width: u32, count: usize) -> Vec<(u32, u128)> {
        let (sender, receiver) = sync_channel(AHEAD);
        let thread = std::thread::spawn(move || decode(&bytes, width, &sender));
        let frames = receiver
            .iter()
            .take(count)
            .map(|frame| (frame.pixels.width(), frame.delay.as_millis()))
            .collect();
        drop(receiver);
        // It ends when nobody takes its frames.
        thread.join().unwrap();
        frames
    }

    #[test]
    fn a_gif_goes_round_and_a_still_one_ends() {
        assert_eq!(sent(gif(&[0, 120, 240], 50), 40, 7), [(40, 50); 7]);
        assert_eq!(sent(gif(&[0], 50), 40, 7).len(), 1);
        assert!(sent(b"GIF89a, but cut off".to_vec(), 40, 7).is_empty());
        assert!(sent(b"RIFF\0\0\0\0WEBP".to_vec(), 40, 7).is_empty());
    }

    #[test]
    fn a_gif_plays_as_often_as_it_says() {
        let once = repeating(&[0, 120, 240], 50, None);
        assert_eq!(sent(once, 40, 20).len(), 3);
        let twice = repeating(&[0, 120, 240], 50, Some(Repeat::Finite(2)));
        assert_eq!(sent(twice, 40, 20).len(), 6);
    }

    #[test]
    fn frames_are_no_faster_than_in_a_browser_and_no_larger_than_needed() {
        assert_eq!(sent(gif(&[0, 240], 0), 40, 2), [(40, 100); 2]);
        assert_eq!(sent(gif(&[0, 240], 30), 10, 2), [(10, 30); 2]);
    }
}
