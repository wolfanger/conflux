//! Time and name formatting shared by the chat list and the message view.

use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};

/// Chat list time: clock time today, weekday within the last week, else the date.
pub fn list_time(at: DateTime<Utc>, now: DateTime<Local>) -> String {
    let local = at.with_timezone(&Local);
    let days = (now.date_naive() - local.date_naive()).num_days();
    if days <= 0 {
        local.format("%H:%M").to_string()
    } else if days == 1 {
        "Yesterday".to_owned()
    } else if days < 7 {
        local.format("%a").to_string()
    } else if local.year() == now.year() {
        local.format("%-d %b").to_string()
    } else {
        local.format("%-d %b %Y").to_string()
    }
}

pub fn clock(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local).format("%H:%M").to_string()
}

/// Day separator in the message list.
pub fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    match (today - day).num_days() {
        0 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        2..=6 => day.format("%A").to_string(),
        _ if day.year() == today.year() => day.format("%A, %-d %B").to_string(),
        _ => day.format("%A, %-d %B %Y").to_string(),
    }
}

pub fn local_day(at: DateTime<Utc>) -> NaiveDate {
    at.with_timezone(&Local).date_naive()
}

/// One line of preview text: newlines collapsed so the label never grows.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn day_labels() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        assert_eq!(day_label(today, today), "Today");
        assert_eq!(day_label(today.pred_opt().unwrap(), today), "Yesterday");
        let older = NaiveDate::from_ymd_opt(2025, 3, 2).unwrap();
        assert_eq!(day_label(older, today), "Sunday, 2 March 2025");
    }

    #[test]
    fn list_time_today_is_a_clock() {
        let now = Local.with_ymd_and_hms(2026, 12, 14, 15, 0, 0).unwrap();
        let earlier = Local
            .with_ymd_and_hms(2026, 12, 14, 9, 5, 0)
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(list_time(earlier, now), "09:05");
    }

    #[test]
    fn one_line_collapses_whitespace() {
        assert_eq!(one_line("a\n\n b\tc "), "a b c");
    }
}
