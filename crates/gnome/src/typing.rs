//! Who is typing where, after Rusty Teams' `crates/app-state/src/typing.rs`: Teams repeats a
//! typing signal while someone types, so a person counts as typing for 22 seconds after the last
//! one, until they stop or their message arrives. Your own signal goes out at most every
//! 20 seconds. Texts from its `typing.*` locale keys.

use crate::i18n::{gettext, tr, trn};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

pub const SEND_INTERVAL: Duration = Duration::from_secs(20);
pub const REMOTE_TIMEOUT: Duration = Duration::from_secs(22);

#[derive(Debug, Clone)]
struct Typer {
    user_id: String,
    name: String,
    last_seen: Instant,
    last_seen_at: DateTime<Utc>,
}

#[derive(Debug, Default)]
pub struct Typing {
    conversations: HashMap<String, Vec<Typer>>,
}

impl Typing {
    /// `at`: the time of their newest message in that conversation when the signal came (Teams'
    /// clock), or the earliest time when they have none.
    pub fn start(
        &mut self,
        conversation_id: &str,
        user_id: &str,
        name: &str,
        now: Instant,
        at: DateTime<Utc>,
    ) {
        let typers = self
            .conversations
            .entry(conversation_id.to_owned())
            .or_default();
        match typers.iter_mut().find(|typer| typer.user_id == user_id) {
            Some(typer) => {
                typer.last_seen = now;
                typer.last_seen_at = at;
                if !name.is_empty() {
                    typer.name = name.to_owned();
                }
            }
            None => typers.push(Typer {
                user_id: user_id.to_owned(),
                name: name.to_owned(),
                last_seen: now,
                last_seen_at: at,
            }),
        }
    }

    pub fn stop(&mut self, conversation_id: &str, user_id: &str) -> bool {
        self.remove_where(conversation_id, |typer| typer.user_id == user_id)
    }

    /// A message from them newer than their newest when they typed ends their typing. Both
    /// times are Teams' own, so a wrong clock here does not matter.
    pub fn message_from(
        &mut self,
        conversation_id: &str,
        user_id: &str,
        sent_at: DateTime<Utc>,
    ) -> bool {
        self.remove_where(conversation_id, |typer| {
            typer.user_id == user_id && sent_at > typer.last_seen_at
        })
    }

    /// Forgets who has not typed for a while; true when that changed something.
    pub fn expire(&mut self, now: Instant) -> bool {
        let before = self.count();
        for typers in self.conversations.values_mut() {
            typers.retain(|typer| now.duration_since(typer.last_seen) < REMOTE_TIMEOUT);
        }
        self.conversations.retain(|_, typers| !typers.is_empty());
        before != self.count()
    }

    pub fn is_empty(&self) -> bool {
        self.conversations.is_empty()
    }

    pub fn names(&self, conversation_id: &str) -> Vec<String> {
        self.conversations
            .get(conversation_id)
            .into_iter()
            .flatten()
            .map(|typer| match typer.name.trim() {
                "" => gettext("Someone"),
                name => name.to_owned(),
            })
            .collect()
    }

    fn count(&self) -> usize {
        self.conversations.values().map(Vec::len).sum()
    }

    fn remove_where(&mut self, conversation_id: &str, matches: impl Fn(&Typer) -> bool) -> bool {
        let Some(typers) = self.conversations.get_mut(conversation_id) else {
            return false;
        };
        let before = typers.len();
        typers.retain(|typer| !matches(typer));
        let changed = typers.len() != before;
        if typers.is_empty() {
            self.conversations.remove(conversation_id);
        }
        changed
    }
}

/// "Mei Lin is typing…", "2 people are typing…", or nothing.
pub fn label(names: &[String]) -> Option<String> {
    match names {
        [] => None,
        [only] => Some(tr!("{name} is typing…", name = only)),
        many => Some(trn!(
            "{count} person is typing…",
            "{count} people are typing…",
            many.len(),
            count = many.len(),
        )),
    }
}

/// Whether your own typing signal is due again.
pub fn send_due(last_sent: Option<Instant>, now: Instant) -> bool {
    last_sent.is_none_or(|sent| now.duration_since(sent) >= SEND_INTERVAL)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(second: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + second, 0).unwrap()
    }

    #[test]
    fn a_typer_shows_until_the_timeout() {
        let start = Instant::now();
        let mut typing = Typing::default();
        typing.start("chat", "mei", "Mei Lin", start, at(0));
        assert_eq!(
            label(&typing.names("chat")).as_deref(),
            Some("Mei Lin is typing…")
        );
        assert!(!typing.expire(start + Duration::from_secs(21)));
        assert!(typing.expire(start + REMOTE_TIMEOUT));
        assert!(typing.names("chat").is_empty());
        assert!(typing.is_empty());
    }

    #[test]
    fn their_message_ends_typing_but_an_older_one_does_not() {
        let start = Instant::now();
        let mut typing = Typing::default();
        typing.start("chat", "mei", "", start, at(10));
        assert_eq!(typing.names("chat"), ["Someone"]);
        assert!(!typing.message_from("chat", "mei", at(5)));
        assert!(!typing.message_from("chat", "mei", at(10)));
        assert!(!typing.message_from("chat", "jonas", at(20)));
        assert!(typing.message_from("chat", "mei", at(12)));
        assert!(typing.is_empty());
    }

    #[test]
    fn several_typers_are_counted() {
        let now = Instant::now();
        let mut typing = Typing::default();
        typing.start("chat", "mei", "Mei Lin", now, at(0));
        typing.start("chat", "jonas", "Jonas Weber", now, at(0));
        typing.start("chat", "mei", "Mei Lin", now, at(1));
        assert_eq!(
            label(&typing.names("chat")).as_deref(),
            Some("2 people are typing…")
        );
        assert!(typing.stop("chat", "mei"));
        assert_eq!(typing.names("chat"), ["Jonas Weber"]);
        assert_eq!(label(&[]), None);
    }

    #[test]
    fn your_signal_goes_out_every_twenty_seconds() {
        let now = Instant::now();
        assert!(send_due(None, now));
        assert!(!send_due(Some(now), now + Duration::from_secs(19)));
        assert!(send_due(Some(now), now + SEND_INTERVAL));
    }
}
