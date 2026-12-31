//! A meeting chat's Recap: its recordings, a recording's details and transcript, who attended,
//! deleting a recording, and saving it or its transcript. Through `chatsvc::Recap`, as Rusty
//! Teams' `crates/app/src/views/conversation/recap.rs`; the demo's come from
//! `crate::recap::demo`.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;

use chatsvc::{Attendance, Occurrence, Recap, RecordingDetails, TranscriptFormat, TranscriptTurn};
use chrono::Utc;

use super::{Backend, DownloadEvent, Engine};
use crate::i18n::gettext;
use crate::recap::{RecordingsKey, demo};

fn failed() -> String {
    gettext("The request did not finish")
}

/// The files Recap downloads are writing, in every Recap dialog: a second download to one of
/// them fails instead of writing into it, and the first one's cleanup cannot remove the
/// second one's file.
static SAVING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// What a Recap download saves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecapFile {
    Recording,
    Transcript(TranscriptFormat),
}

impl Backend {
    /// The cached recording events of a meeting chat, which say when it must be listed again.
    pub fn recording_events(&self, chat_id: &str) -> Option<RecordingsKey> {
        if self.demo {
            return Some((0, None, 0));
        }
        self.store.recording_events(chat_id).ok()
    }

    /// The chat's recordings, newest first, without deleted ones. Walks the chat's messages.
    pub async fn recap_occurrences(&self, chat_id: &str) -> Result<Vec<Occurrence>, String> {
        if self.demo {
            return Ok(demo::occurrences(chat_id, Utc::now()));
        }
        let engine = self.live_engine()?;
        let chat_id = chat_id.to_owned();
        crate::runtime::run(async move {
            Recap::new(engine.remote().session())
                .occurrences(&chat_id)
                .await
                .map_err(|error| error.to_string())
        })
        .await
        .unwrap_or_else(|| Err(failed()))
    }

    /// A recording's details and its transcript (empty when it has none).
    pub async fn recap_recording(
        &self,
        occurrence: &Occurrence,
    ) -> Result<(RecordingDetails, Vec<TranscriptTurn>), String> {
        if self.demo {
            return Ok((demo::details(occurrence, Utc::now()), demo::transcript()));
        }
        let engine = self.live_engine()?;
        let occurrence = occurrence.clone();
        crate::runtime::run(async move {
            let recap = Recap::new(engine.remote().session());
            let details = recap
                .details(&occurrence)
                .await
                .map_err(|error| error.to_string())?;
            let transcript = recap.transcript(&details).await.unwrap_or_default();
            Ok((details, transcript))
        })
        .await
        .unwrap_or_else(|| Err(failed()))
    }

    /// Who attended the chat's meeting, or that the organization turned the reports off.
    pub async fn recap_attendance(
        &self,
        chat_id: &str,
        occurrence: &Occurrence,
    ) -> Result<Attendance, String> {
        if self.demo {
            return Ok(demo::attendance(occurrence, Utc::now()));
        }
        let engine = self.live_engine()?;
        let (chat_id, held_at) = (chat_id.to_owned(), occurrence.started_at);
        crate::runtime::run(async move {
            Recap::new(engine.remote().session())
                .attendance(&chat_id, held_at)
                .await
                .map_err(|error| error.to_string())
        })
        .await
        .unwrap_or_else(|| Err(failed()))
    }

    /// Deletes the recording for everyone (the organizer's).
    pub async fn delete_recording(&self, details: &RecordingDetails) -> Result<(), String> {
        if self.demo {
            return Ok(());
        }
        let engine = self.live_engine()?;
        let details = details.clone();
        crate::runtime::run(async move {
            Recap::new(engine.remote().session())
                .delete_recording(&details)
                .await
                .map_err(|error| error.to_string())
        })
        .await
        .unwrap_or_else(|| Err(failed()))
    }

    /// Saves the recording or its transcript to `target`, with the recording's progress.
    pub fn save_recap(
        &self,
        file: RecapFile,
        occurrence: &Occurrence,
        details: &RecordingDetails,
        target: PathBuf,
    ) -> async_channel::Receiver<DownloadEvent> {
        let (sender, receiver) = async_channel::unbounded();
        if self.demo {
            let outcome = std::fs::write(&target, demo::FILE_BYTES)
                .map(|_| target)
                .map_err(|error| error.to_string());
            let _ = sender.try_send(DownloadEvent::Done(outcome));
            return receiver;
        }
        let engine = match self.live_engine() {
            Ok(engine) => engine,
            Err(error) => {
                let _ = sender.try_send(DownloadEvent::Done(Err(error)));
                return receiver;
            }
        };
        {
            let mut saving = SAVING.lock().expect("recap saves");
            if saving.contains(&target) {
                let in_use = gettext("Another download is saving this file");
                let _ = sender.try_send(DownloadEvent::Done(Err(in_use)));
                return receiver;
            }
            saving.push(target.clone());
        }
        let (url, details) = (occurrence.recording_url.clone(), details.clone());
        crate::runtime::spawn(async move {
            let outcome = save(&engine, file, &url, &details, target.clone(), &sender).await;
            SAVING
                .lock()
                .expect("recap saves")
                .retain(|path| *path != target);
            let _ = sender.send(DownloadEvent::Done(outcome)).await;
        });
        receiver
    }
}

async fn save(
    engine: &Engine,
    file: RecapFile,
    recording_url: &str,
    details: &RecordingDetails,
    target: PathBuf,
    events: &async_channel::Sender<DownloadEvent>,
) -> Result<PathBuf, String> {
    match file {
        RecapFile::Transcript(format) => {
            let bytes = Recap::new(engine.remote().session())
                .transcript_file(details, format)
                .await
                .map_err(|error| error.to_string())?;
            let mut output = std::fs::File::create(&target).map_err(|error| error.to_string())?;
            if let Err(error) = output.write_all(&bytes) {
                drop(output);
                let _ = std::fs::remove_file(&target);
                return Err(error.to_string());
            }
        }
        RecapFile::Recording => {
            let mut output = std::fs::File::create(&target).map_err(|error| error.to_string())?;
            let progress = |percent| {
                let _ = events.try_send(DownloadEvent::Progress(percent));
            };
            // The Recap closed: nobody follows the download any more, so it stops.
            let write = |bytes: &[u8]| {
                if events.is_closed() {
                    return Err(std::io::Error::other("the Recap was closed"));
                }
                output.write_all(bytes)
            };
            let result = engine.download_file(recording_url, write, progress).await;
            if let Err(error) = result {
                drop(output);
                let _ = std::fs::remove_file(&target);
                return Err(error.to_string());
            }
        }
    }
    Ok(target)
}
