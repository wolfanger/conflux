//! "Remind me" on a message, after Rusty Teams' `crates/ui/state/src/reminders.rs`: the times
//! Teams offers, and how its list and the kept one come together.

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveTime, TimeZone, Timelike, Utc};
use store::{MessageRecord, ReminderRecord};
use teams_core::MessageReminder;

use crate::format::{self, Clock};
use crate::i18n::{gettext, tr};

/// Teams: "Tomorrow" and "Next week" are at 9, whatever the working hours are.
const MORNING_HOUR: u32 = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Now,
    LaterToday,
    Tomorrow,
    NextWeek,
}

impl Choice {
    pub const ALL: [Choice; 4] = [
        Choice::Now,
        Choice::LaterToday,
        Choice::Tomorrow,
        Choice::NextWeek,
    ];

    /// Its name in the menu's action.
    pub fn key(self) -> &'static str {
        match self {
            Choice::Now => "now",
            Choice::LaterToday => "later-today",
            Choice::Tomorrow => "tomorrow",
            Choice::NextWeek => "next-week",
        }
    }

    pub fn from_key(key: &str) -> Option<Choice> {
        Choice::ALL.into_iter().find(|choice| choice.key() == key)
    }

    /// "Tomorrow (Fri 1 January 2027, 09:00)"; Now has no time.
    pub fn label(self, now: DateTime<Local>, clock: Clock) -> String {
        let name = match self {
            Choice::Now => return gettext("Now"),
            Choice::LaterToday => gettext("Later Today"),
            Choice::Tomorrow => gettext("Tomorrow"),
            Choice::NextWeek => gettext("Next Week"),
        };
        let at = self.at(now).with_timezone(&Local);
        let time = if self == Choice::NextWeek {
            when(at.with_timezone(&Utc), clock)
        } else {
            clock.time(at.time())
        };
        tr!("{name} ({time})", name = name, time = time)
    }

    /// When a reminder picked at `now` is due, as Teams on the web computes it.
    pub fn at(self, now: DateTime<Local>) -> DateTime<Utc> {
        let today = now.date_naive();
        let local = match self {
            Choice::Now => Some(now),
            Choice::LaterToday => later_today(now),
            Choice::Tomorrow => morning(today + Duration::days(1)),
            Choice::NextWeek => morning(next_monday(today)),
        };
        local.unwrap_or(now + Duration::days(1)).with_timezone(&Utc)
    }
}

/// An hour from now, to the nearest half hour.
fn later_today(now: DateTime<Local>) -> Option<DateTime<Local>> {
    let target = now + Duration::hours(1);
    let hour = target.with_minute(0)?.with_second(0)?.with_nanosecond(0)?;
    Some(hour + Duration::minutes(rounded(target.minute())))
}

fn rounded(minutes: u32) -> i64 {
    match minutes {
        0..15 => 0,
        15..45 => 30,
        _ => 60,
    }
}

fn morning(date: NaiveDate) -> Option<DateTime<Local>> {
    let time = NaiveTime::from_hms_opt(MORNING_HOUR, 0, 0)?;
    Local.from_local_datetime(&date.and_time(time)).earliest()
}

fn next_monday(today: NaiveDate) -> NaiveDate {
    today + Duration::days(7 - i64::from(today.weekday().num_days_from_monday()))
}

/// "Fri 1 January 2027, 09:00"
pub fn when(at: DateTime<Utc>, clock: Clock) -> String {
    let at = at.with_timezone(&Local);
    tr!(
        "{day}, {time}",
        day = format::day_with_year(at.date_naive()),
        time = clock.time(at.time())
    )
}

/// The reminder a message gets: with its author and first line, so that it can be shown even when
/// the message has left the cache.
pub fn on_message(record: &MessageRecord, channel: bool, at: DateTime<Utc>) -> ReminderRecord {
    let text = teams_core::copy_text(record);
    ReminderRecord {
        conversation_id: record.conversation_id.clone(),
        message_id: record.message_id.clone(),
        root_id: record.reply_to_id.clone().filter(|_| channel),
        author_id: record.sender_id.clone(),
        author_name: record.sender_name.clone(),
        preview: text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned(),
        remind_at: at,
        created_at: Utc::now(),
        notified: false,
    }
}

/// Teams' list as `(open, completed)`. A reminder keeps its shown mark while its time is the same.
/// One first seen when it was already due counts as shown: a restart or another device raises no
/// old notifications.
pub fn synced(
    known: &[ReminderRecord],
    listed: Vec<MessageReminder>,
    now: DateTime<Utc>,
) -> (Vec<ReminderRecord>, Vec<ReminderRecord>) {
    let (mut open, mut completed) = (Vec::new(), Vec::new());
    for reminder in listed {
        let known = known.iter().find(|known| {
            known.conversation_id == reminder.conversation_id
                && known.message_id == reminder.message_id
        });
        let notified = match known {
            Some(known) if known.remind_at == reminder.due_at => known.notified,
            _ => reminder.due_at <= now,
        };
        let done = reminder.completed_at.is_some();
        let record = ReminderRecord {
            root_id: (reminder.root_id != reminder.message_id).then_some(reminder.root_id),
            created_at: known.map_or(now, |known| known.created_at),
            conversation_id: reminder.conversation_id,
            message_id: reminder.message_id,
            author_id: reminder.author_id,
            author_name: reminder.author_name,
            preview: reminder.preview,
            remind_at: reminder.due_at,
            notified,
        };
        if done {
            completed.push(record);
        } else {
            open.push(record);
        }
    }
    open.sort_by_key(|record| record.remind_at);
    (open, completed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(id: &str, due: DateTime<Utc>, done: bool) -> MessageReminder {
        MessageReminder {
            conversation_id: "19:a@thread.v2".into(),
            message_id: id.into(),
            root_id: id.into(),
            author_id: None,
            author_name: Some("Priya".into()),
            preview: "Hi".into(),
            due_at: due,
            completed_at: done.then_some(due),
        }
    }

    #[test]
    fn next_week_is_the_coming_monday() {
        let day = |day| NaiveDate::from_ymd_opt(2027, 1, day).unwrap();
        assert_eq!(next_monday(day(3)), day(4), "a Sunday");
        assert_eq!(next_monday(day(4)), day(11), "a Monday");
        assert_eq!(next_monday(day(8)), day(11));
    }

    #[test]
    fn later_today_is_at_a_half_hour() {
        assert_eq!([14, 15, 44, 45].map(rounded), [0, 30, 30, 60]);
        for choice in Choice::ALL {
            assert_eq!(Choice::from_key(choice.key()), Some(choice));
        }
    }

    #[test]
    fn only_a_reminder_that_comes_due_here_is_still_to_show() {
        let now = Utc::now();
        let (past, future) = (now - Duration::hours(1), now + Duration::hours(1));
        let list = vec![
            listed("2", future, false),
            listed("1", past, false),
            listed("3", past, true),
        ];
        let (open, completed) = synced(&[], list.clone(), now);
        let shown: Vec<_> = open
            .iter()
            .map(|one| (one.message_id.as_str(), one.notified))
            .collect();
        assert_eq!(shown, [("1", true), ("2", false)]);
        assert_eq!(completed.len(), 1);
        // Waiting here for its time, which passed before the next look at the list.
        let mut waiting = open;
        waiting[0].notified = false;
        assert!(!synced(&waiting, list, now).0[0].notified);
    }
}
