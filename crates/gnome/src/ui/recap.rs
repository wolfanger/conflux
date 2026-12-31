//! A meeting chat's Recap, as Rusty Teams' Recap tab (`crates/app/src/views/recap_tab.rs`, run
//! by `conversation/recap.rs`): the meetings with a recording to pick from, then the recording
//! (when it expires, Play in the browser, Download, Delete for its organizer), its transcript
//! (search, Download .vtt and .docx), who attended, and the files shared in the chat. Conflux
//! shows it in a dialog from the chat's header, as it shows the Shared tab.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use chatsvc::{Attendance, Occurrence, RecordingDetails, TranscriptFormat, TranscriptTurn};
use chrono::{Local, Utc};
use gtk::gio;

use super::{Ctx, Target};
use crate::backend::{DownloadEvent, RecapFile};
use crate::format::Clock;
use crate::i18n::{gettext, pgettext, tr};
use crate::recap::{self, SaveState};

const WIDTH: i32 = 640;
const HEIGHT: i32 = 680;
const CARD_WIDTH: i32 = 280;
const CARD_HEIGHT: i32 = 158;
const PLAY_SIZE: i32 = 52;
const SEARCH_WIDTH: i32 = 260;

/// Told the recordings left after one was deleted.
pub type Deleted = Box<dyn Fn(Vec<Occurrence>)>;

/// What a section shows: loading (`None`), why it failed, or what came.
type Loaded<T> = Option<Result<T, String>>;

struct RecapDialog {
    context: Ctx,
    chat_id: String,
    dialog: adw::Dialog,
    toasts: adw::ToastOverlay,
    occurrences: RefCell<Vec<Occurrence>>,
    selected: Cell<usize>,
    /// Bumped when another meeting is picked: answers for the one before are dropped.
    generation: Cell<u64>,
    picker: gtk::DropDown,
    /// The picker's list is being replaced: its selection change is not a pick.
    filling: Cell<bool>,
    recording: adw::PreferencesGroup,
    transcript: adw::PreferencesGroup,
    attendance: adw::PreferencesGroup,
    /// Each section's current content, replaced as its state changes.
    contents: RefCell<HashMap<&'static str, gtk::Widget>>,
    details: RefCell<Loaded<RecordingDetails>>,
    turns: RefCell<Loaded<Vec<TranscriptTurn>>>,
    attendees: RefCell<Loaded<Attendance>>,
    /// Each recording's downloads by its message id, kept while another recording is picked:
    /// one still saving is not started again.
    saves: RefCell<HashMap<(String, RecapFile), SaveState>>,
    /// The download buttons' contents and labels, relabelled as a download goes.
    downloads: RefCell<HashMap<RecapFile, (adw::ButtonContent, String)>>,
    deleted: Deleted,
}

/// Opens the Recap of the meeting chat `target` with its recordings, newest first, at the
/// one at `selected`.
pub fn show(
    context: &Ctx,
    parent: &impl IsA<gtk::Widget>,
    target: &Target,
    occurrences: Vec<Occurrence>,
    selected: usize,
    deleted: Deleted,
) {
    let selected = selected.min(occurrences.len().saturating_sub(1));
    let picker = gtk::DropDown::builder()
        .halign(gtk::Align::Center)
        .margin_bottom(6)
        .tooltip_text(gettext("Meeting"))
        .build();
    let page = adw::PreferencesPage::new();
    let recording = adw::PreferencesGroup::builder()
        .title(pgettext("recap section", "Recording"))
        .build();
    let transcript = adw::PreferencesGroup::builder()
        .title(gettext("Transcript"))
        .build();
    let attendance = adw::PreferencesGroup::builder()
        .title(gettext("Attendance"))
        .build();
    page.add(&recording);
    page.add(&transcript);
    page.add(&attendance);
    if let Some(files) = files_group(context, &target.id) {
        page.add(&files);
    }
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&page));
    let header = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new(&recap::title(), &target.title))
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&picker);
    toolbar.set_content(Some(&toasts));
    let dialog = adw::Dialog::builder()
        .title(tr!("Recap of {name}", name = target.title))
        .content_width(WIDTH)
        .content_height(HEIGHT)
        .child(&toolbar)
        .build();
    let this = Rc::new(RecapDialog {
        context: context.clone(),
        chat_id: target.id.clone(),
        dialog,
        toasts,
        occurrences: RefCell::new(occurrences),
        selected: Cell::new(0),
        generation: Cell::new(0),
        picker,
        filling: Cell::new(false),
        recording,
        transcript,
        attendance,
        contents: RefCell::default(),
        details: RefCell::default(),
        turns: RefCell::default(),
        attendees: RefCell::default(),
        saves: RefCell::default(),
        downloads: RefCell::default(),
        deleted,
    });
    this.transcript_downloads();
    this.fill_picker();
    let weak = Rc::downgrade(&this);
    this.picker.connect_selected_notify(move |picker| {
        if let Some(this) = weak.upgrade()
            && !this.filling.get()
        {
            this.select(picker.selected() as usize);
        }
    });
    this.filling.set(true);
    this.picker.set_selected(selected as u32);
    this.filling.set(false);
    this.select(selected);
    this.dialog.present(Some(parent));
    // The dialog's widgets hold the state through their handlers until it closes.
    let keep = RefCell::new(Some(this.clone()));
    this.dialog.connect_closed(move |_| {
        keep.borrow_mut().take();
    });
}

/// The files shared in the chat, as Rusty Teams' Recap lists them below the meeting.
fn files_group(context: &Ctx, chat_id: &str) -> Option<adw::PreferencesGroup> {
    let records = context
        .backend
        .store
        .messages(chat_id, None, super::files::SHARED_SCAN)
        .unwrap_or_default();
    let items: Vec<_> = crate::files::shared_items(&records)
        .into_iter()
        .filter(|item| item.matches(crate::files::Filter::Files))
        .collect();
    if items.is_empty() {
        return None;
    }
    let group = adw::PreferencesGroup::builder()
        .title(gettext("Files"))
        .build();
    let now = Local::now();
    for item in &items {
        group.add(&super::files::shared_row(context, item, false, now));
    }
    Some(group)
}

fn dim(text: &str) -> gtk::Widget {
    gtk::Label::builder()
        .label(text)
        .wrap(true)
        .xalign(0.)
        .css_classes(["dimmed"])
        .build()
        .upcast()
}

fn action_button(icon: &str, label: &str) -> (gtk::Button, adw::ButtonContent) {
    let content = adw::ButtonContent::builder()
        .icon_name(icon)
        .label(label)
        .build();
    let button = gtk::Button::builder()
        .child(&content)
        .halign(gtk::Align::Start)
        .css_classes(["flat"])
        .build();
    (button, content)
}

/// The recording as a dark card with the play sign, its length and "Audio only".
fn card(details: &RecordingDetails) -> gtk::Widget {
    let circle = gtk::Box::builder()
        .width_request(PLAY_SIZE)
        .height_request(PLAY_SIZE)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .css_classes(["recap-play"])
        .build();
    circle.append(
        &gtk::Image::builder()
            .icon_name("media-playback-start-symbolic")
            .pixel_size(24)
            .hexpand(true)
            .halign(gtk::Align::Center)
            .build(),
    );
    let labels = gtk::Box::builder()
        .valign(gtk::Align::End)
        .margin_start(12)
        .margin_end(12)
        .margin_bottom(12)
        .css_classes(["caption"])
        .build();
    labels.append(
        &gtk::Label::builder()
            .label(
                details
                    .duration_seconds
                    .map(recap::clock_label)
                    .unwrap_or_default(),
            )
            .hexpand(true)
            .xalign(0.)
            .build(),
    );
    if details.audio_only {
        labels.append(&gtk::Label::new(Some(&recap::audio_only())));
    }
    let overlay = gtk::Overlay::builder()
        .width_request(CARD_WIDTH)
        .height_request(CARD_HEIGHT)
        .halign(gtk::Align::Start)
        .valign(gtk::Align::Start)
        // The length label's expansion would widen the card's place and push the buttons away.
        .hexpand(false)
        .css_classes(["recap-card"])
        .child(&circle)
        .build();
    overlay.add_overlay(&labels);
    overlay.upcast()
}

impl RecapDialog {
    fn selected_occurrence(&self) -> Option<Occurrence> {
        self.occurrences.borrow().get(self.selected.get()).cloned()
    }

    fn ready_details(&self) -> Option<RecordingDetails> {
        match &*self.details.borrow() {
            Some(Ok(details)) => Some(details.clone()),
            _ => None,
        }
    }

    fn fill_picker(&self) {
        let today = Local::now().date_naive();
        let clock = Clock::current();
        let labels: Vec<String> = self
            .occurrences
            .borrow()
            .iter()
            .map(|occurrence| recap::occurrence_label(occurrence, today, &Local, clock))
            .collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.filling.set(true);
        self.picker.set_model(Some(&gtk::StringList::new(&labels)));
        self.picker.set_selected(0);
        self.filling.set(false);
    }

    /// Shows the meeting at `index`: its recording, transcript and attendance load anew.
    fn select(self: &Rc<Self>, index: usize) {
        let Some(occurrence) = self.occurrences.borrow().get(index).cloned() else {
            return;
        };
        self.selected.set(index);
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.details.replace(None);
        self.turns.replace(None);
        self.attendees.replace(None);
        self.show_recording();
        self.show_transcript();
        self.show_attendance();
        self.relabel_downloads();
        let (weak, backend) = (Rc::downgrade(self), self.context.backend.clone());
        let picked = occurrence.clone();
        gtk::glib::spawn_future_local(async move {
            let loaded = backend.recap_recording(&picked).await;
            let Some(this) = weak
                .upgrade()
                .filter(|this| this.generation.get() == generation)
            else {
                return;
            };
            match loaded {
                Ok((details, turns)) => {
                    this.details.replace(Some(Ok(details)));
                    this.turns.replace(Some(Ok(turns)));
                }
                Err(reason) => {
                    this.details.replace(Some(Err(reason.clone())));
                    this.turns.replace(Some(Err(reason)));
                }
            }
            this.show_recording();
            this.show_transcript();
        });
        let (weak, backend, chat_id) = (
            Rc::downgrade(self),
            self.context.backend.clone(),
            self.chat_id.clone(),
        );
        gtk::glib::spawn_future_local(async move {
            let attendance = backend.recap_attendance(&chat_id, &occurrence).await;
            if let Some(this) = weak
                .upgrade()
                .filter(|this| this.generation.get() == generation)
            {
                this.attendees.replace(Some(attendance));
                this.show_attendance();
            }
        });
    }

    fn replace(&self, key: &'static str, group: &adw::PreferencesGroup, widget: gtk::Widget) {
        if let Some(old) = self.contents.borrow_mut().insert(key, widget.clone()) {
            group.remove(&old);
        }
        group.add(&widget);
    }

    /// Why a part did not load, with Try Again.
    fn failure(self: &Rc<Self>, text: String) -> gtk::Widget {
        let row = gtk::Box::builder().spacing(12).build();
        let label = dim(&text);
        label.set_hexpand(true);
        row.append(&label);
        let retry = gtk::Button::builder()
            .label(gettext("Try Again"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let weak = Rc::downgrade(self);
        retry.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.select(this.selected.get());
            }
        });
        row.append(&retry);
        row.upcast()
    }

    fn show_recording(self: &Rc<Self>) {
        let widget = match &*self.details.borrow() {
            None => dim(&gettext("Loading recording…")),
            Some(Err(reason)) => {
                self.failure(tr!("Recording not available: {reason}", reason = reason))
            }
            Some(Ok(details)) => self.recording_view(details),
        };
        self.recording
            .set_visible(recap::shows_recording(self.ready_details().as_ref()));
        self.replace("recording", &self.recording.clone(), widget);
    }

    fn recording_view(self: &Rc<Self>, details: &RecordingDetails) -> gtk::Widget {
        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .valign(gtk::Align::Start)
            .build();
        if let Some(expires_at) = details.expires_at {
            let days = chatsvc::days_until_expiry(expires_at, Utc::now());
            column.append(
                &gtk::Label::builder()
                    .label(recap::expiry_label(days))
                    .xalign(0.)
                    .margin_start(12)
                    .css_classes([
                        "caption",
                        if recap::expiry_is_urgent(days) {
                            "warning"
                        } else {
                            "dimmed"
                        },
                    ])
                    .build(),
            );
        }
        let (play, _) = action_button("media-playback-start-symbolic", &gettext("Play"));
        let weak = Rc::downgrade(self);
        play.connect_clicked(move |button| {
            if let Some(occurrence) = weak.upgrade().and_then(|this| this.selected_occurrence()) {
                super::files::open_in_browser(button, &occurrence.recording_url);
            }
        });
        column.append(&play);
        column.append(&self.download_button(RecapFile::Recording, gettext("Download")));
        let me = self.context.me();
        let organizer = self
            .selected_occurrence()
            .and_then(|occurrence| occurrence.organizer_id);
        if me.is_some() && organizer == me {
            let (delete, _) = action_button("user-trash-symbolic", &gettext("Delete"));
            delete.add_css_class("destructive-action");
            let weak = Rc::downgrade(self);
            delete.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.confirm_delete();
                }
            });
            column.append(&delete);
        }
        let wrap = adw::WrapBox::builder()
            .child_spacing(18)
            .line_spacing(12)
            .build();
        wrap.append(&card(details));
        wrap.append(&column);
        wrap.upcast()
    }

    fn download_button(self: &Rc<Self>, file: RecapFile, label: String) -> gtk::Button {
        let (button, content) = action_button("folder-download-symbolic", &label);
        content.set_label(&recap::download_text(
            &label,
            self.save_state(file).as_ref(),
        ));
        self.downloads.borrow_mut().insert(file, (content, label));
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.download(file);
            }
        });
        button
    }

    /// Download .vtt and .docx beside the Transcript title, as in Rusty Teams.
    fn transcript_downloads(self: &Rc<Self>) {
        let downloads = gtk::Box::builder().spacing(4).build();
        // Below each other in a narrow window, so the title stays readable.
        let narrow = adw::Breakpoint::new(
            adw::BreakpointCondition::parse("max-width: 500sp").expect("valid condition"),
        );
        narrow.add_setter(
            &downloads,
            "orientation",
            Some(&gtk::Orientation::Vertical.to_value()),
        );
        self.dialog.add_breakpoint(narrow);
        downloads.append(&self.download_button(
            RecapFile::Transcript(TranscriptFormat::Vtt),
            gettext("Download .vtt"),
        ));
        downloads.append(&self.download_button(
            RecapFile::Transcript(TranscriptFormat::Docx),
            gettext("Download .docx"),
        ));
        self.transcript.set_header_suffix(Some(&downloads));
    }

    /// How the picked recording's `file` downloads.
    fn save_state(&self, file: RecapFile) -> Option<SaveState> {
        let occurrence = self.selected_occurrence()?;
        self.saves
            .borrow()
            .get(&(occurrence.message_id, file))
            .cloned()
    }

    fn relabel_downloads(&self) {
        for (file, (content, label)) in self.downloads.borrow().iter() {
            content.set_label(&recap::download_text(
                label,
                self.save_state(*file).as_ref(),
            ));
        }
    }

    fn set_save(&self, key: (String, RecapFile), state: SaveState) {
        self.saves.borrow_mut().insert(key, state);
        self.relabel_downloads();
    }

    /// Asks where, then saves the recording or its transcript there.
    fn download(self: &Rc<Self>, file: RecapFile) {
        if matches!(self.save_state(file), Some(SaveState::Saving(_))) {
            return;
        }
        let (Some(occurrence), Some(details)) = (self.selected_occurrence(), self.ready_details())
        else {
            return;
        };
        let extension = match file {
            RecapFile::Recording => recap::RECORDING_EXTENSION,
            RecapFile::Transcript(format) => format.query(),
        };
        let directory = self.context.backend.downloads_directory();
        if let Err(error) = std::fs::create_dir_all(&directory) {
            log::debug!("downloads folder not made: {error}");
        }
        let chooser = gtk::FileDialog::builder()
            .initial_name(recap::save_name(&occurrence, extension))
            .initial_folder(&gio::File::for_path(&directory))
            .modal(true)
            .build();
        let window = self.dialog.root().and_downcast::<gtk::Window>();
        let (weak, generation) = (Rc::downgrade(self), self.generation.get());
        chooser.save(window.as_ref(), gio::Cancellable::NONE, move |result| {
            let (Some(this), Some(path)) =
                (weak.upgrade(), result.ok().and_then(|target| target.path()))
            else {
                return;
            };
            if this.generation.get() != generation {
                return;
            }
            let key = (occurrence.message_id.clone(), file);
            this.set_save(key.clone(), SaveState::Saving(0));
            let events = this
                .context
                .backend
                .save_recap(file, &occurrence, &details, path);
            let weak = Rc::downgrade(&this);
            gtk::glib::spawn_future_local(async move {
                // Follows the download while another recording is picked too, and ends with the
                // dialog: a recording's download stops once nobody reads `events`.
                while let Ok(event) = events.recv().await {
                    let Some(this) = weak.upgrade() else {
                        return;
                    };
                    let state = match event {
                        DownloadEvent::Progress(percent) => SaveState::Saving(percent),
                        DownloadEvent::Done(Ok(_)) => SaveState::Saved,
                        DownloadEvent::Done(Err(reason)) => SaveState::Failed(reason),
                    };
                    this.set_save(key.clone(), state);
                }
            });
        });
    }

    fn confirm_delete(self: &Rc<Self>) {
        let alert = adw::AlertDialog::new(Some(&recap::delete_question()), None);
        alert.add_response("cancel", &gettext("Cancel"));
        alert.add_response("delete", &gettext("Delete"));
        alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        alert.connect_response(Some("delete"), move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.delete();
            }
        });
        alert.present(Some(&self.dialog));
    }

    fn delete(self: &Rc<Self>) {
        let (Some(occurrence), Some(details)) = (self.selected_occurrence(), self.ready_details())
        else {
            return;
        };
        let (weak, backend) = (Rc::downgrade(self), self.context.backend.clone());
        gtk::glib::spawn_future_local(async move {
            let outcome = backend.delete_recording(&details).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if let Err(reason) = outcome {
                this.toasts.add_toast(
                    adw::Toast::builder()
                        .title(tr!("Recording not deleted: {reason}", reason = reason))
                        .use_markup(false)
                        .build(),
                );
                return;
            }
            this.occurrences
                .borrow_mut()
                .retain(|other| other.message_id != occurrence.message_id);
            let remaining = this.occurrences.borrow().clone();
            (this.deleted)(remaining.clone());
            if remaining.is_empty() {
                this.dialog.close();
                return;
            }
            this.fill_picker();
            this.select(0);
        });
    }

    fn show_transcript(self: &Rc<Self>) {
        let widget = match &*self.turns.borrow() {
            None => dim(&gettext("Loading transcript…")),
            Some(Err(reason)) => {
                self.failure(tr!("Transcript not available: {reason}", reason = reason))
            }
            Some(Ok(turns)) if turns.is_empty() => dim(&recap::no_transcript()),
            Some(Ok(turns)) => transcript_view(turns.clone()),
        };
        self.replace("transcript", &self.transcript.clone(), widget);
    }

    fn show_attendance(&self) {
        let widget = match &*self.attendees.borrow() {
            None => dim(&gettext("Loading attendance…")),
            Some(Err(_)) => dim(&recap::attendance_failed()),
            Some(Ok(Attendance::TurnedOff)) => dim(&recap::attendance_off()),
            Some(Ok(Attendance::Report(report))) if report.people.is_empty() => {
                dim(&recap::no_attendees())
            }
            Some(Ok(Attendance::Report(report))) => attendance_view(report),
        };
        self.replace("attendance", &self.attendance.clone(), widget);
    }
}

/// The search, then each turn: when, who (bold) and what, the search's hits marked.
fn transcript_view(turns: Vec<TranscriptTurn>) -> gtk::Widget {
    let search = gtk::SearchEntry::builder()
        .placeholder_text(recap::search_placeholder())
        .halign(gtk::Align::Start)
        .width_request(SEARCH_WIDTH)
        .build();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let mut rows = Vec::new();
    for turn in &turns {
        let time = gtk::Label::builder()
            .label(recap::clock_label(turn.start_seconds as u64))
            .width_chars(5)
            .xalign(0.)
            .valign(gtk::Align::Start)
            .css_classes(["caption", "dimmed", "numeric"])
            .build();
        let speaker = gtk::Label::builder()
            .xalign(0.)
            .wrap(true)
            .css_classes(["heading"])
            .build();
        let text = gtk::Label::builder()
            .xalign(0.)
            .wrap(true)
            .hexpand(true)
            .selectable(true)
            .build();
        speaker.set_markup(&recap::highlight_markup(&turn.speaker, ""));
        text.set_markup(&recap::highlight_markup(&turn.text, ""));
        let words = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .build();
        words.append(&speaker);
        words.append(&text);
        let content = gtk::Box::builder()
            .spacing(12)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(12)
            .build();
        content.append(&time);
        content.append(&words);
        let row = gtk::ListBoxRow::builder()
            .activatable(false)
            .child(&content)
            .build();
        list.append(&row);
        rows.push((row, speaker, text));
    }
    let no_lines = dim(&recap::no_lines());
    no_lines.set_visible(false);
    {
        let (list, no_lines) = (list.clone(), no_lines.clone());
        search.connect_search_changed(move |entry| {
            let query = entry.text();
            let shown: HashSet<usize> = recap::matching_turns(&turns, &query).into_iter().collect();
            for (index, ((row, speaker, text), turn)) in rows.iter().zip(&turns).enumerate() {
                row.set_visible(shown.contains(&index));
                speaker.set_markup(&recap::highlight_markup(&turn.speaker, &query));
                text.set_markup(&recap::highlight_markup(&turn.text, &query));
            }
            list.set_visible(!shown.is_empty());
            no_lines.set_visible(shown.is_empty());
        });
    }
    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .build();
    column.append(&search);
    column.append(&list);
    column.append(&no_lines);
    column.upcast()
}

/// The report's summary, then Name, Role, Joined, Left and Duration of everyone who attended. Who
/// came more than once has a line for each time.
fn attendance_view(report: &chatsvc::AttendanceReport) -> gtk::Widget {
    let grid = gtk::Grid::builder()
        .column_spacing(12)
        .row_spacing(6)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    let cell = |text: &str, classes: &[&str], name: bool| {
        gtk::Label::builder()
            .label(text)
            .xalign(0.)
            .hexpand(name)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(classes.to_vec())
            .build()
    };
    for (column, title) in [
        gettext("Name"),
        gettext("Role"),
        pgettext("attendance: the time someone joined", "Joined"),
        pgettext("attendance: the time someone left", "Left"),
        gettext("Duration"),
    ]
    .into_iter()
    .enumerate()
    {
        grid.attach(
            &cell(&title, &["caption", "dimmed"], column == 0),
            column as i32,
            0,
            1,
            1,
        );
    }
    let clock = Clock::current();
    let mut row = 0;
    let mut times = |joined, left, seconds| {
        row += 1;
        let texts = [
            recap::time_label(joined, &Local, clock),
            recap::time_label(left, &Local, clock),
            recap::span_label(seconds),
        ];
        for (column, text) in (2..).zip(&texts) {
            let label = cell(text, &["dimmed", "numeric"], false);
            grid.attach(&label, column, row, 1, 1);
        }
        row
    };
    for record in &report.people {
        let row = times(record.joined_at, record.left_at, record.duration_seconds);
        grid.attach(&cell(&record.name, &[], true), 0, row, 1, 1);
        let role = recap::role_label(&record.role);
        grid.attach(&cell(&role, &["dimmed"], false), 1, row, 1, 1);
        if record.visits.len() > 1 {
            for visit in &record.visits {
                times(visit.joined_at, visit.left_at, visit.duration_seconds);
            }
        }
    }
    let card = gtk::Box::builder().css_classes(["card"]).build();
    card.append(&grid);
    let summary = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    for (title, value) in recap::attendance_summary(report) {
        let row = adw::ActionRow::builder().title(title).build();
        row.add_suffix(&cell(&value, &["dimmed", "numeric"], false));
        summary.append(&row);
    }
    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .build();
    column.append(&summary);
    column.append(&card);
    column.upcast()
}
