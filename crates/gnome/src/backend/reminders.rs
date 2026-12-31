//! Message reminders (`crate::reminders`): Teams keeps them in the account, the local table keeps
//! the list across restarts and remembers which notifications were shown.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use store::ReminderRecord;
use teams_core::ReminderChange;

use super::Backend;
use crate::i18n::gettext;

/// How long Teams' list may still miss a change made here (Rusty Teams' `FEED_SETTLE`).
const SETTLE: Duration = Duration::from_secs(30);

static WRITTEN: Mutex<Option<Instant>> = Mutex::new(None);

fn written() -> Option<Instant> {
    *WRITTEN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failed(error: &impl std::fmt::Display) -> String {
    super::live::shorten(&error.to_string())
}

impl Backend {
    /// The open reminders, soonest first.
    pub fn reminders(&self) -> Vec<ReminderRecord> {
        self.store.reminders().unwrap_or_else(|error| {
            log::warn!("reminders not read: {error}");
            Vec::new()
        })
    }

    pub fn has_reminder(&self, message_id: &str) -> bool {
        self.reminders()
            .iter()
            .any(|one| one.message_id == message_id)
    }

    /// Adds the reminder, or moves the one the message has.
    pub async fn set_reminder(&self, record: ReminderRecord) -> Result<(), String> {
        self.write_reminder(&record, ReminderChange::Due(record.remind_at))
            .await?;
        self.store
            .save_reminder(&record)
            .map_err(|error| failed(&error))
    }

    /// Complete, or removed.
    pub async fn end_reminder(
        &self,
        conversation_id: &str,
        message_id: &str,
        complete: bool,
    ) -> Result<(), String> {
        let known = self
            .reminders()
            .into_iter()
            .find(|one| one.conversation_id == conversation_id && one.message_id == message_id);
        let Some(record) = known else {
            return Ok(());
        };
        let change = if complete {
            ReminderChange::Complete
        } else {
            ReminderChange::Delete
        };
        self.write_reminder(&record, change).await?;
        self.store
            .delete_reminder(conversation_id, message_id)
            .map_err(|error| failed(&error))
    }

    async fn write_reminder(
        &self,
        record: &ReminderRecord,
        change: ReminderChange,
    ) -> Result<(), String> {
        if self.demo {
            return Ok(());
        }
        let engine = self.live_engine()?;
        let record = record.clone();
        let outcome = crate::runtime::run(async move {
            engine
                .write_message_reminder(
                    &record.conversation_id,
                    &record.message_id,
                    record.root_id.as_deref(),
                    change,
                )
                .await
                .map_err(|error| failed(&error))
        })
        .await
        .unwrap_or_else(|| Err(gettext("The change could not be confirmed.")));
        *WRITTEN.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        outcome
    }

    /// Takes over Teams' list; the completed ones are returned, they are not kept.
    pub async fn sync_reminders(&self) -> Result<Vec<ReminderRecord>, String> {
        if self.demo {
            return Ok(Vec::new());
        }
        let engine = self.live_engine()?;
        let asked = Instant::now();
        let listed = crate::runtime::run(async move {
            engine
                .list_message_reminders()
                .await
                .map_err(|error| failed(&error))
        })
        .await
        .unwrap_or_else(|| Err(gettext("The change could not be confirmed.")))?;
        let (open, completed) = crate::reminders::synced(&self.reminders(), listed, Utc::now());
        // The list may be older than a change made here.
        if written().is_none_or(|at| at < asked && at.elapsed() >= SETTLE) {
            self.store
                .replace_reminders(&open)
                .map_err(|error| failed(&error))?;
        }
        Ok(completed)
    }

    /// What came due and was not shown yet, marked as shown.
    pub fn take_due_reminders(&self, now: DateTime<Utc>) -> Vec<ReminderRecord> {
        let mut due = self.reminders();
        due.retain(|one| !one.notified && one.remind_at <= now);
        for one in &mut due {
            one.notified = true;
            if let Err(error) = self.store.save_reminder(one) {
                log::warn!("reminder not marked as shown: {error}");
            }
        }
        due
    }
}
