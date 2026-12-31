//! Messages that Teams sends later by itself (`teams_core::scheduled`): they are kept on the
//! server, so every client shows them. The demo keeps its own in memory.

use std::sync::{Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, Utc};
use teams_core::ScheduledDraft;

use super::{Backend, Body, Command};
use crate::i18n::gettext;

/// One message waiting for its time.
#[derive(Debug, Clone)]
pub struct Scheduled {
    pub id: String,
    pub send_at: DateTime<Utc>,
    pub body: Body,
    /// Teams tried at its time and could not send it.
    pub failed: bool,
    draft: Option<ScheduledDraft>,
    conversation_id: String,
}

/// What came of sending one now or deleting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Made,
    /// Its time passed while the list was open: Teams sends it by itself, or tried to.
    TooLate,
}

fn demo_state() -> MutexGuard<'static, Vec<Scheduled>> {
    static STATE: Mutex<Vec<Scheduled>> = Mutex::new(Vec::new());
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failed(error: &teams_core::Error) -> String {
    super::live::shorten(&error.to_string())
}

fn stopped() -> String {
    gettext("The change could not be confirmed.")
}

/// Whether a draft of the server belongs to the chat or channel: a channel reply's thread has the
/// post behind the channel's id.
fn belongs(inner_thread_id: &str, conversation_id: &str) -> bool {
    inner_thread_id
        .split_once(";messageid=")
        .map_or(inner_thread_id, |(channel, _)| channel)
        == conversation_id
}

/// Past its time without a failure it was sent, also while Teams' list still has it (Rusty Teams'
/// `is_due`): it must not be offered to be sent again.
fn is_gone(failed: bool, send_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    !failed && send_at <= now
}

impl Backend {
    pub async fn schedule(
        &self,
        conversation_id: &str,
        body: Body,
        send_at: DateTime<Utc>,
    ) -> Result<(), String> {
        if self.demo {
            let mut state = demo_state();
            let id = format!("demo-scheduled-{}", free_number(&state));
            state.push(Scheduled {
                id,
                send_at,
                body,
                failed: false,
                draft: None,
                conversation_id: conversation_id.to_owned(),
            });
            return Ok(());
        }
        let engine = self.live_engine()?;
        let conversation_id = conversation_id.to_owned();
        crate::runtime::run(async move {
            engine
                .schedule_message(&conversation_id, None, &body.html, &body.mentions, send_at)
                .await
                .map(|_| ())
                .map_err(|error| failed(&error))
        })
        .await
        .unwrap_or_else(|| Err(stopped()))
    }

    /// The conversation's scheduled messages, soonest first.
    pub async fn scheduled(&self, conversation_id: &str) -> Result<Vec<Scheduled>, String> {
        let now = Utc::now();
        let mut waiting: Vec<Scheduled> = if self.demo {
            self.send_due_in_demo(now);
            demo_state()
                .iter()
                .filter(|one| one.conversation_id == conversation_id)
                .cloned()
                .collect()
        } else {
            let engine = self.live_engine()?;
            let drafts = crate::runtime::run(async move {
                engine
                    .scheduled_messages()
                    .await
                    .map_err(|error| failed(&error))
            })
            .await
            .unwrap_or_else(|| Err(stopped()))?;
            drafts
                .into_iter()
                .filter(|draft| belongs(&draft.inner_thread_id, conversation_id))
                .map(|draft| Scheduled {
                    id: draft.id.clone(),
                    send_at: draft.send_at,
                    body: Body {
                        html: draft.html.clone(),
                        ..Body::default()
                    },
                    failed: draft.delivery_state.is_some(),
                    draft: Some(draft),
                    conversation_id: conversation_id.to_owned(),
                })
                .collect()
        };
        waiting.retain(|one| !is_gone(one.failed, one.send_at, now));
        waiting.sort_by_key(|one| one.send_at);
        Ok(waiting)
    }

    /// What Teams' server does by itself.
    fn send_due_in_demo(&self, now: DateTime<Utc>) {
        let (due, waiting) = std::mem::take(&mut *demo_state())
            .into_iter()
            .partition(|one: &Scheduled| one.send_at <= now);
        *demo_state() = waiting;
        for message in due {
            self.send(Command::Send {
                conversation_id: message.conversation_id,
                body: message.body,
                thread_root_id: None,
                quote_ids: Vec::new(),
                share_in_main: false,
                files: Vec::new(),
            });
        }
    }

    pub async fn cancel_scheduled(&self, message: &Scheduled) -> Result<Change, String> {
        if is_gone(message.failed, message.send_at, Utc::now()) {
            return Ok(Change::TooLate);
        }
        if self.demo {
            demo_state().retain(|one| one.id != message.id);
            return Ok(Change::Made);
        }
        let engine = self.live_engine()?;
        let id = message.id.clone();
        crate::runtime::run(async move {
            engine
                .cancel_scheduled(&id)
                .await
                .map(|_| Change::Made)
                .map_err(|error| failed(&error))
        })
        .await
        .unwrap_or_else(|| Err(stopped()))
    }

    /// Posts it now and takes the scheduled one away.
    pub async fn send_scheduled_now(&self, message: &Scheduled) -> Result<Change, String> {
        if is_gone(message.failed, message.send_at, Utc::now()) {
            return Ok(Change::TooLate);
        }
        let Some(draft) = message.draft.clone() else {
            if self.cancel_scheduled(message).await? == Change::TooLate {
                return Ok(Change::TooLate);
            }
            self.send(Command::Send {
                conversation_id: message.conversation_id.clone(),
                body: message.body.clone(),
                thread_root_id: None,
                quote_ids: Vec::new(),
                share_in_main: false,
                files: Vec::new(),
            });
            return Ok(Change::Made);
        };
        let engine = self.live_engine()?;
        crate::runtime::run(async move {
            engine
                .send_scheduled_as_stored(&draft)
                .await
                .map(|_| Change::Made)
                .map_err(|error| failed(&error))
        })
        .await
        .unwrap_or_else(|| Err(stopped()))
    }
}

/// A number no message in the list has.
fn free_number(state: &[Scheduled]) -> usize {
    (0..)
        .find(|number| {
            let id = format!("demo-scheduled-{number}");
            state.iter().all(|one| one.id != id)
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_past_its_time_shows_only_when_it_failed() {
        let now = Utc::now();
        let past = now - chrono::Duration::minutes(1);
        assert!(is_gone(false, past, now));
        assert!(!is_gone(true, past, now));
        assert!(!is_gone(false, now + chrono::Duration::minutes(1), now));
    }

    #[test]
    fn a_list_left_open_past_the_time_neither_sends_again_nor_deletes() {
        let (backend, _events) =
            super::super::demo::start(&Default::default(), crate::account::TeamsContext::Work)
                .unwrap();
        crate::runtime::runtime().block_on(async {
            let chat = "scheduled-test";
            let at = Utc::now() + chrono::Duration::hours(1);
            backend.schedule(chat, Body::default(), at).await.unwrap();
            let waiting = backend.scheduled(chat).await.unwrap();
            let mut late = waiting[0].clone();
            late.send_at = Utc::now() - chrono::Duration::seconds(1);
            assert_eq!(backend.send_scheduled_now(&late).await, Ok(Change::TooLate));
            assert_eq!(backend.cancel_scheduled(&late).await, Ok(Change::TooLate));
            assert_eq!(backend.scheduled(chat).await.unwrap().len(), 1);
            // One that failed at its time can still go.
            late.failed = true;
            assert_eq!(backend.cancel_scheduled(&late).await, Ok(Change::Made));
            assert!(backend.scheduled(chat).await.unwrap().is_empty());
        });
    }

    #[test]
    fn a_draft_belongs_to_its_chat_or_channel() {
        assert!(belongs("19:a@thread.v2", "19:a@thread.v2"));
        assert!(belongs(
            "19:c@thread.tacv2;messageid=17",
            "19:c@thread.tacv2"
        ));
        assert!(!belongs("19:ab@thread.v2", "19:a@thread.v2"));
    }
}
