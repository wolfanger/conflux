//! A channel's files, its SharePoint library, in the Shared dialog: Teams' Files tab after Rusty
//! Teams (`crates/app/src/views/shared_tab.rs`, `views/conversation/shared.rs`). "In Library"
//! (the default) and "In Messages" switch at the top. The library starts at the channel's
//! folder; a folder opens as a page of its own, whose back button takes Rusty's breadcrumbs'
//! place. Folders come first, then files by name. A file downloads like its card in a message;
//! each folder page has New Folder…, Upload… and Open in Browser, and a search (Ctrl+F) that
//! narrows the folder's list as you type.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::SystemTime;

use adw::prelude::*;
use gtk::{gio, glib};
use teams_core::DriveEntry;

use super::Ctx;
use super::files::Search;
use crate::backend::UploadEvent;
use crate::files;
use crate::format::Clock;
use crate::i18n::{gettext, tr};

/// Own text: only the folder's own list is searched, not its subfolders.
fn search_folder() -> String {
    gettext("Search this folder")
}

/// The dialog's library: its pages and what they show.
struct Library {
    context: Ctx,
    channel_id: String,
    navigation: adw::NavigationView,
    toasts: adw::ToastOverlay,
    /// The folder shown on each page; the root page first.
    pages: RefCell<Vec<(adw::NavigationPage, Rc<FolderView>)>>,
}

impl Library {
    fn toast(&self, text: &str) {
        self.toasts
            .add_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }

    /// Opens a folder on a page of its own.
    fn push(self: &Rc<Self>, entry: &DriveEntry) {
        let view = FolderView::new(self, Some(entry.clone()));
        let header = adw::HeaderBar::new();
        header.pack_start(&view.search.button);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&view.search.bar);
        toolbar.set_content(Some(&view.content));
        toolbar.add_bottom_bar(&view.actions);
        view.search.capture_keys(&toolbar);
        let page = adw::NavigationPage::builder()
            .title(&entry.name)
            .child(&toolbar)
            .build();
        self.pages.borrow_mut().push((page.clone(), view.clone()));
        self.navigation.push(&page);
        view.load(false);
    }

    /// Lists every open folder again, quietly: an upload changed one of them, and the item
    /// count of its parent.
    fn reload_all(&self) {
        let views: Vec<_> = self
            .pages
            .borrow()
            .iter()
            .map(|(_, view)| view.clone())
            .collect();
        for view in views {
            view.load(true);
        }
    }

    /// Ctrl+F: the search of the page shown.
    fn start_search(&self) {
        let visible = self.navigation.visible_page();
        let view = self
            .pages
            .borrow()
            .iter()
            .find(|(page, _)| Some(page) == visible.as_ref())
            .map(|(_, view)| view.clone());
        if let Some(view) = view {
            view.search.start();
        }
    }

    /// Back on a page: what changed in its folder meanwhile shows (a new folder's count).
    fn popped(&self, page: &adw::NavigationPage) {
        self.pages.borrow_mut().retain(|(shown, _)| shown != page);
        let Some(visible) = self.navigation.visible_page() else {
            return;
        };
        let view = self
            .pages
            .borrow()
            .iter()
            .find(|(shown, _)| *shown == visible)
            .map(|(_, view)| view.clone());
        if let Some(view) = view {
            view.load(true);
        }
    }
}

/// One folder: its entries, or loading, failed and empty; uploads; its page actions.
struct FolderView {
    library: Weak<Library>,
    /// Unknown for the channel's folder until it is loaded.
    folder: RefCell<Option<DriveEntry>>,
    stack: gtk::Stack,
    failed: adw::StatusPage,
    list: adw::PreferencesPage,
    group: RefCell<Option<adw::PreferencesGroup>>,
    /// The folder's rows as listed, each with what a search finds it by.
    rows: RefCell<Vec<(adw::ActionRow, String)>>,
    search: Search,
    /// Counts loads, so an older answer does not overwrite a newer one.
    generation: Cell<u64>,
    /// When the shown entries were listed: their download links are fresh for a while.
    listed_at: Cell<Option<SystemTime>>,
    /// "Uploading “name”…" and its bar, as in the conversation.
    upload: gtk::Box,
    upload_label: gtk::Label,
    upload_bar: gtk::ProgressBar,
    queue: RefCell<VecDeque<PathBuf>>,
    uploading: Cell<bool>,
    /// The folder's entries with the upload bar below.
    content: gtk::Box,
    actions: gtk::ActionBar,
    /// New Folder…, Upload… and Open in Browser: usable once the folder is known.
    buttons: Vec<gtk::Button>,
}

fn action_button(icon: &str, label: &str) -> gtk::Button {
    gtk::Button::builder()
        .child(
            &adw::ButtonContent::builder()
                .icon_name(icon)
                .label(label)
                .can_shrink(true)
                .build(),
        )
        .sensitive(false)
        .build()
}

impl FolderView {
    fn new(library: &Rc<Library>, folder: Option<DriveEntry>) -> Rc<FolderView> {
        let spinner = adw::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        let retry = gtk::Button::builder()
            .label(gettext("Try Again"))
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        let failed = adw::StatusPage::builder()
            .icon_name("dialog-error-symbolic")
            .title(gettext("Could Not Load Files"))
            .child(&retry)
            .css_classes(["compact"])
            .build();
        let empty = adw::StatusPage::builder()
            .icon_name("folder-symbolic")
            .title(gettext("No Files"))
            .description(gettext("Upload files to share them here"))
            .css_classes(["compact"])
            .build();
        let list = adw::PreferencesPage::new();
        let stack = gtk::Stack::builder()
            .vexpand(true)
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        stack.add_named(&spinner, Some("loading"));
        stack.add_named(&failed, Some("failed"));
        stack.add_named(&empty, Some("empty"));
        stack.add_named(&super::files::no_results(), Some("no-results"));
        stack.add_named(&list, Some("items"));
        let search = Search::new(&search_folder());
        search.down_into(&stack);

        let upload_label = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["caption"])
            .build();
        let upload_bar = gtk::ProgressBar::new();
        upload_bar.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
            upload_label.upcast_ref()
        ])]);
        let upload = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_start(12)
            .margin_end(12)
            .margin_top(6)
            .margin_bottom(6)
            .visible(false)
            .build();
        upload.append(&upload_label);
        upload.append(&upload_bar);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&stack);
        content.append(&upload);

        let new_folder = action_button("folder-new-symbolic", &gettext("New Folder…"));
        let upload_button = action_button("document-send-symbolic", &gettext("Upload…"));
        let browser = action_button("web-browser-symbolic", &gettext("Open in Browser"));
        let actions = gtk::ActionBar::new();
        actions.pack_start(&new_folder);
        actions.pack_start(&upload_button);
        actions.pack_end(&browser);

        let view = Rc::new(FolderView {
            library: Rc::downgrade(library),
            folder: RefCell::new(None),
            stack,
            failed,
            list,
            group: RefCell::default(),
            rows: RefCell::default(),
            search,
            generation: Cell::new(0),
            listed_at: Cell::new(None),
            upload,
            upload_label,
            upload_bar,
            queue: RefCell::default(),
            uploading: Cell::new(false),
            content,
            actions,
            buttons: vec![new_folder.clone(), upload_button.clone(), browser.clone()],
        });
        if let Some(folder) = folder {
            view.set_folder(folder);
        }
        let weak = Rc::downgrade(&view);
        view.search.entry.connect_search_changed(move |_| {
            if let Some(view) = weak.upgrade() {
                view.render();
            }
        });
        let weak = Rc::downgrade(&view);
        retry.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.load(false);
            }
        });
        let weak = Rc::downgrade(&view);
        new_folder.connect_clicked(move |button| {
            if let Some(view) = weak.upgrade() {
                view.ask_folder_name(button);
            }
        });
        let weak = Rc::downgrade(&view);
        upload_button.connect_clicked(move |button| {
            if let Some(view) = weak.upgrade() {
                view.pick_files(button);
            }
        });
        let weak = Rc::downgrade(&view);
        browser.connect_clicked(move |button| {
            if let Some(view) = weak.upgrade()
                && let Some(folder) = view.folder.borrow().as_ref()
            {
                super::files::open_in_browser(button, &folder.web_url);
            }
        });
        view
    }

    fn set_folder(&self, folder: DriveEntry) {
        *self.folder.borrow_mut() = Some(folder);
        for button in &self.buttons {
            button.set_sensitive(true);
        }
    }

    /// Lists the folder (the channel's own, the first time). `quiet` keeps the shown list until
    /// the new one is there, and keeps it when the listing fails.
    fn load(self: &Rc<Self>, quiet: bool) {
        let Some(library) = self.library.upgrade() else {
            return;
        };
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let quiet = quiet && self.listed();
        if !quiet {
            self.stack.set_visible_child_name("loading");
        }
        let context = library.context.clone();
        let channel_id = library.channel_id.clone();
        let folder = self.folder.borrow().clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let outcome = async {
                let folder = match folder {
                    Some(folder) => folder,
                    None => context.backend.library_root(&channel_id).await?,
                };
                let entries = context.backend.library_children(&folder.folder()).await?;
                Ok::<_, String>((folder, entries))
            }
            .await;
            let Some(view) = weak.upgrade() else {
                return;
            };
            if view.generation.get() != generation {
                return;
            }
            match outcome {
                Ok((folder, entries)) => {
                    if view.folder.borrow().is_none() {
                        view.set_folder(folder);
                    }
                    view.listed_at.set(Some(SystemTime::now()));
                    view.show(&context, files::sorted_entries(entries));
                }
                Err(reason) if quiet => log::warn!("library not listed: {reason}"),
                Err(reason) => {
                    log::warn!("library not listed: {reason}");
                    // The description is Pango markup; the error is plain text.
                    view.failed
                        .set_description(Some(&glib::markup_escape_text(&reason)));
                    view.stack.set_visible_child_name("failed");
                }
            }
        });
    }

    /// Whether the folder's list is shown, rather than loading or its failure.
    fn listed(&self) -> bool {
        matches!(
            self.stack.visible_child_name().as_deref(),
            Some("items" | "empty" | "no-results")
        )
    }

    fn show(self: &Rc<Self>, context: &Ctx, entries: Vec<DriveEntry>) {
        if let Some(group) = self.group.take() {
            self.list.remove(&group);
        }
        // Graph may leave a child's drive out of its parent reference: it is the folder's.
        let drive_id = self
            .folder
            .borrow()
            .as_ref()
            .map(|folder| folder.drive_id.clone());
        let mut entries = entries;
        if let Some(drive_id) = drive_id {
            for entry in entries.iter_mut().filter(|entry| entry.drive_id.is_empty()) {
                entry.drive_id.clone_from(&drive_id);
            }
        }
        // Each row is made once; the search only shows or hides rows.
        let group = adw::PreferencesGroup::new();
        let now = chrono::Local::now();
        let rows = entries
            .iter()
            .map(|entry| {
                let row = self.row(context, entry, now);
                group.add(&row);
                (row, files::entry_search_text(entry))
            })
            .collect();
        *self.rows.borrow_mut() = rows;
        self.list.add(&group);
        *self.group.borrow_mut() = Some(group);
        self.stack.set_visible_child_name("items");
        self.render();
    }

    /// Shows the rows the search finds.
    fn render(&self) {
        if !self.listed() {
            return;
        }
        let rows = self.rows.borrow();
        if rows.is_empty() {
            self.stack.set_visible_child_name("empty");
            return;
        }
        let query = self.search.query();
        let mut found = false;
        for (row, text) in rows.iter() {
            let visible = query.finds(text);
            row.set_visible(visible);
            found |= visible;
        }
        self.stack
            .set_visible_child_name(if found { "items" } else { "no-results" });
    }

    fn row(
        self: &Rc<Self>,
        context: &Ctx,
        entry: &DriveEntry,
        now: chrono::DateTime<chrono::Local>,
    ) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(&entry.name)
            .subtitle(files::entry_subtitle(entry, now, Clock::current()))
            .use_markup(false)
            .title_lines(1)
            .subtitle_lines(1)
            .activatable(true)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name(files::entry_icon(entry)));
        if !entry.is_folder() {
            super::files::library_file_row(
                context,
                &row,
                entry,
                self.listed_at.get(),
                self.change_menu(&row, entry).as_ref(),
            );
            return row;
        }
        let more = folder_menu(&row, &entry.web_url);
        super::files::add_section(&more, self.change_menu(&row, entry).as_ref());
        row.add_suffix(&more);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let (library, entry) = (self.library.clone(), entry.clone());
        row.connect_activated(move |_| {
            if let Some(library) = library.upgrade() {
                library.push(&entry);
            }
        });
        row
    }

    /// Rename… and Delete…, for what can be changed safely here: not a linked folder.
    fn change_menu(self: &Rc<Self>, row: &adw::ActionRow, entry: &DriveEntry) -> Option<gio::Menu> {
        let parent = self.folder.borrow().as_ref().map(DriveEntry::folder)?;
        if !entry.can_modify_in(&parent) {
            return None;
        }
        let actions = gio::SimpleActionGroup::new();
        let rename = gio::SimpleAction::new("rename", None);
        let delete = gio::SimpleAction::new("delete", None);
        for (action, deletes) in [(&rename, false), (&delete, true)] {
            let (view, row, entry) = (Rc::downgrade(self), row.downgrade(), entry.clone());
            action.connect_activate(move |_, _| {
                if let (Some(view), Some(row)) = (view.upgrade(), row.upgrade()) {
                    if deletes {
                        view.ask_delete(&row, &entry);
                    } else {
                        view.ask_new_name(&row, &entry);
                    }
                }
            });
            actions.add_action(action);
        }
        row.insert_action_group("change", Some(&actions));
        let menu = gio::Menu::new();
        if !entry.is_folder() {
            let versions = gio::SimpleAction::new("versions", None);
            let (view, row, entry) = (Rc::downgrade(self), row.downgrade(), entry.clone());
            versions.connect_activate(move |_, _| {
                if let (Some(view), Some(row)) = (view.upgrade(), row.upgrade()) {
                    view.show_versions(&row, &entry);
                }
            });
            actions.add_action(&versions);
            menu.append(Some(&gettext("Version History…")), Some("change.versions"));
        }
        menu.append(Some(&gettext("Rename…")), Some("change.rename"));
        menu.append(Some(&gettext("Delete…")), Some("change.delete"));
        Some(menu)
    }

    /// The file's versions; each older one can be restored.
    fn show_versions(self: &Rc<Self>, row: &adw::ActionRow, entry: &DriveEntry) {
        let page = adw::PreferencesPage::new();
        let bar = adw::HeaderBar::new();
        let view = adw::ToolbarView::builder().content(&page).build();
        view.add_top_bar(&bar);
        let dialog = adw::Dialog::builder()
            .title(tr!("Version History: {name}", name = entry.name))
            .content_width(460)
            .content_height(420)
            .child(&view)
            .build();
        self.list_versions(&dialog, &view, entry);
        dialog.present(Some(row));
    }

    fn list_versions(
        self: &Rc<Self>,
        dialog: &adw::Dialog,
        view: &adw::ToolbarView,
        entry: &DriveEntry,
    ) {
        let Some(library) = self.library.upgrade() else {
            return;
        };
        view.set_content(Some(&adw::Spinner::new()));
        let (weak, entry) = (Rc::downgrade(self), entry.clone());
        let (dialog, shown) = (dialog.downgrade(), view.downgrade());
        glib::spawn_future_local(async move {
            let versions = library.context.backend.library_versions(&entry).await;
            let (Some(this), Some(dialog), Some(view)) =
                (weak.upgrade(), dialog.upgrade(), shown.upgrade())
            else {
                return;
            };
            let versions = match versions {
                Ok(versions) if !versions.is_empty() => versions,
                Ok(_) => {
                    let empty = adw::StatusPage::builder()
                        .title(gettext("No previous versions found."))
                        .build();
                    view.set_content(Some(&empty));
                    return;
                }
                Err(reason) => {
                    log::warn!("versions not listed: {reason}");
                    let failed = adw::StatusPage::builder()
                        .title(gettext("Could Not Load Versions"))
                        .description(glib::markup_escape_text(&reason))
                        .build();
                    view.set_content(Some(&failed));
                    return;
                }
            };
            let group = adw::PreferencesGroup::new();
            for (index, version) in versions.iter().enumerate() {
                let row = adw::ActionRow::builder()
                    .title(tr!("Version {id}", id = version.id))
                    .subtitle(files::version_subtitle(version, Clock::current()))
                    .use_markup(false)
                    .build();
                if index == 0 {
                    let current = gtk::Label::builder()
                        .label(gettext("Current"))
                        .css_classes(["dimmed"])
                        .build();
                    row.add_suffix(&current);
                } else {
                    let restore = gtk::Button::builder()
                        .label(gettext("Restore"))
                        .valign(gtk::Align::Center)
                        .build();
                    let (weak, dialog, view) =
                        (Rc::downgrade(&this), dialog.downgrade(), view.downgrade());
                    let (entry, id) = (entry.clone(), version.id.clone());
                    restore.connect_clicked(move |_| {
                        if let (Some(this), Some(dialog), Some(view)) =
                            (weak.upgrade(), dialog.upgrade(), view.upgrade())
                        {
                            this.ask_restore(&dialog, &view, &entry, &id);
                        }
                    });
                    row.add_suffix(&restore);
                }
                group.add(&row);
            }
            let page = adw::PreferencesPage::new();
            page.add(&group);
            view.set_content(Some(&page));
        });
    }

    fn ask_restore(
        self: &Rc<Self>,
        dialog: &adw::Dialog,
        view: &adw::ToolbarView,
        entry: &DriveEntry,
        version_id: &str,
    ) {
        let alert = adw::AlertDialog::new(
            Some(&tr!(
                "Restore version {id} of “{name}”?",
                id = version_id,
                name = entry.name
            )),
            Some(&gettext(
                "This creates a new current version with the contents of the selected version.",
            )),
        );
        alert.add_responses(&[
            ("cancel", &gettext("Cancel")),
            ("restore", &gettext("Restore")),
        ]);
        alert.set_response_appearance("restore", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("restore"));
        alert.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        let (over, view) = (dialog.downgrade(), view.downgrade());
        let (entry, id) = (entry.clone(), version_id.to_owned());
        alert.connect_response(Some("restore"), move |_, _| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let (Some(library), Some(parent)) = (
                this.library.upgrade(),
                this.folder.borrow().as_ref().map(DriveEntry::folder),
            ) else {
                return;
            };
            let (over, view) = (over.clone(), view.clone());
            let (entry, id) = (entry.clone(), id.clone());
            glib::spawn_future_local(async move {
                let backend = &library.context.backend;
                match backend.restore_library_version(&parent, &entry, &id).await {
                    Ok(()) => library.toast(&tr!("Restored version {id}.", id = id)),
                    Err(reason) => library.toast(&reason),
                }
                this.load(true);
                // The file has a new version: its old state cannot be changed from here again.
                if let (Some(over), Some(_)) = (over.upgrade(), view.upgrade()) {
                    over.close();
                }
            });
        });
        alert.present(Some(dialog));
    }

    fn ask_new_name(self: &Rc<Self>, row: &adw::ActionRow, entry: &DriveEntry) {
        let (weak, entry) = (Rc::downgrade(self), entry.clone());
        let old = entry.name.clone();
        ask_name(
            row,
            &gettext("Rename"),
            &gettext("Name"),
            &old,
            &gettext("Rename"),
            move |name| {
                if let Some(view) = weak.upgrade().filter(|_| name != entry.name) {
                    view.change(&entry, Some(name.to_owned()));
                }
            },
        );
    }

    fn ask_delete(self: &Rc<Self>, row: &adw::ActionRow, entry: &DriveEntry) {
        let dialog = adw::AlertDialog::new(
            Some(&tr!("Delete “{name}”?", name = entry.name)),
            Some(&gettext(
                "The item and any folder contents will go to the recycle bin.",
            )),
        );
        dialog.add_responses(&[
            ("cancel", &gettext("Cancel")),
            ("delete", &gettext("Delete")),
        ]);
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let (weak, entry) = (Rc::downgrade(self), entry.clone());
        dialog.connect_response(Some("delete"), move |_, _| {
            if let Some(view) = weak.upgrade() {
                view.change(&entry, None);
            }
        });
        dialog.present(Some(row));
    }

    /// Renames the entry, or deletes it without a `name`, and lists the folder again: also after
    /// a failure, as someone else may have changed it.
    fn change(self: &Rc<Self>, entry: &DriveEntry, name: Option<String>) {
        let (Some(library), Some(parent)) = (
            self.library.upgrade(),
            self.folder.borrow().as_ref().map(DriveEntry::folder),
        ) else {
            return;
        };
        let (weak, entry) = (Rc::downgrade(self), entry.clone());
        glib::spawn_future_local(async move {
            let outcome = library
                .context
                .backend
                .change_library_item(&parent, &entry, name.as_deref())
                .await;
            if let Err(reason) = outcome {
                library.toast(&reason);
            }
            if let Some(view) = weak.upgrade() {
                view.load(true);
            }
        });
    }

    /// New Folder…: asks for the name, creates the folder and lists it.
    fn ask_folder_name(self: &Rc<Self>, button: &gtk::Button) {
        let weak = Rc::downgrade(self);
        ask_name(
            button,
            &gettext("New Folder"),
            &gettext("Folder Name"),
            "",
            &gettext("Create"),
            move |name| {
                if let Some(view) = weak.upgrade() {
                    view.create_folder(name);
                }
            },
        );
    }

    fn create_folder(self: &Rc<Self>, name: &str) {
        let (Some(library), Some(parent)) = (
            self.library.upgrade(),
            self.folder.borrow().as_ref().map(DriveEntry::folder),
        ) else {
            return;
        };
        if files::folder_name_problem(name).is_some() {
            return;
        }
        let name = name.to_owned();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let outcome = library
                .context
                .backend
                .create_library_folder(&parent, &name)
                .await;
            match outcome {
                Ok(_) => {
                    if let Some(view) = weak.upgrade() {
                        view.load(true);
                    }
                }
                Err(reason) => {
                    log::warn!("folder not created: {reason}");
                    library.toast(&tr!(
                        "Could not create the folder: {reason}",
                        reason = reason
                    ));
                }
            }
        });
    }

    /// Upload…: picks files and uploads them one after another.
    fn pick_files(self: &Rc<Self>, button: &gtk::Button) {
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Upload"))
            .accept_label(gettext("Upload"))
            .modal(true)
            .build();
        let window = button.root().and_downcast::<gtk::Window>();
        let weak = Rc::downgrade(self);
        dialog.open_multiple(window.as_ref(), gio::Cancellable::NONE, move |result| {
            let (Some(view), Ok(list)) = (weak.upgrade(), result) else {
                return;
            };
            let paths = (0..list.n_items())
                .filter_map(|index| list.item(index).and_downcast::<gio::File>())
                .filter_map(|file| file.path());
            view.upload(paths.collect());
        });
    }

    fn show_upload(&self, name: &str, percent: u8) {
        self.upload_label
            .set_label(&tr!("Uploading \u{201c}{name}\u{201d}…", name = name));
        self.upload_bar
            .set_fraction(f64::from(percent.min(100)) / 100.0);
        self.upload.set_visible(true);
    }

    /// Uploads the files after those already waiting; the list shows each one once it is up.
    fn upload(self: &Rc<Self>, paths: Vec<PathBuf>) {
        self.queue.borrow_mut().extend(paths);
        if self.uploading.replace(true) {
            return;
        }
        let Some(library) = self.library.upgrade() else {
            self.uploading.set(false);
            return;
        };
        // The page and the library are held until the queue is done, so it finishes and a
        // failure still shows after the page was left or the dialog closed.
        let view = self.clone();
        glib::spawn_future_local(async move {
            loop {
                let Some(folder) = view.folder.borrow().as_ref().map(DriveEntry::folder) else {
                    break;
                };
                let Some(path) = view.queue.borrow_mut().pop_front() else {
                    break;
                };
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                view.show_upload(&name, 0);
                let events = library.context.backend.upload_to_library(&folder, &path);
                let mut outcome = Err(gettext("the upload stopped"));
                while let Ok(event) = events.recv().await {
                    match event {
                        UploadEvent::Progress(percent) => view.show_upload(&name, percent),
                        UploadEvent::Done(done) => {
                            outcome = done;
                            break;
                        }
                    }
                }
                match outcome {
                    Ok(()) => library.reload_all(),
                    Err(reason) => {
                        log::warn!("upload failed: {reason}");
                        library.toast(&tr!(
                            "Could not upload \u{201c}{name}\u{201d}: {reason}",
                            name = name,
                            reason = reason,
                        ));
                    }
                }
            }
            view.queue.borrow_mut().clear();
            view.uploading.set(false);
            view.upload.set_visible(false);
        });
    }
}

/// Asks for a file's or folder's name; `done` gets one that SharePoint takes.
fn ask_name(
    parent: &impl IsA<gtk::Widget>,
    heading: &str,
    placeholder: &str,
    old: &str,
    label: &str,
    done: impl Fn(&str) + 'static,
) {
    let name = gtk::Entry::builder()
        .placeholder_text(placeholder)
        .text(old)
        .activates_default(true)
        .build();
    let dialog = adw::AlertDialog::new(Some(heading), None);
    let reason = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["caption", "dimmed"])
        .visible(false)
        .build();
    let extra = gtk::Box::new(gtk::Orientation::Vertical, 6);
    extra.append(&name);
    extra.append(&reason);
    dialog.set_extra_child(Some(&extra));
    dialog.add_responses(&[("cancel", &gettext("Cancel")), ("done", label)]);
    dialog.set_response_appearance("done", adw::ResponseAppearance::Suggested);
    dialog.set_response_enabled("done", files::folder_name_problem(old).is_none());
    dialog.set_default_response(Some("done"));
    dialog.set_close_response("cancel");
    {
        let dialog = dialog.downgrade();
        name.connect_changed(move |name| {
            let problem = files::folder_name_problem(&name.text());
            if let Some(dialog) = dialog.upgrade() {
                dialog.set_response_enabled("done", problem.is_none());
            }
            // Nothing typed yet is not an error to point out.
            let shown = problem.filter(|_| !name.text().is_empty());
            reason.set_label(shown.as_deref().unwrap_or_default());
            reason.set_visible(shown.is_some());
            name.set_css_classes(if shown.is_some() { &["error"] } else { &[] });
        });
    }
    dialog.set_focus(Some(&name));
    dialog.connect_response(Some("done"), move |_, _| done(&name.text()));
    dialog.present(Some(parent));
}

/// A folder's menu: Open in Browser and Copy Link.
fn folder_menu(row: &adw::ActionRow, url: &str) -> gtk::MenuButton {
    let actions = gio::SimpleActionGroup::new();
    let browser = gio::SimpleAction::new("open-in-browser", None);
    {
        let (url, row) = (url.to_owned(), row.downgrade());
        browser.connect_activate(move |_, _| {
            if let Some(row) = row.upgrade() {
                super::files::open_in_browser(&row, &url);
            }
        });
    }
    let copy = gio::SimpleAction::new("copy-link", None);
    {
        let (url, row) = (url.to_owned(), row.downgrade());
        copy.connect_activate(move |_, _| {
            if let Some(row) = row.upgrade() {
                row.clipboard().set_text(&url);
            }
        });
    }
    actions.add_action(&browser);
    actions.add_action(&copy);
    row.insert_action_group("item", Some(&actions));
    let menu = gio::Menu::new();
    menu.append(
        Some(gettext("Open in Browser").as_str()),
        Some("item.open-in-browser"),
    );
    menu.append(Some(gettext("Copy Link").as_str()), Some("item.copy-link"));
    gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text(gettext("More Options"))
        .valign(gtk::Align::Center)
        .menu_model(&menu)
        .css_classes(["flat", "circular"])
        .build()
}

/// The Shared dialog of a channel: "In Library" with the channel's folder, and "In Messages"
/// with the files and links of its posts, as a chat's dialog shows them. One search narrows
/// both.
pub fn show(context: &Ctx, parent: &impl IsA<gtk::Widget>, target: &super::Target) {
    let title = tr!("Shared in {name}", name = target.title);
    let navigation = adw::NavigationView::new();
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&navigation));
    let library = Rc::new(Library {
        context: context.clone(),
        channel_id: target.id.clone(),
        navigation: navigation.clone(),
        toasts: toasts.clone(),
        pages: RefCell::default(),
    });
    let root = FolderView::new(&library, None);
    let (filter, messages) = super::files::shared_in_messages(context, target, &root.search.entry);
    root.search.down_into(&messages);

    let scope = adw::ToggleGroup::new();
    scope.add(
        adw::Toggle::builder()
            .name("library")
            .label(gettext("In Library"))
            .build(),
    );
    scope.add(
        adw::Toggle::builder()
            .name("messages")
            .label(gettext("In Messages"))
            .build(),
    );
    scope.set_active_name(Some("library"));
    let header = adw::HeaderBar::builder().title_widget(&scope).build();
    header.pack_start(&root.search.button);

    filter.set_margin_top(6);
    messages.set_vexpand(true);
    let in_messages = gtk::Box::new(gtk::Orientation::Vertical, 0);
    in_messages.append(&filter);
    in_messages.append(&messages);
    let pages = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .build();
    pages.add_named(&root.content, Some("library"));
    pages.add_named(&in_messages, Some("messages"));

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&root.search.bar);
    toolbar.set_content(Some(&pages));
    toolbar.add_bottom_bar(&root.actions);
    root.search.capture_keys(&toolbar);
    {
        // The switch is inside the toolbar: it holds it and the pages weakly.
        let (toolbar, pages, root) = (toolbar.downgrade(), pages.downgrade(), Rc::downgrade(&root));
        scope.connect_active_name_notify(move |scope| {
            let library = scope.active_name().as_deref() != Some("messages");
            if let Some(pages) = pages.upgrade() {
                pages.set_visible_child_name(if library { "library" } else { "messages" });
            }
            if let Some(toolbar) = toolbar.upgrade() {
                toolbar.set_reveal_bottom_bars(library);
            }
            if let Some(root) = root.upgrade() {
                root.search.set_placeholder(&if library {
                    search_folder()
                } else {
                    super::files::search_shared()
                });
            }
        });
    }

    let page = adw::NavigationPage::builder()
        .title(&title)
        .tag("library")
        .child(&toolbar)
        .build();
    library
        .pages
        .borrow_mut()
        .push((page.clone(), root.clone()));
    navigation.add(&page);
    {
        let library = Rc::downgrade(&library);
        navigation.connect_popped(move |_, page| {
            if let Some(library) = library.upgrade() {
                library.popped(page);
            }
        });
    }
    root.load(false);

    let dialog = adw::Dialog::builder()
        .title(&title)
        .content_width(super::files::SHARED_WIDTH)
        .content_height(super::files::SHARED_HEIGHT)
        .child(&toasts)
        .build();
    {
        let library = Rc::downgrade(&library);
        super::files::search_shortcut(&dialog, move || {
            if let Some(library) = library.upgrade() {
                library.start_search();
            }
        });
    }
    // The dialog owns the library: its folders go when it closes.
    dialog.connect_closed(move |_| library.pages.borrow_mut().clear());
    dialog.present(Some(parent));
}
