//! Someone else's shared screen on the call's stage, as Rusty Teams draws it
//! (`crates/app/src/views/call_stage.rs`) and pops it out (`call_pop_out.rs`, opened by
//! `crates/app/src/call/overlay.rs`). Ctrl+scroll or a pinch zooms around the pointer, a drag
//! pans the zoomed screen, Alt+Shift+= / - / 0 zoom from the keyboard, and a chip with the zoom
//! level resets it. Pop Out moves the share into a window of its own; the stage says so and
//! offers Bring Back. Closing that window, or the share ending, brings it back.

use crate::i18n::gettext;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gdk, glib};

use super::share_view::{self, ShareView};

const DOCKED: &str = "docked";
const POPPED: &str = "popped";
/// The chips sit this far from the stage's corner.
const CHIP_MARGIN: i32 = 12;

/// A zoom from the keyboard, as Rusty Teams' `ZoomStep`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomStep {
    In,
    Out,
    Reset,
}

pub struct ShareStage {
    /// The share's place in the call window: the stage, or the note that it is popped out.
    pub slot: gtk::Stack,
    docked: adw::Bin,
    /// The shared screen with its label and zoom chip, in `docked` or in the pop-out window.
    stage: gtk::Overlay,
    /// Clips the zoomed screen and places it (`get-child-position`).
    canvas: gtk::Overlay,
    picture: gtk::Picture,
    label: gtk::Label,
    chip: gtk::Button,
    chip_content: adw::ButtonContent,
    view: Cell<ShareView>,
    /// The canvas's size at its last layout.
    size: Cell<(f64, f64)>,
    pointer: Cell<(f64, f64)>,
    /// A drag pans from where it was at the last update.
    drag_at: Cell<Option<(f64, f64)>>,
    /// The pinch's scale at its last update.
    pinch_at: Cell<f64>,
    pop_out: RefCell<Option<adw::Window>>,
    /// Told when the share pops out or comes back, for the Pop Out button.
    popped_changed: RefCell<Option<Box<dyn Fn()>>>,
}

impl ShareStage {
    pub fn new() -> Rc<ShareStage> {
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Contain)
            .build();
        let canvas = gtk::Overlay::builder()
            .child(&gtk::Box::new(gtk::Orientation::Vertical, 0))
            .overflow(gtk::Overflow::Hidden)
            .hexpand(true)
            .vexpand(true)
            .build();
        canvas.add_overlay(&picture);
        // The stage asks for the room the screen wants, whatever its zoom.
        canvas.set_measure_overlay(&picture, true);
        let label = gtk::Label::builder()
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .margin_start(CHIP_MARGIN)
            .margin_top(CHIP_MARGIN)
            // A drag that starts on the label pans the screen under it.
            .can_target(false)
            .css_classes(["osd", "screen-label"])
            .build();
        let chip_content = adw::ButtonContent::builder()
            .icon_name("system-search-symbolic")
            .build();
        let chip = gtk::Button::builder()
            .child(&chip_content)
            .tooltip_text(gettext("Reset Zoom (Alt+Shift+0)"))
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .margin_end(CHIP_MARGIN)
            .margin_top(CHIP_MARGIN)
            .visible(false)
            .css_classes(["osd", "share-zoom"])
            .build();
        let stage = gtk::Overlay::builder()
            .child(&canvas)
            .css_classes(["share-stage"])
            .build();
        stage.add_overlay(&label);
        stage.add_overlay(&chip);
        let docked = adw::Bin::builder().child(&stage).build();
        let bring_back = gtk::Button::builder()
            .label(share_view::bring_back())
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        let popped = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            // It takes the room the people leave, as the share did.
            .vexpand(true)
            .css_classes(["share-popped"])
            .build();
        popped.append(
            &gtk::Label::builder()
                .label(share_view::popped_text())
                .wrap(true)
                .justify(gtk::Justification::Center)
                .build(),
        );
        popped.append(&bring_back);
        let slot = gtk::Stack::builder()
            .visible(false)
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["shared-screen"])
            .margin_start(12)
            .margin_end(12)
            .margin_top(12)
            .build();
        slot.add_named(&docked, Some(DOCKED));
        slot.add_named(&popped, Some(POPPED));
        let this = Rc::new(ShareStage {
            slot,
            docked,
            stage,
            canvas,
            picture,
            label,
            chip,
            chip_content,
            view: Cell::default(),
            size: Cell::new((0., 0.)),
            pointer: Cell::new((0., 0.)),
            drag_at: Cell::new(None),
            pinch_at: Cell::new(1.),
            pop_out: RefCell::default(),
            popped_changed: RefCell::default(),
        });
        let weak = Rc::downgrade(&this);
        this.canvas
            .connect_get_child_position(move |canvas, child| {
                let this = weak.upgrade()?;
                Some(this.place(canvas, child))
            });
        let weak = Rc::downgrade(&this);
        this.chip.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.zoom(ZoomStep::Reset);
            }
        });
        let weak = Rc::downgrade(&this);
        bring_back.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.bring_back();
            }
        });
        this.connect_input();
        this
    }

    fn connect_input(self: &Rc<Self>) {
        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_motion(move |_, x, y| {
            if let Some(this) = weak.upgrade() {
                this.pointer.set((x, y));
            }
        });
        self.canvas.add_controller(motion);
        // Ctrl+scroll zooms; scrolling without Ctrl is left alone, as in Rusty Teams.
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let weak = Rc::downgrade(self);
        scroll.connect_scroll(move |scroll, _, dy| {
            let Some(this) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if !scroll
                .current_event_state()
                .contains(gdk::ModifierType::CONTROL_MASK)
            {
                return glib::Propagation::Proceed;
            }
            let notches = scroll.unit() == gdk::ScrollUnit::Wheel;
            let pointer = this.pointer.get();
            this.change(|view, size| {
                view.zoom_wheel(share_view::wheel_pixels(dy, notches), pointer, size)
            });
            glib::Propagation::Stop
        });
        self.canvas.add_controller(scroll);
        // A touchpad or touchscreen pinch zooms around its middle.
        let pinch = gtk::GestureZoom::new();
        let weak = Rc::downgrade(self);
        pinch.connect_begin(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.pinch_at.set(1.);
            }
        });
        let weak = Rc::downgrade(self);
        pinch.connect_scale_changed(move |pinch, scale| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let factor = scale / this.pinch_at.replace(scale);
            let center = pinch
                .bounding_box_center()
                .unwrap_or_else(|| this.pointer.get());
            this.change(|view, size| view.zoom_around(factor, center, size));
        });
        self.canvas.add_controller(pinch);
        // A drag pans the zoomed screen.
        let drag = gtk::GestureDrag::new();
        let weak = Rc::downgrade(self);
        drag.connect_drag_begin(move |_, _, _| {
            if let Some(this) = weak.upgrade() {
                this.drag_at.set(Some((0., 0.)));
                this.refresh_cursor();
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_update(move |_, x, y| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let Some(from) = this.drag_at.replace(Some((x, y))) else {
                return;
            };
            if this.view.get().is_zoomed() {
                this.change(|view, size| view.pan_by((x - from.0, y - from.1), size));
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |_, _, _| {
            if let Some(this) = weak.upgrade() {
                this.drag_at.set(None);
                this.refresh_cursor();
            }
        });
        self.canvas.add_controller(drag);
    }

    /// Where the screen goes on the canvas: the stage's size times the zoom, at the pan offset.
    /// A canvas of a new size fits the screen again, as Rusty Teams' stage does.
    fn place(self: &Rc<Self>, canvas: &gtk::Overlay, child: &gtk::Widget) -> gdk::Rectangle {
        let size = (f64::from(canvas.width()), f64::from(canvas.height()));
        if share_view::size_changed(self.size.replace(size), size) && self.view.get().is_zoomed() {
            self.view.set(ShareView::default());
            // Not while GTK lays out the stage.
            let weak = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = weak.upgrade() {
                    this.refresh_zoom();
                }
            });
        }
        let view = self.view.get();
        let (x, y) = view.offset(size);
        // GTK wants a child measured before it is placed.
        let _ = child.measure(gtk::Orientation::Horizontal, -1);
        gdk::Rectangle::new(
            x.round() as i32,
            y.round() as i32,
            (size.0 * view.zoom()).round() as i32,
            (size.1 * view.zoom()).round() as i32,
        )
    }

    fn change(&self, change: impl FnOnce(&mut ShareView, (f64, f64))) {
        let mut view = self.view.get();
        change(&mut view, self.size.get());
        if self.view.replace(view) != view {
            self.canvas.queue_allocate();
            self.refresh_zoom();
        }
    }

    /// Alt+Shift+= / - / 0, or the chip: around the middle of the screen.
    pub fn zoom(&self, step: ZoomStep) {
        if !self.slot.is_visible() {
            return;
        }
        self.change(|view, size| match step {
            ZoomStep::In => view.step_in(size),
            ZoomStep::Out => view.step_out(size),
            ZoomStep::Reset => view.reset(),
        });
        // Screen readers hear the new zoom level.
        self.stage.announce(
            &format!("{}%", self.view.get().percent()),
            gtk::AccessibleAnnouncementPriority::Medium,
        );
    }

    fn refresh_zoom(&self) {
        let view = self.view.get();
        let percent = format!("{}%", view.percent());
        self.chip_content.set_label(&percent);
        // Screen readers say what it does, with the level, not only the level its label shows.
        self.chip
            .reset_relation(gtk::AccessibleRelation::LabelledBy);
        self.chip.update_property(&[
            gtk::accessible::Property::Label(&share_view::reset_zoom()),
            gtk::accessible::Property::Description(&percent),
        ]);
        self.chip.set_visible(view.is_zoomed());
        self.refresh_cursor();
    }

    fn refresh_cursor(&self) {
        let cursor = match (self.view.get().is_zoomed(), self.drag_at.get().is_some()) {
            (false, _) => None,
            (true, false) => Some("grab"),
            (true, true) => Some("grabbing"),
        };
        self.canvas.set_cursor_from_name(cursor);
    }

    fn fit(&self) {
        self.drag_at.set(None);
        self.change(|view, _| view.reset());
    }

    /// Someone shares (or nobody does): their screen fills the stage, with what the label says.
    pub fn show(&self, label: Option<&str>) {
        match label {
            Some(label) => {
                self.label.set_label(label);
                self.slot.set_visible(true);
            }
            None => {
                // The share ended: it comes back from its window and fits again.
                self.bring_back();
                self.fit();
                self.picture.set_paintable(None::<&gdk::Paintable>);
                self.slot.set_visible(false);
            }
        }
    }

    pub fn set_paintable(&self, paintable: Option<&impl IsA<gdk::Paintable>>) {
        self.picture.set_paintable(paintable);
    }

    pub fn popped(&self) -> bool {
        self.pop_out.borrow().is_some()
    }

    pub fn connect_popped(&self, changed: impl Fn() + 'static) {
        *self.popped_changed.borrow_mut() = Some(Box::new(changed));
    }

    fn notify_popped(&self) {
        if let Some(changed) = self.popped_changed.borrow().as_ref() {
            changed();
        }
    }

    /// Opens the share in a window of its own, as large as Rusty Teams' and of the share's shape.
    pub fn pop_out(self: &Rc<Self>, app: &adw::Application, call_window: &gtk::Window) {
        if self.popped() || !self.slot.is_visible() {
            return;
        }
        self.fit();
        let picture = self
            .picture
            .paintable()
            .map(|paintable| {
                (
                    f64::from(paintable.intrinsic_width()),
                    f64::from(paintable.intrinsic_height()),
                )
            })
            .filter(|(width, height)| *width > 0. && *height > 0.);
        let screen = call_window
            .surface()
            .and_then(|surface| WidgetExt::display(call_window).monitor_at_surface(&surface))
            .map(|monitor| {
                let geometry = monitor.geometry();
                (f64::from(geometry.width()), f64::from(geometry.height()))
            });
        let (width, height) = share_view::pop_out_size(picture, screen);
        self.docked.set_child(None::<&gtk::Widget>);
        self.slot.set_visible_child_name(POPPED);
        let header = adw::HeaderBar::new();
        let header_height = header.measure(gtk::Orientation::Vertical, -1).1;
        let view = adw::ToolbarView::builder().content(&self.stage).build();
        view.add_top_bar(&header);
        let window = adw::Window::builder()
            .application(app)
            .title(share_view::pop_out_title())
            .icon_name(crate::APP_ID)
            .default_width(width.round() as i32)
            .default_height(height.round() as i32 + header_height)
            .width_request(320)
            .height_request(240)
            .content(&view)
            .build();
        if call_window.has_css_class("devel") {
            window.add_css_class("devel");
        }
        let weak: Weak<ShareStage> = Rc::downgrade(self);
        window.connect_close_request(move |_| {
            if let Some(this) = weak.upgrade() {
                this.dock();
            }
            glib::Propagation::Proceed
        });
        *self.pop_out.borrow_mut() = Some(window.clone());
        window.present();
        self.notify_popped();
    }

    /// Puts the share back on the call's stage; its window is closing.
    fn dock(&self) {
        let Some(window) = self.pop_out.borrow_mut().take() else {
            return;
        };
        if let Some(view) = window.content().and_downcast::<adw::ToolbarView>() {
            view.set_content(None::<&gtk::Widget>);
        }
        self.docked.set_child(Some(&self.stage));
        self.slot.set_visible_child_name(DOCKED);
        self.notify_popped();
    }

    /// Bring Back, the share ending, or the call ending: the pop-out window closes.
    pub fn bring_back(&self) {
        let window = self.pop_out.borrow().clone();
        self.dock();
        if let Some(window) = window {
            window.close();
        }
    }
}
