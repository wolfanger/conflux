//! A channel's files, its SharePoint library, after Rusty Teams
//! (`crates/app/src/views/conversation/shared.rs` over `crates/core/src/library.rs`): the
//! channel's folder, a folder's entries, New folder, Upload with its progress, and downloads like
//! those of file cards. The demo's libraries are made up and kept in memory (`demo::library`).

use crate::i18n::gettext;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use teams_core::{DriveEntry, DriveFolder, LibraryFile};

use super::{Backend, DownloadEvent, Engine, demo, demo_download, finish_part, part_file};

/// How an upload into a library goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadEvent {
    Progress(u8),
    Done(Result<(), String>),
}

fn stopped() -> String {
    gettext("The request stopped")
}
const DEMO_UPLOAD_STEPS: u8 = 10;
const DEMO_UPLOAD_STEP: Duration = Duration::from_millis(120);

impl Backend {
    /// The channel's folder in its team's library.
    pub async fn library_root(&self, channel_id: &str) -> Result<DriveEntry, String> {
        if self.demo {
            let name = self
                .store
                .channel(channel_id)
                .ok()
                .flatten()
                .map(|channel| channel.name)
                .unwrap_or_default();
            return Ok(demo::library::root(channel_id, &name));
        }
        let engine = self.live_engine()?;
        let channel_id = channel_id.to_owned();
        crate::runtime::run(async move {
            engine
                .channel_library_root(&channel_id)
                .await
                .map_err(|error| failed(&error))
        })
        .await
        .unwrap_or_else(|| Err(stopped()))
    }

    /// A folder's folders and files, unsorted.
    pub async fn library_children(&self, folder: &DriveFolder) -> Result<Vec<DriveEntry>, String> {
        if self.demo {
            return Ok(demo::library::children(&folder.item_id));
        }
        let engine = self.live_engine()?;
        let folder = folder.clone();
        crate::runtime::run(async move {
            engine
                .library_children(&folder)
                .await
                .map_err(|error| failed(&error))
        })
        .await
        .unwrap_or_else(|| Err(stopped()))
    }

    /// A new folder; a taken name gets a number, as SharePoint does.
    pub async fn create_library_folder(
        &self,
        parent: &DriveFolder,
        name: &str,
    ) -> Result<DriveEntry, String> {
        if let Some(problem) = crate::files::folder_name_problem(name) {
            return Err(problem.to_owned());
        }
        if self.demo {
            return Ok(demo::library::create_folder(&parent.item_id, name));
        }
        let engine = self.live_engine()?;
        let (parent, name) = (parent.clone(), name.to_owned());
        crate::runtime::run(async move {
            engine
                .create_library_folder(&parent, &name, true)
                .await
                .map_err(|error| failed(&error))
        })
        .await
        .unwrap_or_else(|| Err(stopped()))
    }

    /// A file's versions, newest first.
    pub async fn library_versions(
        &self,
        file: &DriveEntry,
    ) -> Result<Vec<graph::DriveItemVersion>, String> {
        if self.demo {
            return Ok(demo::library::versions(file));
        }
        let engine = self.live_engine()?;
        let file = file.clone();
        crate::runtime::run(async move {
            engine
                .library_item_versions(&file)
                .await
                .map_err(|error| failed(&error))
        })
        .await
        .unwrap_or_else(|| Err(stopped()))
    }

    /// Makes a new current version with the contents of an older one.
    pub async fn restore_library_version(
        &self,
        parent: &DriveFolder,
        file: &DriveEntry,
        version_id: &str,
    ) -> Result<(), String> {
        if self.demo {
            demo::library::restore(file, version_id);
            return Ok(());
        }
        let engine = self.live_engine()?;
        let (parent, file, version_id) = (parent.clone(), file.clone(), version_id.to_owned());
        crate::runtime::run(async move {
            engine
                .restore_library_item_version(&parent, &file, &version_id)
                .await
                .map_err(|error| {
                    log::warn!("library version not restored: {error}");
                    change_problem(&error)
                })
        })
        .await
        .unwrap_or_else(|| Err(unconfirmed()))
    }

    /// Renames a file or folder, or moves it to the recycle bin without a `name`.
    pub async fn change_library_item(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        name: Option<&str>,
    ) -> Result<(), String> {
        if let Some(problem) = name.and_then(crate::files::folder_name_problem) {
            return Err(problem);
        }
        if self.demo {
            return match demo::library::change(&parent.item_id, &entry.id, name) {
                true => Ok(()),
                false => Err(name_taken()),
            };
        }
        let engine = self.live_engine()?;
        let (parent, entry) = (parent.clone(), entry.clone());
        let name = name.map(str::to_owned);
        crate::runtime::run(async move {
            engine
                .change_library_item(&parent, &entry, name.as_deref())
                .await
                .map_err(|error| {
                    log::warn!("library item not changed: {error}");
                    change_problem(&error)
                })
        })
        .await
        .unwrap_or_else(|| Err(unconfirmed()))
    }

    /// Uploads a file into the folder, telling how far it got.
    pub fn upload_to_library(
        &self,
        folder: &DriveFolder,
        path: &Path,
    ) -> async_channel::Receiver<UploadEvent> {
        let (sender, receiver) = async_channel::unbounded();
        let (folder, path, demo) = (folder.clone(), path.to_owned(), self.demo);
        let engine = self.live_engine();
        crate::runtime::spawn(async move {
            let outcome = match (demo, engine) {
                (true, _) => demo_upload(&folder, &path, &sender).await,
                (false, Ok(engine)) => upload(&engine, &folder, &path, &sender).await,
                (false, Err(error)) => Err(error),
            };
            let _ = sender.send(UploadEvent::Done(outcome)).await;
        });
        receiver
    }

    /// Downloads a library file into the downloads folder, like a file card's download. The
    /// listing's download link is used while it is fresh (`listed_at`).
    pub fn download_library(
        &self,
        entry: &DriveEntry,
        listed_at: Option<SystemTime>,
    ) -> async_channel::Receiver<DownloadEvent> {
        self.download_library_to(entry, listed_at, self.downloads_directory())
    }

    /// Like [`Self::download_library`], into `directory`.
    pub fn download_library_to(
        &self,
        entry: &DriveEntry,
        listed_at: Option<SystemTime>,
        directory: std::path::PathBuf,
    ) -> async_channel::Receiver<DownloadEvent> {
        let (sender, receiver) = async_channel::unbounded();
        let file = crate::files::library_file(entry, listed_at, SystemTime::now());
        let (demo, engine) = (self.demo, self.live_engine());
        crate::runtime::spawn(async move {
            let outcome = match (demo, engine) {
                (true, _) => demo_download(&directory, &file.name, &sender).await,
                (false, Ok(engine)) => save(&engine, &file, &directory, &sender).await,
                (false, Err(error)) => Err(error),
            };
            let _ = sender.send(DownloadEvent::Done(outcome)).await;
        });
        receiver
    }
}

/// The error, short enough for a toast or the failure page.
fn failed(error: &dyn std::fmt::Display) -> String {
    super::live::shorten(&error.to_string())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned())
}

/// Uploads read the whole file and Graph takes it in base64 chunks: very large files are out.
const MAX_UPLOAD_BYTES: u64 = 250 * 1024 * 1024;

async fn check_size(path: &Path) -> Result<(), String> {
    let size = tokio::fs::metadata(path)
        .await
        .map_err(|error| failed(&error))?
        .len();
    if size > MAX_UPLOAD_BYTES {
        return Err(gettext(
            "Files over 250 MB can't be uploaded here yet; use Open in Browser",
        ));
    }
    Ok(())
}

async fn upload(
    engine: &Engine,
    folder: &DriveFolder,
    path: &Path,
    events: &async_channel::Sender<UploadEvent>,
) -> Result<(), String> {
    check_size(path).await?;
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|error| failed(&error))?;
    let progress = {
        let events = events.clone();
        move |percent| {
            let _ = events.try_send(UploadEvent::Progress(percent));
        }
    };
    engine
        .upload_to_library(folder, &file_name(path), &bytes, true, progress)
        .await
        .map(|_| ())
        .map_err(|error| failed(&error))
}

fn name_taken() -> String {
    gettext("The name is already in use or the change conflicts with another operation.")
}

/// The change may or may not have happened.
fn unconfirmed() -> String {
    gettext(
        "The library change could not be confirmed. Check the original folder and, if deleting, the recycle bin before retrying.",
    )
}

/// Why a file was not renamed or deleted, as Rusty Teams' `library_mutation_error_key`.
fn change_problem(error: &teams_core::Error) -> String {
    let teams_core::Error::Graph(error) = error else {
        return gettext("The library change could not be completed.");
    };
    let changed =
        || gettext("The item has changed or cannot be modified safely. Refresh the folder.");
    match error {
        graph::Error::Session(session::Error::WriteInterrupted(_))
        | graph::Error::LibraryMutationUnconfirmed => unconfirmed(),
        graph::Error::LibraryItemChanged => changed(),
        graph::Error::LibraryNameTaken => name_taken(),
        graph::Error::Session(session::Error::Api { status, body, .. }) => {
            let code = body
                .pointer("/error/code")
                .and_then(serde_json::Value::as_str);
            match (*status, code) {
                (0 | 408 | 500..=599, _) => unconfirmed(),
                (423, _) | (_, Some("resourceLocked" | "locked")) => {
                    gettext("The item is locked. Close it or try again later.")
                }
                (401 | 403, _) | (_, Some("accessDenied")) => {
                    gettext("You do not have permission to change this item.")
                }
                (404 | 412, _) => changed(),
                (409, _) => name_taken(),
                _ => gettext("The library change could not be completed."),
            }
        }
        _ => gettext("The library change could not be completed."),
    }
}

/// The demo pretends to upload, then lists the file.
async fn demo_upload(
    folder: &DriveFolder,
    path: &Path,
    events: &async_channel::Sender<UploadEvent>,
) -> Result<(), String> {
    check_size(path).await?;
    let size = tokio::fs::metadata(path)
        .await
        .map_err(|error| failed(&error))?
        .len();
    let _ = events.send(UploadEvent::Progress(0)).await;
    for step in 1..=DEMO_UPLOAD_STEPS {
        tokio::time::sleep(DEMO_UPLOAD_STEP).await;
        let percent = (u16::from(step) * 100 / u16::from(DEMO_UPLOAD_STEPS)) as u8;
        let _ = events.send(UploadEvent::Progress(percent)).await;
    }
    demo::library::add_file(&folder.item_id, &file_name(path), size);
    Ok(())
}

async fn save(
    engine: &Engine,
    file: &LibraryFile,
    directory: &Path,
    events: &async_channel::Sender<DownloadEvent>,
) -> Result<PathBuf, String> {
    use std::io::Write;
    let mut part = part_file(directory, &file.name)?;
    {
        let target = part.as_file_mut();
        let progress = |percent| {
            let _ = events.try_send(DownloadEvent::Progress(percent));
        };
        engine
            .download_library_file(file, |bytes| target.write_all(bytes), progress)
            .await
            .map_err(|error| failed(&error))?;
    }
    finish_part(part, directory, &file.name)
}
