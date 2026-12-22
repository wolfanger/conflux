//! Keeps an org that is not open in the window live, as Rusty Teams'
//! `crates/ui/state/src/org_watch.rs` does: its own realtime socket, a count of chats with new
//! messages from someone else, the sign that it needs a new sign-in, and the sign that the
//! proxy in front of the browser blocks its live updates. Desktop notifications for other orgs
//! are not ported.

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
/// Other failures back off too, less far: every retry asks the browser for a token, and for a
/// guest tenant that may reload the shared Teams tab (a refused one does not, `session.rs`).
const OTHER_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
/// Other failures are logged the first time and then every 2nd (about every 10 minutes once the
/// wait is at its cap), as Rusty Teams does since 85bd0e43.
const LOG_EVERY: u32 = 2;
/// Chats only, like the default Teams settings for other orgs; channel posts and system threads
/// stay quiet.
const CHANNEL_SUFFIX: &str = "@thread.tacv2";
const SYSTEM_PREFIX: &str = "48:";
const MESSAGE_TYPES: [&str; 2] = ["RichText/Html", "Text"];

/// `own_elsewhere`: your ids in the account's other orgs ([`own_ids`]); a chat this org lists can
/// carry what you wrote under one of them.
pub(super) async fn watch(
    session: Session,
    org_id: String,
    me: Option<String>,
    own_elsewhere: Vec<String>,
    events: EventSender,
) {
    let me = match me {
        Some(me) => Some(me),
        None => own_object_id(&session).await,
    };
    let own_ids: Vec<String> = me
        .into_iter()
        .chain(own_elsewhere)
        .filter(|user_id| !user_id.is_empty())
        .map(|user_id| user_id.to_ascii_lowercase())
        .collect();
    let listing = ChatListing::new(&session);
    let conversations = Conversations::new(&session);
    let mut muted: HashMap<String, bool> = HashMap::new();
    let mut failures = Failures::default();
    // Whether the window was told this org needs a sign-in.
    let mut told_sign_in = false;
    // The same for the sign that the proxy blocks this org's live updates.
    let mut told_blocked = false;
    loop {
        let (start, woke) = super::live_backoff::noticing_resume(Realtime::start_with(
            &session,
            RealtimeConfig::default(),
        ))
        .await;
        match start {
            Ok(mut realtime) => {
                if let Some(tries) = failures.recovered() {
                    log::info!("live updates for another org work again after {tries} tries");
                }
                if std::mem::take(&mut told_blocked)
                    && events
                        .send(Event::OrgLiveBlocked {
                            org_id: org_id.clone(),
                            blocked: false,
                        })
                        .await
                        .is_err()
                {
                    return;
                }
                if std::mem::take(&mut told_sign_in)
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
                    if counts(&message, &own_ids)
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
                if woke {
                    failures.resumed();
                }
                let refused =
                    matches!(&error, chatsvc::Error::Session(inner) if inner.refresh_refused());
                let blocked = matches!(
                    &error,
                    chatsvc::Error::Session(inner) if inner.proxy_blocks_tokens()
                );
                if blocked != told_blocked
                    && events
                        .send(Event::OrgLiveBlocked {
                            org_id: org_id.clone(),
                            blocked,
                        })
                        .await
                        .is_err()
                {
                    return;
                }
                told_blocked = blocked;
                if refused
                    && !std::mem::replace(&mut told_sign_in, true)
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
                // The proxy does not let it through soon either, so it waits as long as a
                // refusal.
                if let Some(tries) = failures.failed(refused || blocked) {
                    log::info!(
                        "live updates for another org failed (try {tries}, next in {} s): {error}",
                        failures.wait().as_secs()
                    );
                }
            }
        }
        let wait = super::live_backoff::jittered(failures.wait());
        if super::live_backoff::sleep_noticing_resume(wait).await {
            failures.resumed();
        }
    }
}

/// Failed starts in a row, by kind (after Rusty Teams' `Failures`).
#[derive(Debug, Default)]
struct Failures {
    refused: u32,
    other: u32,
}

impl Failures {
    /// Counts a failure; the number of tries in a row when it should be logged. A refused
    /// session is logged every time: its wait grows, so that stays rare.
    fn failed(&mut self, refused: bool) -> Option<u32> {
        if refused {
            self.other = 0;
            self.refused += 1;
            Some(self.refused)
        } else {
            self.refused = 0;
            self.other += 1;
            (self.other == 1 || self.other.is_multiple_of(LOG_EVERY)).then_some(self.other)
        }
    }

    /// After a resume from system sleep the wait starts over. One failure stays counted, so a
    /// start that works now is still logged as a recovery; another failure waits twice the base.
    fn resumed(&mut self) {
        self.other = self.other.min(1);
        self.refused = self.refused.min(1);
    }

    /// The failed tries before a start that works, if there were any.
    fn recovered(&mut self) -> Option<u32> {
        let tries = self.refused + self.other;
        *self = Failures::default();
        (tries > 0).then_some(tries)
    }

    /// 30 s, doubling with each failure in a row: up to half an hour for a refused session,
    /// five minutes for anything else.
    fn wait(&self) -> Duration {
        let (count, max) = if self.refused > 0 {
            (self.refused, REFUSED_RETRY_MAX)
        } else {
            (self.other, OTHER_RETRY_MAX)
        };
        super::live_backoff::doubling(RETRY, max, count)
    }
}

/// Your user id in every org of the account, as Rusty Teams' `own_ids` (#889): a chat that a
/// guest org lists can carry what you wrote under your home id, so a watch needs more than your
/// id in its own org. The home id is asked of Graph when the tenant list does not name it.
pub(super) async fn own_ids(home: &Session, tenants: &[chatsvc::Tenant]) -> Vec<String> {
    let mut user_ids = listed_own_ids(tenants);
    let home_is_known = tenants
        .iter()
        .any(|tenant| tenant.home && tenant.user_id.is_some());
    if !home_is_known && let Some(home_id) = own_object_id(home).await {
        user_ids.push(home_id);
    }
    user_ids
}

/// Your ids the tenant list names, in lower case as messages are compared.
fn listed_own_ids(tenants: &[chatsvc::Tenant]) -> Vec<String> {
    tenants
        .iter()
        .filter_map(|tenant| tenant.user_id.as_deref())
        .filter(|user_id| !user_id.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

pub(super) async fn own_object_id(session: &Session) -> Option<String> {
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

/// A text message from someone else: not from any of your ids (`own_ids`, lower case).
fn counts(message: &Value, own_ids: &[String]) -> bool {
    let text = message["messagetype"]
        .as_str()
        .is_some_and(|kind| MESSAGE_TYPES.contains(&kind));
    let from = message["from"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    text && !own_ids.iter().any(|mine| from.ends_with(mine.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_refused_session_is_asked_less_and_less_often() {
        let mut failures = Failures::default();
        assert_eq!(failures.wait(), RETRY);
        assert_eq!(failures.failed(true), Some(1));
        assert_eq!(failures.wait(), RETRY);
        assert_eq!(failures.failed(true), Some(2));
        assert_eq!(failures.wait(), RETRY * 2);
        for _ in 0..30 {
            failures.failed(true);
        }
        assert_eq!(failures.wait(), REFUSED_RETRY_MAX);
        assert_eq!(failures.recovered(), Some(32));
        assert_eq!(failures.recovered(), None);
        // Other failures back off less far and are logged first and every 2nd.
        let logged: Vec<_> = (0..9).filter_map(|_| failures.failed(false)).collect();
        assert_eq!(logged, [1, 2, 4, 6, 8]);
        assert_eq!(failures.wait(), OTHER_RETRY_MAX);
    }

    #[test]
    fn a_resume_from_sleep_starts_the_wait_over() {
        let mut failures = Failures::default();
        for _ in 0..6 {
            failures.failed(false);
        }
        assert_eq!(failures.wait(), OTHER_RETRY_MAX);
        failures.resumed();
        assert_eq!(failures.wait(), RETRY);
        failures.failed(false);
        assert_eq!(failures.wait(), RETRY * 2);
        assert_eq!(failures.recovered(), Some(2));
    }

    #[test]
    fn only_text_from_someone_else_in_a_chat_counts() {
        let from = |who: &str, kind: &str| json!({ "messagetype": kind, "from": format!("https://x/v1/users/ME/contacts/8:orgid:{who}") });
        let me = ["me".to_owned()];
        assert!(counts(&from("them", "RichText/Html"), &me));
        assert!(!counts(&from("me", "Text"), &me));
        assert!(!counts(&from("them", "ThreadActivity/AddMember"), &me));
        assert!(is_chat("19:abc@unq.gbl.spaces"));
        assert!(!is_chat("19:abc@thread.tacv2"));
        assert!(!is_chat("48:notifications"));
    }

    #[test]
    fn what_you_wrote_under_your_id_in_another_org_does_not_count() {
        let from = |who: &str| json!({ "messagetype": "RichText/Html", "from": format!("https://x/v1/users/ME/contacts/8:orgid:{who}") });
        let own_ids = ["me-as-guest".to_owned(), "me-at-home".to_owned()];
        assert!(!counts(&from("me-at-home"), &own_ids));
        assert!(!counts(&from("ME-AS-GUEST"), &own_ids));
        assert!(counts(&from("them"), &own_ids));
        // Your id in the watched org alone does not cover it.
        assert!(counts(&from("me-at-home"), &["me-as-guest".to_owned()]));
    }

    #[test]
    fn your_ids_are_those_the_tenant_list_names() {
        let tenant = |id: &str, home: bool, user_id: Option<&str>| chatsvc::Tenant {
            id: id.to_owned(),
            name: id.to_owned(),
            guest: !home,
            home,
            user_id: user_id.map(str::to_owned),
        };
        let tenants = [
            tenant("home", true, Some("Me-At-Home")),
            tenant("guest", false, Some("me-as-guest")),
            tenant("other", false, None),
            tenant("blank", false, Some("")),
        ];
        assert_eq!(listed_own_ids(&tenants), ["me-at-home", "me-as-guest"]);
    }
}
