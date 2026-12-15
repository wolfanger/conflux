//! Message box at the bottom of a conversation. Enter sends, Shift+Enter starts a new line.
//! Text is sent as Markdown, which the backend turns into the Teams HTML body.
//!
//! Above the box: the message you reply to (with Escape to cancel), or "Editing message" while
//! you change one of yours, and the files you attach. Files come from Attach, or are dropped on
//! the conversation.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

/// What Send hands over.
#[derive(Debug, Clone, Default)]
pub struct Outgoing {
    pub markdown: String,
    /// The message replied to: a channel post's thread, or the quoted chat message.
    pub reply_to: Option<String>,
    /// Your message that this text replaces.
    pub edit: Option<String>,
    pub files: Vec<PathBuf>,
}

/// What the composer is doing besides a new message.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    New,
    Reply {
        id: String,
    },
    /// The text that was in the box before is put back when the edit ends.
    Edit {
        id: String,
        before: String,
    },
}

/// Returns whether it took the message: only then is the box cleared.
type SendHandler = Box<dyn Fn(Outgoing) -> bool>;
type TypingHandler = Box<dyn Fn()>;

pub struct Composer {
    pub widget: gtk::Box,
    view: gtk::TextView,
    placeholder: gtk::Label,
    context_bar: gtk::Revealer,
    context_title: gtk::Label,
    context_detail: gtk::Label,
    files_box: gtk::FlowBox,
    attach_button: gtk::Button,
    send_button: gtk::Button,
    mode: RefCell<Mode>,
    files: RefCell<Vec<PathBuf>>,
    /// Text set by the program, not typed: no typing signal.
    quiet: Cell<bool>,
    on_send: RefCell<Option<SendHandler>>,
    on_typing: RefCell<Option<TypingHandler>>,
}

impl Composer {
    pub fn new() -> Rc<Composer> {
        let view = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(9)
            .bottom_margin(9)
            .left_margin(12)
            .right_margin(12)
            .css_classes(["composer-text"])
            .build();
        view.update_property(&[gtk::accessible::Property::Label("Message")]);
        let placeholder = gtk::Label::builder()
            .label("Type a message")
            .xalign(0.0)
            .valign(gtk::Align::Start)
            .margin_top(9)
            .margin_start(14)
            .can_target(false)
            .css_classes(["dim-label"])
            .build();
        // External: a vertical scrollbar's minimum height would make the empty box two lines tall.
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::External)
            .propagate_natural_height(true)
            .max_content_height(180)
            .hexpand(true)
            .child(&view)
            .build();
        let field = gtk::Overlay::builder()
            .child(&scroller)
            .css_classes(["composer-field"])
            .hexpand(true)
            .build();
        field.add_overlay(&placeholder);
        let attach_button = gtk::Button::builder()
            .icon_name("mail-attachment-symbolic")
            .tooltip_text("Attach")
            .valign(gtk::Align::End)
            .css_classes(["circular", "flat"])
            .build();
        let send_button = gtk::Button::builder()
            .icon_name(format!("{}-send-symbolic", crate::APP_ID))
            .tooltip_text("Send")
            .valign(gtk::Align::End)
            .sensitive(false)
            .css_classes(["circular", "suggested-action"])
            .build();
        let emoji_chooser = gtk::EmojiChooser::new();
        let emoji_button = gtk::MenuButton::builder()
            .icon_name("face-smile-symbolic")
            .tooltip_text("Emoji")
            .valign(gtk::Align::End)
            .direction(gtk::ArrowType::Up)
            .popover(&emoji_chooser)
            .css_classes(["circular", "flat"])
            .build();
        let input = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        input.append(&attach_button);
        input.append(&emoji_button);
        input.append(&field);
        input.append(&send_button);

        let context_title = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption-heading"])
            .build();
        let context_detail = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption", "dim-label"])
            .build();
        let context_text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        context_text.append(&context_title);
        context_text.append(&context_detail);
        let cancel = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Cancel")
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build();
        let context_row = gtk::Box::builder()
            .spacing(6)
            .margin_bottom(6)
            .css_classes(["composer-context"])
            .build();
        context_row.append(&context_text);
        context_row.append(&cancel);
        let context_bar = gtk::Revealer::builder()
            .child(&context_row)
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .build();
        let files_box = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(4)
            .column_spacing(6)
            .row_spacing(6)
            .margin_bottom(6)
            .visible(false)
            .build();

        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .margin_top(6)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        widget.append(&context_bar);
        widget.append(&files_box);
        widget.append(&input);
        let clamp = adw::Clamp::builder()
            .maximum_size(960)
            .child(&widget)
            .build();
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        outer.append(&clamp);

        let composer = Rc::new(Composer {
            widget: outer,
            view,
            placeholder,
            context_bar,
            context_title,
            context_detail,
            files_box,
            attach_button,
            send_button,
            mode: RefCell::new(Mode::New),
            files: RefCell::default(),
            quiet: Cell::new(false),
            on_send: RefCell::default(),
            on_typing: RefCell::default(),
        });

        let weak = Rc::downgrade(&composer);
        composer.view.buffer().connect_changed(move |buffer| {
            if let Some(composer) = weak.upgrade() {
                composer.placeholder.set_visible(buffer.char_count() == 0);
                composer.update_send();
                let editing = matches!(*composer.mode.borrow(), Mode::Edit { .. });
                if !composer.quiet.get()
                    && !editing
                    && buffer.char_count() > 0
                    && let Some(typing) = composer.on_typing.borrow().as_ref()
                {
                    typing();
                }
            }
        });
        let weak = Rc::downgrade(&composer);
        composer.send_button.connect_clicked(move |_| {
            if let Some(composer) = weak.upgrade() {
                composer.submit();
            }
        });
        let weak = Rc::downgrade(&composer);
        emoji_chooser.connect_emoji_picked(move |_, emoji| {
            if let Some(composer) = weak.upgrade() {
                composer.view.buffer().insert_at_cursor(emoji);
                composer.view.grab_focus();
            }
        });
        let weak = Rc::downgrade(&composer);
        composer.attach_button.connect_clicked(move |button| {
            if let Some(composer) = weak.upgrade() {
                composer.choose_files(button);
            }
        });
        let weak = Rc::downgrade(&composer);
        cancel.connect_clicked(move |_| {
            if let Some(composer) = weak.upgrade() {
                composer.cancel();
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&composer);
        keys.connect_key_pressed(move |_, key, _, state| {
            let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter);
            let newline = state.intersects(
                gdk::ModifierType::SHIFT_MASK
                    | gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::ALT_MASK,
            );
            if enter && !newline {
                if let Some(composer) = weak.upgrade() {
                    composer.submit();
                }
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Escape
                && let Some(composer) = weak.upgrade()
                && *composer.mode.borrow() != Mode::New
            {
                composer.cancel();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        composer.view.add_controller(keys);
        composer
    }

    pub fn connect_send(&self, handler: impl Fn(Outgoing) -> bool + 'static) {
        *self.on_send.borrow_mut() = Some(Box::new(handler));
    }

    /// Called as you type a new message (not while editing).
    pub fn connect_typing(&self, handler: impl Fn() + 'static) {
        *self.on_typing.borrow_mut() = Some(Box::new(handler));
    }

    fn update_send(&self) {
        let has_text = !self.text().trim().is_empty();
        let ready = match *self.mode.borrow() {
            // An edit may not empty the message: Delete is for that.
            Mode::Edit { .. } => has_text,
            _ => has_text || !self.files.borrow().is_empty(),
        };
        self.send_button.set_sensitive(ready);
    }

    fn submit(&self) {
        if !self.send_button.is_sensitive() {
            return;
        }
        let mode = self.mode.borrow().clone();
        let editing = matches!(mode, Mode::Edit { .. });
        let outgoing = Outgoing {
            markdown: self.text().trim_end().to_owned(),
            reply_to: match &mode {
                Mode::Reply { id } => Some(id.clone()),
                _ => None,
            },
            edit: match &mode {
                Mode::Edit { id, .. } => Some(id.clone()),
                _ => None,
            },
            // Files attached before an edit wait for the next message.
            files: if editing {
                Vec::new()
            } else {
                self.files.borrow().clone()
            },
        };
        let taken = self
            .on_send
            .borrow()
            .as_ref()
            .is_some_and(|handler| handler(outgoing));
        if !taken {
            return;
        }
        if !editing {
            self.files.borrow_mut().clear();
        }
        let after = match mode {
            Mode::Edit { before, .. } => before,
            _ => String::new(),
        };
        self.set_mode(Mode::New);
        self.set_text(&after);
        self.draw_files();
    }

    /// Ends a reply or an edit; an edit puts back what was in the box before.
    fn cancel(&self) {
        let mode = self.mode.replace(Mode::New);
        if let Mode::Edit { before, .. } = mode {
            self.set_text(&before);
        }
        self.set_mode(Mode::New);
    }

    fn set_mode(&self, mode: Mode) {
        let editing = matches!(mode, Mode::Edit { .. });
        self.context_bar.set_reveal_child(mode != Mode::New);
        self.attach_button.set_sensitive(!editing);
        self.files_box
            .set_visible(!editing && !self.files.borrow().is_empty());
        *self.mode.borrow_mut() = mode;
        self.update_send();
    }

    pub fn text(&self) -> String {
        let buffer = self.view.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    /// What to keep as the conversation's draft: while editing, what was in the box before.
    pub fn draft_text(&self) -> String {
        match &*self.mode.borrow() {
            Mode::Edit { before, .. } => before.clone(),
            _ => self.text(),
        }
    }

    /// The message a reply answers (a channel post's thread root), if replying.
    pub fn reply_to(&self) -> Option<String> {
        match &*self.mode.borrow() {
            Mode::Reply { id } => Some(id.clone()),
            _ => None,
        }
    }

    pub fn set_text(&self, text: &str) {
        self.quiet.set(true);
        self.view.buffer().set_text(text);
        self.quiet.set(false);
    }

    pub fn set_placeholder(&self, text: &str) {
        self.placeholder.set_label(text);
        self.view
            .update_property(&[gtk::accessible::Property::Label(text)]);
    }

    /// Back to a new message: no reply, no edit, no files. For another conversation.
    pub fn reset(&self) {
        if let Mode::Edit { before, .. } = self.mode.replace(Mode::New) {
            self.set_text(&before);
        }
        self.files.borrow_mut().clear();
        self.draw_files();
        self.set_mode(Mode::New);
    }

    /// The next send answers this message: `(id, author, its text)`.
    pub fn set_reply(&self, id: String, author: &str, preview: &str) {
        if let Mode::Edit { before, .. } = self.mode.replace(Mode::New) {
            self.set_text(&before);
        }
        self.context_title
            .set_label(&format!("Replying to {author}"));
        self.context_detail
            .set_label(&crate::format::one_line(preview));
        self.context_detail.set_visible(!preview.trim().is_empty());
        self.set_mode(Mode::Reply { id });
        self.focus();
    }

    /// Puts your message in the box to change it; Send saves.
    pub fn edit(&self, id: String, text: &str) {
        let before = match self.mode.replace(Mode::New) {
            Mode::Edit { before, .. } => before,
            _ => self.text(),
        };
        self.context_title.set_label("Editing message");
        self.context_detail.set_label("Enter saves, Escape cancels");
        self.context_detail.set_visible(true);
        self.set_mode(Mode::Edit { id, before });
        self.set_text(text);
        self.focus();
        let buffer = self.view.buffer();
        buffer.place_cursor(&buffer.end_iter());
    }

    /// The files attached and not sent yet.
    pub fn attached(&self) -> Vec<PathBuf> {
        self.files.borrow().clone()
    }

    pub fn add_files(&self, paths: impl IntoIterator<Item = PathBuf>) {
        if matches!(*self.mode.borrow(), Mode::Edit { .. }) {
            return;
        }
        {
            let mut files = self.files.borrow_mut();
            for path in paths {
                if path.is_file() && !files.contains(&path) {
                    files.push(path);
                }
            }
        }
        self.draw_files();
        self.update_send();
        self.focus();
    }

    fn draw_files(&self) {
        while let Some(child) = self.files_box.first_child() {
            self.files_box.remove(&child);
        }
        let files = self.files.borrow().clone();
        for (index, path) in files.iter().enumerate() {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let size = std::fs::metadata(path)
                .map(|meta| glib::format_size(meta.len()).to_string())
                .unwrap_or_default();
            let chip = gtk::Box::builder()
                .spacing(6)
                .css_classes(["card", "attachment-chip"])
                .build();
            chip.append(&gtk::Image::from_gicon(&file_icon(path)));
            let text = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .build();
            text.append(
                &gtk::Label::builder()
                    .label(&name)
                    .xalign(0.0)
                    .max_width_chars(24)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .css_classes(["caption-heading"])
                    .build(),
            );
            text.append(
                &gtk::Label::builder()
                    .label(&size)
                    .xalign(0.0)
                    .css_classes(["caption", "dim-label"])
                    .build(),
            );
            chip.append(&text);
            let remove = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text(format!("Remove {name}"))
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .build();
            // The chip's position is the file's; the composer redraws after a removal.
            remove.set_action_name(Some("composer.remove-file"));
            remove.set_action_target_value(Some(&(index as u32).to_variant()));
            chip.append(&remove);
            self.files_box.append(&chip);
        }
        let editing = matches!(*self.mode.borrow(), Mode::Edit { .. });
        self.files_box.set_visible(!editing && !files.is_empty());
    }

    fn remove_file(&self, index: usize) {
        {
            let mut files = self.files.borrow_mut();
            if index < files.len() {
                files.remove(index);
            }
        }
        self.draw_files();
        self.update_send();
    }

    /// The remove buttons of the file chips go through this action.
    pub fn install_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let remove = gio::SimpleAction::new("remove-file", Some(glib::VariantTy::UINT32));
        let weak = Rc::downgrade(self);
        remove.connect_activate(move |_, parameter| {
            if let (Some(composer), Some(index)) = (
                weak.upgrade(),
                parameter.and_then(|value| value.get::<u32>()),
            ) {
                composer.remove_file(index as usize);
            }
        });
        group.add_action(&remove);
        self.widget.insert_action_group("composer", Some(&group));
    }

    fn choose_files(self: &Rc<Self>, button: &gtk::Button) {
        let dialog = gtk::FileDialog::builder()
            .title("Attach")
            .modal(true)
            .build();
        let window = button.root().and_downcast::<gtk::Window>();
        let weak = Rc::downgrade(self);
        dialog.open_multiple(window.as_ref(), gio::Cancellable::NONE, move |result| {
            let (Some(composer), Ok(list)) = (weak.upgrade(), result) else {
                return;
            };
            let paths = (0..list.n_items())
                .filter_map(|index| list.item(index).and_downcast::<gio::File>())
                .filter_map(|file| file.path());
            composer.add_files(paths.collect::<Vec<_>>());
        });
    }

    pub fn focus(&self) {
        self.view.grab_focus();
    }

    /// Hides Attach where files cannot go yet (a chat that does not exist).
    pub fn allow_files(&self, allowed: bool) {
        self.attach_button.set_visible(allowed);
    }
}

fn file_icon(path: &std::path::Path) -> gio::Icon {
    let (content_type, _) = gio::content_type_guess(Some(path), None);
    gio::content_type_get_symbolic_icon(&content_type)
}
