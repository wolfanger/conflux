//! Keeps an org that is not open in the window live, as Rusty Teams'
//! `crates/app-state/src/org_watch.rs` does: its own realtime socket, a count of chats with new
//! messages from someone else, and the sign that it needs a new sign-in. Desktop notifications
//! for other orgs are not ported.

use std::collections::HashMap;
use std::time::Duration;

use chatsvc::{ChatListing, Conversations, EventKind, Realtime, RealtimeConfig, RealtimeEvent};
use serde_json::Value;
use session::Session;

use super::{Event, EventSender};

const RETRY: Duration = Duration::from_secs(30);
/// When the org refuses to renew the session (multi-factor sign-in, revoked consent), the wait
/// doubles up to this.
const REFUSED_RETRY_MAX: Duration = Duration::from_secs(30 * 60);
/// Chats only, like the default Teams settings for other orgs; channel posts and system threads
/// stay quiet.
const CHANNEL_SUFFIX: &str = "@thread.tacv2";
const SYSTEM_PREFIX: &str = "48:";
const MESSAGE_TYPES: [&str; 2] = ["RichText/Html", "Text"];

pub(super) async fn watch(
    session: Session,
    org_id: String,
    me: Option<String>,
    events: EventSender,
) {
    let me = match me {
        Some(me) => Some(me.to_ascii_lowercase()),
        None => own_object_id(&session).await,
    };
    let listing = ChatListing::new(&session);
    let conversations = Conversations::new(&session);
    let mut muted: HashMap<String, bool> = HashMap::new();
    let mut refused_in_a_row = 0u32;
    loop {
        match Realtime::start_with(&session, RealtimeConfig::default()).await {
            Ok(mut realtime) => {
                if std::mem::take(&mut refused_in_a_row) > 0
                    && events
                        .send(Event::OrgSignIn {
                            org_id: org_id.clone(),
                            needed: false,
                        })
                        .await
                        .is_err()
                {
                    return;
                }
                while let Some(event) = realtime.recv().await {
                    let RealtimeEvent::Message(event) = event else {
                        continue;
                    };
                    let (EventKind::NewMessage, Some(conversation_id), Some(message_id)) =
                        (event.kind, event.conversation_id, event.message_id)
                    else {
                        continue;
                    };
                    if !is_chat(&conversation_id) {
                        continue;
                    }
                    if !muted.contains_key(&conversation_id)
                        && let Ok(states) = conversations.conversation_states().await
                    {
                        muted.extend(states.into_iter().map(|state| (state.id, state.muted)));
                    }
                    if muted.get(&conversation_id).copied().unwrap_or(false) {
                        continue;
                    }
                    let Ok(message) = listing.message(&conversation_id, &message_id).await else {
                        continue;
                    };
                    if counts(&message, me.as_deref())
                        && events
                            .send(Event::OrgMessage {
                                org_id: org_id.clone(),
                                conversation_id,
                            })
                            .await
                            .is_err()
                    {
                        return;
                    }
                }
            }
            Err(error) => {
                let refused =
                    matches!(&error, chatsvc::Error::Session(inner) if inner.refresh_refused());
                if refused {
                    refused_in_a_row += 1;
                    if refused_in_a_row == 1
                        && events
                            .send(Event::OrgSignIn {
                                org_id: org_id.clone(),
                                needed: true,
                            })
                            .await
                            .is_err()
                    {
                        return;
                    }
                }
                log::info!("live updates for another org failed: {error}");
            }
        }
        tokio::time::sleep(retry_wait(refused_in_a_row)).await;
    }
}

/// 30 s; after refused sessions in a row the wait doubles, up to half an hour.
fn retry_wait(refused_in_a_row: u32) -> Duration {
    if refused_in_a_row == 0 {
        return RETRY;
    }
    let doublings = (refused_in_a_row - 1).min(8);
    (RETRY * 2u32.pow(doublings)).min(REFUSED_RETRY_MAX)
}

async fn own_object_id(session: &Session) -> Option<String> {
    match graph::Graph::new(session.clone()).me().await {
        Ok(user) => Some(user.id.to_ascii_lowercase()),
        Err(error) => {
            log::info!("own id in another org not read: {error}");
            None
        }
    }
}

fn is_chat(conversation_id: &str) -> bool {
    !conversation_id.starts_with(SYSTEM_PREFIX) && !conversation_id.ends_with(CHANNEL_SUFFIX)
}

/// A text message from someone else.
fn counts(message: &Value, me: Option<&str>) -> bool {
    let text = message["messagetype"]
        .as_str()
        .is_some_and(|kind| MESSAGE_TYPES.contains(&kind));
    let from = message["from"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    text && !me.is_some_and(|me| from.ends_with(me))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_refused_session_is_asked_less_and_less_often() {
        assert_eq!(retry_wait(0), RETRY);
        assert_eq!(retry_wait(1), RETRY);
        assert_eq!(retry_wait(2), RETRY * 2);
        assert_eq!(retry_wait(4), RETRY * 8);
        assert_eq!(retry_wait(30), REFUSED_RETRY_MAX);
    }

    #[test]
    fn only_text_from_someone_else_in_a_chat_counts() {
        let from = |who: &str, kind: &str| json!({ "messagetype": kind, "from": format!("https://x/v1/users/ME/contacts/8:orgid:{who}") });
        assert!(counts(&from("them", "RichText/Html"), Some("me")));
        assert!(!counts(&from("me", "Text"), Some("me")));
        assert!(!counts(
            &from("them", "ThreadActivity/AddMember"),
            Some("me")
        ));
        assert!(is_chat("19:abc@unq.gbl.spaces"));
        assert!(!is_chat("19:abc@thread.tacv2"));
        assert!(!is_chat("48:notifications"));
    }
}
