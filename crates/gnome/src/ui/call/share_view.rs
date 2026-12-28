//! Zooming into someone's shared screen, without GTK. After Rusty Teams'
//! `crates/app-call-model/src/share_view.rs`: Ctrl+wheel zooms between 1x and 4x around the
//! pointer, a drag pans the zoomed screen without leaving its edges, the keys zoom by a step
//! around the middle, and a stage that changes size fits the screen again
//! (`share_stage_size_changed` in `crates/app/src/views/call_stage.rs`). The pop-out window's
//! size is `open_pop_out` in `crates/app/src/call/overlay.rs`.

use crate::i18n::gettext;

pub const ZOOM_MIN: f64 = 1.;
pub const ZOOM_MAX: f64 = 4.;
const ZOOM_STEP: f64 = 1.25;
const WHEEL_ZOOM_PER_PIXEL: f64 = 0.0015;
/// A wheel notch scrolls Rusty Teams' stage by three lines (GPUI's `SCROLL_LINES` on Linux) of
/// 20 pixels (`LINE_HEIGHT` in `call_stage.rs`).
const WHEEL_NOTCH_PIXELS: f64 = 3. * 20.;
/// The pop-out window at most (`POP_OUT_SIZE`), and at most this share of the screen.
pub const POP_OUT_SIZE: (f64, f64) = (960., 600.);
const POP_OUT_SCREEN_SHARE: f64 = 0.9;
/// The shape a pop-out takes before the first picture of the share came.
const DEFAULT_SHAPE: (f64, f64) = (16., 9.);

pub fn pop_out_title() -> String {
    gettext("Shared Content")
}

pub fn pop_out_tooltip() -> String {
    gettext("Pop Out")
}

pub fn popped_text() -> String {
    gettext("Shared content is open in its own window")
}

pub fn bring_back() -> String {
    gettext("Bring Back")
}

pub fn reset_zoom() -> String {
    gettext("Reset Zoom")
}

/// How far the shared screen is zoomed and where it is panned to; the offset is where the
/// zoomed screen's top left corner sits on the stage (zero or less).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShareView {
    zoom: f64,
    offset: (f64, f64),
}

impl Default for ShareView {
    fn default() -> Self {
        ShareView {
            zoom: ZOOM_MIN,
            offset: (0., 0.),
        }
    }
}

fn clamp_axis(offset: f64, extent: f64, zoom: f64) -> f64 {
    offset.clamp(extent - extent * zoom, 0.)
}

impl ShareView {
    pub fn zoom(&self) -> f64 {
        self.zoom
    }

    pub fn is_zoomed(&self) -> bool {
        self.zoom > ZOOM_MIN
    }

    pub fn percent(&self) -> u32 {
        (self.zoom * 100.).round() as u32
    }

    pub fn offset(&self, stage: (f64, f64)) -> (f64, f64) {
        (
            clamp_axis(self.offset.0, stage.0, self.zoom),
            clamp_axis(self.offset.1, stage.1, self.zoom),
        )
    }

    pub fn reset(&mut self) {
        *self = ShareView::default();
    }

    /// Zooms by `factor`, keeping the point under the pointer where it is.
    pub fn zoom_around(&mut self, factor: f64, pointer: (f64, f64), stage: (f64, f64)) {
        let target = (self.zoom * factor).clamp(ZOOM_MIN, ZOOM_MAX);
        if target <= ZOOM_MIN {
            self.reset();
            return;
        }
        let (offset_x, offset_y) = self.offset(stage);
        let ratio = target / self.zoom;
        self.zoom = target;
        self.offset = (
            pointer.0 - (pointer.0 - offset_x) * ratio,
            pointer.1 - (pointer.1 - offset_y) * ratio,
        );
        self.offset = self.offset(stage);
    }

    /// Scrolling up (a positive amount) zooms in.
    pub fn zoom_wheel(&mut self, scroll_pixels: f64, pointer: (f64, f64), stage: (f64, f64)) {
        self.zoom_around((scroll_pixels * WHEEL_ZOOM_PER_PIXEL).exp(), pointer, stage);
    }

    pub fn step_in(&mut self, stage: (f64, f64)) {
        self.zoom_around(ZOOM_STEP, (stage.0 / 2., stage.1 / 2.), stage);
    }

    pub fn step_out(&mut self, stage: (f64, f64)) {
        self.zoom_around(1. / ZOOM_STEP, (stage.0 / 2., stage.1 / 2.), stage);
    }

    /// Moves the zoomed screen with the pointer; a screen that fits does not move.
    pub fn pan_by(&mut self, delta: (f64, f64), stage: (f64, f64)) {
        if !self.is_zoomed() {
            return;
        }
        let (offset_x, offset_y) = self.offset(stage);
        self.offset = (offset_x + delta.0, offset_y + delta.1);
        self.offset = self.offset(stage);
    }
}

/// GTK's vertical scroll as Rusty Teams' wheel pixels: GTK counts notches (or touchpad pixels)
/// downwards, Rusty Teams pixels upwards.
pub fn wheel_pixels(dy: f64, notches: bool) -> f64 {
    if notches {
        -dy * WHEEL_NOTCH_PIXELS
    } else {
        -dy
    }
}

/// The stage got a new size (more than a pixel's rounding): the screen fits it again.
pub fn size_changed(previous: (f64, f64), current: (f64, f64)) -> bool {
    (previous.0 - current.0).abs() > 1. || (previous.1 - current.1).abs() > 1.
}

/// The largest size of `picture`'s shape that fits into `container`.
pub fn contain_size(container: (f64, f64), picture: (f64, f64)) -> (f64, f64) {
    if picture.0 <= 0. || picture.1 <= 0. {
        return (0., 0.);
    }
    let scale = (container.0 / picture.0)
        .min(container.1 / picture.1)
        .max(0.);
    (picture.0 * scale, picture.1 * scale)
}

/// The pop-out window's content: the share's shape (16:9 before its first picture) in 960x600,
/// and in 90 % of the screen when that is known.
pub fn pop_out_size(picture: Option<(f64, f64)>, screen: Option<(f64, f64)>) -> (f64, f64) {
    let limit = screen.map_or(POP_OUT_SIZE, |(width, height)| {
        (
            POP_OUT_SIZE.0.min(width * POP_OUT_SCREEN_SHARE),
            POP_OUT_SIZE.1.min(height * POP_OUT_SCREEN_SHARE),
        )
    });
    let shape = picture
        .filter(|(width, height)| *width > 0. && *height > 0.)
        .unwrap_or(DEFAULT_SHAPE);
    contain_size(limit, shape)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAGE: (f64, f64) = (800., 450.);

    #[test]
    fn zooming_keeps_the_point_under_the_pointer_still() {
        let mut view = ShareView::default();
        let pointer = (600., 100.);
        view.zoom_around(2., pointer, STAGE);
        let (offset_x, offset_y) = view.offset(STAGE);
        let content = (
            (pointer.0 - offset_x) / view.zoom(),
            (pointer.1 - offset_y) / view.zoom(),
        );
        assert!((content.0 - 600.).abs() < 0.01 && (content.1 - 100.).abs() < 0.01);
    }

    #[test]
    fn zoom_stays_between_one_and_four_times() {
        let mut view = ShareView::default();
        view.zoom_around(100., (400., 225.), STAGE);
        assert_eq!(view.zoom(), ZOOM_MAX);
        assert_eq!(view.percent(), 400);
        view.zoom_around(0.0001, (400., 225.), STAGE);
        assert!(!view.is_zoomed());
        assert_eq!(view.offset(STAGE), (0., 0.));
    }

    #[test]
    fn panning_never_leaves_the_content() {
        let mut view = ShareView::default();
        view.pan_by((50., 50.), STAGE);
        assert_eq!(view.offset(STAGE), (0., 0.));
        view.zoom_around(2., (0., 0.), STAGE);
        view.pan_by((-5000., -5000.), STAGE);
        assert_eq!(view.offset(STAGE), (-800., -450.));
        view.pan_by((5000., 5000.), STAGE);
        assert_eq!(view.offset(STAGE), (0., 0.));
    }

    #[test]
    fn a_smaller_stage_keeps_the_offset_inside_it() {
        let mut view = ShareView::default();
        view.zoom_around(2., (800., 450.), STAGE);
        assert_eq!(view.offset(STAGE), (-800., -450.));
        assert_eq!(view.offset((400., 200.)), (-400., -200.));
    }

    #[test]
    fn keyboard_steps_zoom_around_the_center_and_zero_resets() {
        let mut view = ShareView::default();
        view.step_in(STAGE);
        view.step_in(STAGE);
        assert_eq!(view.percent(), 156);
        let (offset_x, offset_y) = view.offset(STAGE);
        assert!((offset_x - (400. - 400. * view.zoom())).abs() < 0.01);
        assert!((offset_y - (225. - 225. * view.zoom())).abs() < 0.01);
        view.step_out(STAGE);
        assert_eq!(view.percent(), 125);
        view.reset();
        assert_eq!(view.percent(), 100);
        view.step_out(STAGE);
        assert!(!view.is_zoomed());
    }

    #[test]
    fn wheel_up_zooms_in_and_down_zooms_out() {
        let mut view = ShareView::default();
        view.zoom_wheel(120., (400., 225.), STAGE);
        assert!(view.zoom() > 1.);
        let zoomed = view.zoom();
        view.zoom_wheel(-60., (400., 225.), STAGE);
        assert!(view.zoom() < zoomed);
    }

    #[test]
    fn a_wheel_notch_up_is_sixty_pixels_and_touchpads_scroll_by_pixels() {
        assert_eq!(wheel_pixels(-1., true), 60.);
        assert_eq!(wheel_pixels(2., true), -120.);
        assert_eq!(wheel_pixels(-12.5, false), 12.5);
        let mut view = ShareView::default();
        view.zoom_wheel(wheel_pixels(-1., true), (400., 225.), STAGE);
        assert_eq!(view.percent(), 109);
    }

    #[test]
    fn resize_detection_ignores_rounding() {
        assert!(!size_changed((800., 600.), (800.5, 600.5)));
        assert!(size_changed((800., 600.), (1200., 900.)));
        assert!(size_changed((0., 0.), (800., 600.)));
    }

    #[test]
    fn pop_out_takes_the_shape_of_the_share() {
        assert_eq!(pop_out_size(Some((1920., 1080.)), None), (960., 540.));
        assert_eq!(pop_out_size(Some((1080., 1920.)), None), (337.5, 600.));
        assert_eq!(pop_out_size(None, None), (960., 540.));
        assert_eq!(pop_out_size(Some((0., 0.)), None), (960., 540.));
        let (width, height) = pop_out_size(Some((1280., 720.)), Some((800., 600.)));
        assert!((width - 720.).abs() < 0.01 && (height - 405.).abs() < 0.01);
    }
}
