//! Your own text on a sticker or a meme, before it goes into the message as a picture. After Rusty
//! Teams' `sticker_editor.rs` and `sticker_picture.rs`, which follow the sticker editor of Teams.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib, graphene, gsk, pango};

use super::Ctx;
use crate::attachment::Picture;
use crate::i18n::gettext;
use crate::stickers::{Area, Caption, Sticker, StickerEdit};

const PICTURE_HEIGHT: i32 = 220;
const CAPTION_LENGTH: i32 = 150;
const MEME_LINE_LENGTH: i32 = 25;
/// The fonts of Teams, and what comes close where they are missing.
const CAPTION_FONTS: [&str; 3] = ["Comic Sans MS", "Comic Neue", "Comic Relief"];
const MEME_FONTS: [&str; 4] = ["Impact", "Anton", "League Gothic", "Oswald"];
const MEME_MARGIN: u32 = 20;
const MEME_AREA_HEIGHT: u32 = 50;
const OUTLINE: f32 = 3.0;
const SMALLEST: i32 = 6;
const LARGEST: i32 = 200;

/// The finished picture, or None when it was given up.
type Done = Box<dyn Fn(Option<Picture>)>;

pub struct StickerEditor {
    pub widget: gtk::Box,
    sticker: &'static Sticker,
    caption: Caption,
    template: RefCell<Option<gdk::Texture>>,
    picture: gtk::Picture,
    stack: gtk::Stack,
    fields: Vec<gtk::Entry>,
    add: gtk::Button,
    done: Done,
}

/// The top and the bottom line of a meme.
fn meme_areas(width: u32, height: u32) -> [Area; 2] {
    let right = width.saturating_sub(MEME_MARGIN).max(MEME_MARGIN + 1);
    let area = |top: u32| Area {
        left: MEME_MARGIN,
        top,
        right,
        bottom: top + MEME_AREA_HEIGHT,
    };
    [
        area(MEME_MARGIN),
        area(height.saturating_sub(MEME_MARGIN + MEME_AREA_HEIGHT)),
    ]
}

/// The first of the fonts this computer has, as Teams asks for it; else a bold plain one.
fn font(widget: &impl IsA<gtk::Widget>, wanted: &[&str]) -> pango::FontDescription {
    let families = widget.pango_context().list_families();
    let found = wanted.iter().find(|wanted| {
        families
            .iter()
            .any(|family| family.name().eq_ignore_ascii_case(wanted))
    });
    pango::FontDescription::from_string(found.copied().unwrap_or("Sans Bold"))
}

/// Makes the text as large as it fits into `width` x `height`, broken between words only. As in
/// Teams a line counts as high as its font's size, which its letters stay below.
fn fit(layout: &pango::Layout, mut font: pango::FontDescription, width: i32, height: i32) {
    layout.set_width(width * pango::SCALE);
    layout.set_wrap(pango::WrapMode::Word);
    layout.set_alignment(pango::Alignment::Center);
    let mut fits = |size: i32| {
        font.set_absolute_size(f64::from(size * pango::SCALE));
        layout.set_font_description(Some(&font));
        let (ink, line) = layout.pixel_extents();
        let high = ink.height().max(layout.line_count() * size);
        line.width() <= width && high <= height
    };
    let (mut good, mut bad) = (SMALLEST, LARGEST + 1);
    while good + 1 < bad {
        let middle = (good + bad) / 2;
        if fits(middle) {
            good = middle;
        } else {
            bad = middle;
        }
    }
    if !fits(good) {
        layout.set_wrap(pango::WrapMode::WordChar);
    }
}

fn write(
    snapshot: &gtk::Snapshot,
    widget: &impl IsA<gtk::Widget>,
    text: &str,
    area: Area,
    caption: Caption,
) {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let (width, height) = (
        area.right.saturating_sub(area.left) as i32,
        area.bottom.saturating_sub(area.top) as i32,
    );
    if text.is_empty() || width <= 0 || height <= 0 {
        return;
    }
    let (fonts, color) = match caption {
        Caption::Region { color, .. } => (
            CAPTION_FONTS.as_slice(),
            gdk::RGBA::parse(color).unwrap_or(gdk::RGBA::BLACK),
        ),
        Caption::TopAndBottom => (MEME_FONTS.as_slice(), gdk::RGBA::WHITE),
    };
    let layout = widget.create_pango_layout(Some(&text));
    fit(&layout, font(widget, fonts), width, height);
    let (ink, _) = layout.pixel_extents();
    let above = (height - ink.height()) / 2 - ink.y();
    snapshot.save();
    snapshot.translate(&graphene::Point::new(
        area.left as f32,
        area.top as f32 + above as f32,
    ));
    if caption == Caption::TopAndBottom {
        let builder = gsk::PathBuilder::new();
        builder.add_layout(&layout);
        let letters = builder.to_path();
        let stroke = gsk::Stroke::builder(OUTLINE)
            .line_join(gsk::LineJoin::Round)
            .build();
        snapshot.append_stroke(&letters, &stroke, &gdk::RGBA::BLACK);
    }
    // Not the path filled: emoji have colors of their own.
    snapshot.append_layout(&layout, &color);
    snapshot.restore();
}

/// `template` with one text, or the two of a meme.
fn with_caption(
    widget: &impl IsA<gtk::Widget>,
    template: &gdk::Texture,
    caption: Caption,
    texts: &[String],
) -> Option<gdk::Texture> {
    let (width, height) = (template.width(), template.height());
    let bounds = graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
    let snapshot = gtk::Snapshot::new();
    snapshot.append_texture(template, &bounds);
    let areas = match caption {
        Caption::Region { area, .. } => vec![area],
        Caption::TopAndBottom => meme_areas(width as u32, height as u32).to_vec(),
    };
    for (text, area) in texts.iter().zip(areas) {
        let text = match caption {
            Caption::Region { .. } => text.clone(),
            Caption::TopAndBottom => text.to_uppercase(),
        };
        write(&snapshot, widget, &text, area, caption);
    }
    let node = snapshot.to_node()?;
    let renderer = gsk::CairoRenderer::new();
    renderer.realize(None::<&gdk::Surface>).ok()?;
    let picture = renderer.render_texture(&node, Some(&bounds));
    renderer.unrealize();
    Some(picture)
}

impl StickerEditor {
    pub fn new(
        context: &Ctx,
        sticker: &'static Sticker,
        edit: &'static StickerEdit,
        done: impl Fn(Option<Picture>) + 'static,
    ) -> Rc<Self> {
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Contain)
            .alternative_text(sticker.name)
            .build();
        let stack = gtk::Stack::builder().height_request(PICTURE_HEIGHT).build();
        stack.add_named(
            &adw::Spinner::builder()
                .width_request(32)
                .height_request(32)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .build(),
            Some("loading"),
        );
        // The picture's own size does not count.
        let frame = gtk::Overlay::new();
        frame.add_overlay(&picture);
        stack.add_named(&frame, Some("picture"));
        stack.add_named(
            &gtk::Label::builder()
                .label(gettext("Could not load the sticker"))
                .css_classes(["dimmed"])
                .build(),
            Some("failed"),
        );
        let fields: Vec<gtk::Entry> = match edit.caption {
            Caption::Region { text, .. } => {
                let field = field(&gettext("Caption"), CAPTION_LENGTH);
                field.set_text(text);
                vec![field]
            }
            Caption::TopAndBottom => vec![
                field(&gettext("Top Caption"), MEME_LINE_LENGTH),
                field(&gettext("Bottom Caption"), MEME_LINE_LENGTH),
            ],
        };
        let cancel = gtk::Button::builder()
            .label(gettext("Cancel"))
            .hexpand(true)
            .build();
        let add = gtk::Button::builder()
            .label(gettext("Add"))
            .hexpand(true)
            .sensitive(false)
            .css_classes(["suggested-action"])
            .build();
        let buttons = gtk::Box::builder()
            .spacing(6)
            .homogeneous(true)
            .vexpand(true)
            .valign(gtk::Align::End)
            .build();
        buttons.append(&cancel);
        buttons.append(&add);
        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        widget.append(&stack);
        for field in &fields {
            widget.append(field);
        }
        widget.append(&buttons);

        let editor = Rc::new(Self {
            widget,
            sticker,
            caption: edit.caption,
            template: RefCell::default(),
            picture,
            stack,
            fields,
            add,
            done: Box::new(done),
        });
        for field in &editor.fields {
            let weak = Rc::downgrade(&editor);
            field.connect_changed(move |_| {
                if let Some(editor) = weak.upgrade() {
                    editor.draw();
                }
            });
            let weak = Rc::downgrade(&editor);
            field.connect_activate(move |_| {
                if let Some(editor) = weak.upgrade() {
                    editor.finish();
                }
            });
        }
        let weak = Rc::downgrade(&editor);
        editor.add.connect_clicked(move |_| {
            if let Some(editor) = weak.upgrade() {
                editor.finish();
            }
        });
        let weak = Rc::downgrade(&editor);
        cancel.connect_clicked(move |_| {
            if let Some(editor) = weak.upgrade() {
                (editor.done)(None);
            }
        });
        // Escape goes back to the stickers: after the field, whose input method may use it, and
        // before the popover.
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(&editor);
        keys.connect_key_pressed(move |_, key, _, _| match weak.upgrade() {
            Some(editor) if key == gdk::Key::Escape => {
                (editor.done)(None);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        editor.widget.add_controller(keys);

        let template = crate::gifs::still(sticker.template_url(edit));
        let (context, weak) = (context.clone(), Rc::downgrade(&editor));
        glib::spawn_future_local(async move {
            let file = super::files::picture_file(&context, &template).await;
            let Some(editor) = weak.upgrade() else {
                return;
            };
            let texture = file.and_then(|file| gdk::Texture::from_filename(file).ok());
            if texture.is_none() {
                editor.stack.set_visible_child_name("failed");
            }
            editor.template.replace(texture);
            editor.draw();
        });
        editor
    }

    pub fn focus(&self) {
        if let Some(field) = self.fields.first() {
            // With its text selected: typing replaces it.
            field.grab_focus();
        }
    }

    fn typed(&self) -> Vec<String> {
        self.fields
            .iter()
            .map(|field| field.text().trim().to_owned())
            .collect()
    }

    fn drawn(&self, texts: &[String]) -> Option<gdk::Texture> {
        let template = self.template.borrow();
        with_caption(&self.picture, template.as_ref()?, self.caption, texts)
    }

    fn draw(&self) {
        let typed = self.typed();
        let empty = typed.iter().all(String::is_empty);
        // Without any text the picture shows what could stand there.
        let texts = match self.caption {
            Caption::Region { text, .. } if empty => vec![text.to_owned()],
            Caption::TopAndBottom if empty => {
                vec![gettext("Top Caption"), gettext("Bottom Caption")]
            }
            _ => typed,
        };
        let drawn = self.drawn(&texts);
        self.add.set_sensitive(drawn.is_some() && !empty);
        if let Some(drawn) = drawn {
            self.picture.set_paintable(Some(&drawn));
            self.stack.set_visible_child_name("picture");
        }
    }

    fn finish(&self) {
        let typed = self.typed();
        if typed.iter().all(String::is_empty) {
            return;
        }
        let Some(drawn) = self.drawn(&typed) else {
            return;
        };
        let name = format!("{}.png", self.sticker.name);
        let bytes = drawn.save_to_png_bytes().to_vec();
        if let Some(picture) = Picture::read(bytes, Some(name)) {
            (self.done)(Some(picture));
        }
    }
}

fn field(name: &str, longest: i32) -> gtk::Entry {
    let field = gtk::Entry::builder()
        .placeholder_text(name)
        .max_length(longest)
        .build();
    field.update_property(&[gtk::accessible::Property::Label(name)]);
    field
}
