//! Automatic replies (Teams' "Schedule out of office") without GTK: what Outlook keeps in
//! `/me/mailboxSettings` as `automaticRepliesSetting`, read from and written to Graph's JSON,
//! the reply messages as plain text, and the form's checks.
//!
//! Sources: Microsoft support, "Schedule an out of office status in Microsoft Teams" (the
//! switches, a reply being needed, the audience choice and the time period;
//! <https://support.microsoft.com/en-us/teams/notifications-settings/schedule-an-out-of-office-status-in-microsoft-teams>);
//! Microsoft Graph, "automaticRepliesSetting resource type" and "Update user mailbox settings"
//! (the properties, `disabled`, `alwaysEnabled`, `scheduled`, `none`, `contactsOnly`, `all`,
//! times as `dateTimeTimeZone`, each read in its own `timeZone`).

use crate::i18n::{gettext, gettext_noop};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike, Utc};
use serde_json::{Value, json};

/// Graph writes seven fraction digits and reads times without them too.
const GRAPH_WRITE_FORMAT: &str = "%Y-%m-%dT%H:%M:%S";
const GRAPH_READ_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%.f";
const UTC: &str = "UTC";
/// A new time period starts at the next half hour and lasts a day.
const DEFAULT_STEP_MINUTES: i64 = 30;
const DEFAULT_LENGTH: Duration = Duration::days(1);

/// Why a form cannot be saved, in English: the dialog translates them where it shows them.
pub const END_BEFORE_START: &str = gettext_noop("The end must be after the start.");
pub const START_MISSING: &str = gettext_noop("That start time does not exist.");
pub const END_MISSING: &str = gettext_noop("That end time does not exist.");
pub const END_PASSED: &str = gettext_noop("The end must be in the future.");
/// Teams needs a reply to turn automatic replies on (Microsoft support: "a message is required").
pub const MESSAGE_MISSING: &str = gettext_noop("Add a reply to turn on automatic replies.");
pub const EXTERNAL_MISSING: &str =
    gettext_noop("Add a reply for people outside your organization.");

/// Who outside your organization gets the external reply, in Teams' order and words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Audience {
    #[default]
    ContactsOnly,
    All,
}

impl Audience {
    pub const ALL: [Audience; 2] = [Audience::ContactsOnly, Audience::All];

    pub fn label(self) -> String {
        match self {
            Audience::ContactsOnly => gettext("Only My Contacts"),
            Audience::All => gettext("All External Senders"),
        }
    }

    fn code(self) -> &'static str {
        match self {
            Audience::ContactsOnly => "contactsOnly",
            Audience::All => "all",
        }
    }
}

/// The automatic replies as the form shows them. The messages are plain text; Graph has HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomaticReplies {
    /// "Turn on automatic replies".
    pub on: bool,
    /// The reply to people in your organization.
    pub internal: String,
    /// "Send replies outside my organization".
    pub external_on: bool,
    pub audience: Audience,
    pub external: String,
    /// "Send replies only during a time period", from `start` to `end`.
    pub scheduled: bool,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    /// The mailbox's time zone (Windows or IANA name), which the times are written in.
    pub time_zone: Option<String>,
    /// What the mailbox held when read: a save writes only what changed from it.
    pub stored: Stored,
}

/// The messages as read from the mailbox, as plain text. Reading Outlook's HTML as text loses its
/// formatting, so a message goes back only when it was edited.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stored {
    pub internal: Option<String>,
    pub external: Option<String>,
}

impl AutomaticReplies {
    /// Off, with no messages and the default time period from `now`.
    pub fn off(now: DateTime<Utc>) -> AutomaticReplies {
        let (start, end) = default_period(now);
        AutomaticReplies {
            on: false,
            internal: String::new(),
            external_on: false,
            audience: Audience::default(),
            external: String::new(),
            scheduled: false,
            start,
            end,
            time_zone: None,
            stored: Stored::default(),
        }
    }

    /// Whether Outlook sends replies at `now`: on, and inside the time period when there is one.
    pub fn in_effect(&self, now: DateTime<Utc>) -> bool {
        self.on && (!self.scheduled || (self.start <= now && now < self.end))
    }

    /// The next moment `in_effect` changes by itself: the start or the end of the time period.
    pub fn next_change(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if !self.on || !self.scheduled {
            return None;
        }
        [self.start, self.end].into_iter().find(|time| *time > now)
    }
}

/// The next half hour after `now` and a day later.
pub fn default_period(now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let minutes = i64::from(now.minute()) % DEFAULT_STEP_MINUTES;
    let start = now
        .with_second(0)
        .and_then(|time| time.with_nanosecond(0))
        .unwrap_or(now)
        - Duration::minutes(minutes)
        + Duration::minutes(DEFAULT_STEP_MINUTES);
    (start, start + DEFAULT_LENGTH)
}

/// Reads `GET /me/mailboxSettings`. `None` when the answer has no automatic replies, or when
/// they are scheduled in a time zone neither table knows: a save would replace that period.
pub fn parse(body: &Value, now: DateTime<Utc>) -> Option<AutomaticReplies> {
    let setting = body.get("automaticRepliesSetting")?;
    let text = |key: &str| setting.get(key).and_then(Value::as_str);
    let status = text("status")?.to_ascii_lowercase();
    let audience = text("externalAudience")
        .unwrap_or("none")
        .to_ascii_lowercase();
    let mut replies = AutomaticReplies::off(now);
    replies.on = status == "alwaysenabled" || status == "scheduled";
    replies.scheduled = status == "scheduled";
    replies.external_on = audience != "none";
    replies.audience = if audience == "all" {
        Audience::All
    } else {
        Audience::ContactsOnly
    };
    // Trimmed as the form trims what it sends, so an untouched reply compares equal.
    replies.internal = html_to_text(text("internalReplyMessage").unwrap_or_default())
        .trim()
        .to_owned();
    replies.external = html_to_text(text("externalReplyMessage").unwrap_or_default())
        .trim()
        .to_owned();
    replies.time_zone = body
        .get("timeZone")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|zone| !zone.is_empty())
        .map(str::to_owned);
    let start = setting.get("scheduledStartDateTime").and_then(moment);
    let end = setting.get("scheduledEndDateTime").and_then(moment);
    if replies.scheduled && (start.is_none() || end.is_none()) {
        return None;
    }
    replies.stored = Stored {
        internal: Some(replies.internal.clone()),
        external: Some(replies.external.clone()),
    };
    // Outlook keeps an old period while replies are always on or off: a new one is offered
    // once that has passed.
    if let (Some(start), Some(end)) = (start, end)
        && start < end
        && (replies.scheduled || end > now)
    {
        replies.start = start;
        replies.end = end;
    }
    Some(replies)
}

/// The `PATCH /me/mailboxSettings` body, which changes only what it names: the status and the
/// audience always, a message when it differs from the one read, and both times whenever the
/// status is `scheduled` (Graph's documentation sends them with it; times left as shown keep
/// their instant, so sending them again moves nothing).
pub fn body(replies: &AutomaticReplies) -> Value {
    let status = match (replies.on, replies.scheduled) {
        (false, _) => "disabled",
        (true, false) => "alwaysEnabled",
        (true, true) => "scheduled",
    };
    let mut setting = json!({
        "status": status,
        "externalAudience": if replies.external_on { replies.audience.code() } else { "none" },
    });
    let stored = &replies.stored;
    if stored.internal.as_deref() != Some(replies.internal.as_str()) {
        setting["internalReplyMessage"] = json!(text_to_html(&replies.internal));
    }
    if stored.external.as_deref() != Some(replies.external.as_str()) {
        setting["externalReplyMessage"] = json!(text_to_html(&replies.external));
    }
    if replies.on && replies.scheduled {
        let zone = replies.time_zone.as_deref();
        setting["scheduledStartDateTime"] = graph_time(replies.start, zone);
        setting["scheduledEndDateTime"] = graph_time(replies.end, zone);
    }
    json!({ "automaticRepliesSetting": setting })
}

/// A Graph `dateTimeTimeZone` as an instant: UTC, a Windows zone or an IANA name. `None` for a
/// zone neither table knows.
pub fn moment(value: &Value) -> Option<DateTime<Utc>> {
    let text = value.get("dateTime")?.as_str()?;
    let local = NaiveDateTime::parse_from_str(text, GRAPH_READ_FORMAT).ok()?;
    let zone = value
        .get("timeZone")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or(UTC);
    if zone.is_empty() || zone.eq_ignore_ascii_case(UTC) {
        return Some(local.and_utc());
    }
    if let Some(offset) = teams_core::local_time(zone, local.and_utc()) {
        // The offset at the wall-clock time read as UTC, then at the instant it gives: right
        // also on the day the clocks change.
        let guess = local - *offset.offset();
        let offset = teams_core::local_time(zone, guess.and_utc())?;
        return Some((local - *offset.offset()).and_utc());
    }
    let zone = chatsvc::ical::resolve_tzid(zone)?;
    zone.from_local_datetime(&local)
        .earliest()
        .map(|time| time.with_timezone(&Utc))
}

/// `moment` in the mailbox's zone, as Teams writes meeting times (Rusty Teams' `graph_time`);
/// UTC when the zone is unknown or none, or the time happens twice there.
pub fn graph_time(moment: DateTime<Utc>, zone: Option<&str>) -> Value {
    let wall_clock = |name: &str, moment: DateTime<Utc>| {
        teams_core::local_time(name, moment)
            .map(|time| time.naive_local())
            .or_else(|| {
                chatsvc::ical::resolve_tzid(name)
                    .map(|zone| moment.with_timezone(&zone).naive_local())
            })
    };
    // An hour the clocks go back through happens twice there: such a time goes in UTC, so it
    // means the one instant picked.
    let happens_twice = |name: &str, local: NaiveDateTime| {
        [Duration::hours(-1), Duration::hours(1)]
            .into_iter()
            .any(|shift| wall_clock(name, moment + shift) == Some(local))
    };
    let zoned = zone.and_then(|name| {
        let local = wall_clock(name, moment)?;
        (!happens_twice(name, local)).then(|| {
            json!({
                "dateTime": local.format(GRAPH_WRITE_FORMAT).to_string(),
                "timeZone": name,
            })
        })
    });
    zoned.unwrap_or_else(|| {
        json!({
            "dateTime": moment.naive_utc().format(GRAPH_WRITE_FORMAT).to_string(),
            "timeZone": UTC,
        })
    })
}

/// What the form holds: the times are wall-clock times of the computer's zone.
#[derive(Debug, Clone)]
pub struct Form {
    pub on: bool,
    pub internal: String,
    pub external_on: bool,
    pub audience: Audience,
    pub external: String,
    pub scheduled: bool,
    pub start: (NaiveDate, NaiveTime),
    pub end: (NaiveDate, NaiveTime),
    pub time_zone: Option<String>,
    pub stored: Stored,
}

/// Checks the form: with a time period both times must exist, the end must come after the start
/// and after `now`; without one the times are kept as they are, unchecked. Replies that are on
/// need the reply to your organization. A time still showing what `kept` showed keeps that
/// instant, so opening and saving changes nothing.
pub fn from_form<Tz: TimeZone>(
    form: Form,
    zone: &Tz,
    kept: (DateTime<Utc>, DateTime<Utc>),
    now: DateTime<Utc>,
) -> Result<AutomaticReplies, &'static str> {
    let instant = |picked: (NaiveDate, NaiveTime), kept: DateTime<Utc>| {
        if picked == shown(kept, zone) {
            return Some(kept);
        }
        let (date, time) = picked;
        zone.from_local_datetime(&date.and_time(time))
            .earliest()
            .map(|time| time.with_timezone(&Utc))
    };
    let checked = form.on && form.scheduled;
    let (start, end) = match (instant(form.start, kept.0), instant(form.end, kept.1)) {
        (Some(start), Some(end)) => (start, end),
        (start, _) if checked => {
            return Err(if start.is_none() {
                START_MISSING
            } else {
                END_MISSING
            });
        }
        _ => kept,
    };
    if checked && end <= start {
        return Err(END_BEFORE_START);
    }
    if checked && end <= now {
        return Err(END_PASSED);
    }
    if form.on && form.internal.trim().is_empty() {
        return Err(MESSAGE_MISSING);
    }
    if form.on && form.external_on && form.external.trim().is_empty() {
        return Err(EXTERNAL_MISSING);
    }
    Ok(AutomaticReplies {
        on: form.on,
        internal: form.internal.trim().to_owned(),
        external_on: form.external_on,
        audience: form.audience,
        external: form.external.trim().to_owned(),
        scheduled: form.scheduled,
        start,
        end,
        time_zone: form.time_zone,
        stored: form.stored,
    })
}

/// `moment` as the form shows it: the date and the minute in `zone`.
pub fn shown<Tz: TimeZone>(moment: DateTime<Utc>, zone: &Tz) -> (NaiveDate, NaiveTime) {
    let local = moment.with_timezone(zone).naive_local();
    let time = local.time();
    (
        local.date(),
        NaiveTime::from_hms_opt(time.hour(), time.minute(), 0).unwrap_or(time),
    )
}

/// Plain text as Graph's HTML: every character escaped, lines as `<br>`, and a space at a
/// line's start or after another space as `&nbsp;`, so runs of spaces show as typed.
pub fn text_to_html(text: &str) -> String {
    teams_core::escape_html(&text.replace("\r\n", "\n"))
        .split('\n')
        .map(|line| {
            let mut html = String::with_capacity(line.len());
            let mut after_space = true;
            for character in line.chars() {
                if character == ' ' && after_space {
                    html.push_str("&nbsp;");
                } else {
                    html.push(character);
                }
                after_space = character == ' ';
            }
            html
        })
        .collect::<Vec<_>>()
        .join("<br>")
}

/// An Outlook reply message as plain text: the tags gone (and what `head`, `style` and `script`
/// hold), blocks and `<br>` as lines, entities decoded.
pub fn html_to_text(html: &str) -> String {
    let mut text = String::new();
    let mut skipping: Option<String> = None;
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        if skipping.is_none() {
            push_source(&mut text, &rest[..open]);
        }
        rest = &rest[open..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment.find("-->").map_or("", |end| &comment[end + 3..]);
            continue;
        }
        let Some(close) = tag_end(rest) else {
            if skipping.is_none() {
                push_source(&mut text, rest);
            }
            rest = "";
            break;
        };
        let tag = &rest[1..close];
        rest = &rest[close + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        if let Some(skipped) = &skipping {
            if closing && *skipped == name {
                skipping = None;
            }
            continue;
        }
        match name.as_str() {
            "head" | "style" | "script" | "title" if !closing && !tag.ends_with('/') => {
                skipping = Some(name);
            }
            "br" => text.push('\n'),
            "p" | "div" | "li" | "tr" | "ul" | "ol" | "table" | "blockquote" | "h1" | "h2"
            | "h3" | "h4" | "h5" | "h6" => {
                // The source's line breaks between blocks are spaces, not text.
                text.truncate(text.trim_end_matches(' ').len());
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
            }
            _ => {}
        }
    }
    if skipping.is_none() {
        push_source(&mut text, rest);
    }
    // The source's spaces around a line go; `&nbsp;` at its start is indentation and stays.
    let joined = text
        .split('\n')
        .map(|line| decode_entities(line.trim()).trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n");
    joined.trim_matches('\n').to_owned()
}

/// Text between tags: its line breaks and tabs are spaces in HTML.
fn push_source(text: &mut String, source: &str) {
    text.extend(source.chars().map(|character| {
        if matches!(character, '\r' | '\n' | '\t') {
            ' '
        } else {
            character
        }
    }));
}

/// Where a tag that starts at 0 ends, skipping `>` inside quoted attribute values.
fn tag_end(tag: &str) -> Option<usize> {
    let mut quote = None;
    for (index, character) in tag.char_indices().skip(1) {
        match (quote, character) {
            (None, '"' | '\'') => quote = Some(character),
            (Some(open), _) if open == character => quote = None,
            (None, '>') => return Some(index),
            _ => {}
        }
    }
    None
}

fn decode_entities(text: &str) -> String {
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        decoded.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let entity = rest[1..]
            .find(';')
            .filter(|end| *end <= 10)
            .map(|end| &rest[1..=end]);
        let character = entity.and_then(|entity| match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => {
                let number = entity.strip_prefix('#')?;
                let code = match number.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => number.parse().ok()?,
                };
                char::from_u32(code)
            }
        });
        match (character, entity) {
            (Some(character), Some(entity)) => {
                decoded.push(character);
                rest = &rest[entity.len() + 2..];
            }
            _ => {
                decoded.push('&');
                rest = &rest[1..];
            }
        }
    }
    decoded.push_str(rest);
    decoded
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    fn at(day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, day, hour, minute, 0)
            .unwrap()
    }

    fn replies() -> AutomaticReplies {
        AutomaticReplies {
            on: true,
            internal: "Away until Monday.\nAsk Lena <lena@example.com> & Co.".into(),
            external_on: false,
            audience: Audience::ContactsOnly,
            external: String::new(),
            scheduled: false,
            start: at(14, 7, 0),
            end: at(19, 6, 0),
            time_zone: Some("W. Europe Standard Time".into()),
            stored: Stored::default(),
        }
    }

    /// The shape of `GET /me/mailboxSettings?$select=automaticRepliesSetting,timeZone` as the
    /// Graph documentation shows it, with Outlook's HTML.
    fn answer() -> Value {
        json!({
            "@odata.context": "https://graph.microsoft.com/v1.0/$metadata#users('id')/mailboxSettings",
            "timeZone": "W. Europe Standard Time",
            "automaticRepliesSetting": {
                "status": "scheduled",
                "externalAudience": "all",
                "scheduledStartDateTime": {"dateTime": "2026-10-14T07:00:00.0000000", "timeZone": "UTC"},
                "scheduledEndDateTime": {"dateTime": "2026-10-19T06:00:00.0000000", "timeZone": "UTC"},
                "internalReplyMessage": "<html>\r\n<head>\r\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\r\n<style type=\"text/css\" style=\"display:none;\"> P {margin-top:0;margin-bottom:0;} </style>\r\n</head>\r\n<body dir=\"ltr\">\r\n<div style=\"font-family: Aptos\">Away until Monday.</div>\r\n<div><br></div>\r\n<div>Ask Lena &lt;lena@example.com&gt; &amp; Co.&nbsp;</div>\r\n</body>\r\n</html>\r\n",
                "externalReplyMessage": "<p>Thanks for your mail &#8211; I&#x27;m away.</p>"
            }
        })
    }

    #[test]
    fn off_writes_disabled_without_times() {
        let mut off = replies();
        off.on = false;
        off.scheduled = true;
        let body = body(&off);
        let setting = &body["automaticRepliesSetting"];
        assert_eq!(setting["status"], "disabled");
        assert_eq!(setting["externalAudience"], "none");
        assert!(setting.get("scheduledStartDateTime").is_none());
        assert!(setting.get("scheduledEndDateTime").is_none());
        // The message is kept for the next time.
        assert_eq!(
            setting["internalReplyMessage"],
            "Away until Monday.<br>Ask Lena &lt;lena@example.com&gt; &amp; Co."
        );
    }

    #[test]
    fn always_on_writes_always_enabled_and_the_audience() {
        let mut on = replies();
        on.external_on = true;
        on.external = "I'm away.".into();
        let setting = body(&on)["automaticRepliesSetting"].clone();
        assert_eq!(setting["status"], "alwaysEnabled");
        assert_eq!(setting["externalAudience"], "contactsOnly");
        assert_eq!(setting["externalReplyMessage"], "I&#x27;m away.");
        assert!(setting.get("scheduledStartDateTime").is_none());
        on.audience = Audience::All;
        assert_eq!(
            body(&on)["automaticRepliesSetting"]["externalAudience"],
            "all"
        );
    }

    #[test]
    fn a_time_period_goes_in_the_mailbox_zone() {
        let mut scheduled = replies();
        scheduled.scheduled = true;
        let setting = body(&scheduled)["automaticRepliesSetting"].clone();
        assert_eq!(setting["status"], "scheduled");
        // 07:00 UTC is 09:00 in Berlin summer time; 19 October is still summer time.
        assert_eq!(
            setting["scheduledStartDateTime"],
            json!({"dateTime": "2026-10-14T09:00:00", "timeZone": "W. Europe Standard Time"})
        );
        assert_eq!(
            setting["scheduledEndDateTime"],
            json!({"dateTime": "2026-10-19T08:00:00", "timeZone": "W. Europe Standard Time"})
        );
    }

    #[test]
    fn a_time_period_after_the_clock_change_has_the_winter_offset() {
        let mut scheduled = replies();
        scheduled.scheduled = true;
        scheduled.end = at(27, 8, 0);
        let setting = body(&scheduled)["automaticRepliesSetting"].clone();
        // Europe left summer time on 25 October 2026: UTC+1.
        assert_eq!(
            setting["scheduledEndDateTime"]["dateTime"],
            "2026-10-27T09:00:00"
        );
    }

    #[test]
    fn an_iana_mailbox_zone_is_written_as_it_is() {
        assert_eq!(
            graph_time(at(14, 7, 0), Some("Asia/Kolkata")),
            json!({"dateTime": "2026-10-14T12:30:00", "timeZone": "Asia/Kolkata"})
        );
    }

    #[test]
    fn an_unknown_or_missing_mailbox_zone_goes_out_in_utc() {
        let utc = json!({"dateTime": "2026-10-14T07:00:00", "timeZone": "UTC"});
        assert_eq!(
            graph_time(at(14, 7, 0), Some("Somewhere Standard Time")),
            utc
        );
        assert_eq!(graph_time(at(14, 7, 0), None), utc);
    }

    #[test]
    fn the_answer_is_read_with_its_times_and_plain_messages() {
        let read = parse(&answer(), at(1, 0, 0)).unwrap();
        assert!(read.on && read.scheduled && read.external_on);
        assert_eq!(read.audience, Audience::All);
        assert_eq!((read.start, read.end), (at(14, 7, 0), at(19, 6, 0)));
        assert_eq!(read.time_zone.as_deref(), Some("W. Europe Standard Time"));
        assert_eq!(
            read.internal,
            "Away until Monday.\n\nAsk Lena <lena@example.com> & Co."
        );
        assert_eq!(read.external, "Thanks for your mail \u{2013} I'm away.");
    }

    #[test]
    fn status_and_audience_are_read_in_any_case() {
        let mut answer = answer();
        answer["automaticRepliesSetting"]["status"] = json!("AlwaysEnabled");
        answer["automaticRepliesSetting"]["externalAudience"] = json!("ContactsOnly");
        let read = parse(&answer, at(1, 0, 0)).unwrap();
        assert!(read.on && !read.scheduled);
        assert!(read.external_on);
        assert_eq!(read.audience, Audience::ContactsOnly);
        answer["automaticRepliesSetting"]["status"] = json!("Disabled");
        answer["automaticRepliesSetting"]["externalAudience"] = json!("None");
        let read = parse(&answer, at(1, 0, 0)).unwrap();
        assert!(!read.on && !read.external_on);
    }

    #[test]
    fn a_past_period_of_replies_without_one_is_replaced_by_a_new_one() {
        let mut answer = answer();
        answer["automaticRepliesSetting"]["status"] = json!("disabled");
        let now = at(20, 10, 10);
        let read = parse(&answer, now).unwrap();
        assert_eq!((read.start, read.end), default_period(now));
        // While it is scheduled, the period stays even when it is over.
        answer["automaticRepliesSetting"]["status"] = json!("scheduled");
        let read = parse(&answer, now).unwrap();
        assert_eq!(read.start, at(14, 7, 0));
    }

    #[test]
    fn a_save_without_changes_writes_no_message() {
        let read = parse(&answer(), at(1, 0, 0)).unwrap();
        let setting = body(&read)["automaticRepliesSetting"].clone();
        // Scheduled always names its times, the same instants as read.
        assert_eq!(
            setting,
            json!({
                "status": "scheduled",
                "externalAudience": "all",
                "scheduledStartDateTime": {"dateTime": "2026-10-14T09:00:00", "timeZone": "W. Europe Standard Time"},
                "scheduledEndDateTime": {"dateTime": "2026-10-19T08:00:00", "timeZone": "W. Europe Standard Time"},
            })
        );
        // Turned off: Outlook's formatted messages and the period stay as they are.
        let mut off = read.clone();
        off.on = false;
        assert_eq!(
            body(&off)["automaticRepliesSetting"],
            json!({"status": "disabled", "externalAudience": "all"})
        );
    }

    #[test]
    fn an_edited_message_or_period_is_written() {
        let read = parse(&answer(), at(1, 0, 0)).unwrap();
        let mut edited = read.clone();
        edited.external = "Back on Monday.".into();
        let setting = body(&edited)["automaticRepliesSetting"].clone();
        assert_eq!(setting["externalReplyMessage"], "Back on Monday.");
        assert!(setting.get("internalReplyMessage").is_none());
        let mut moved = read;
        moved.end = at(20, 6, 0);
        let setting = body(&moved)["automaticRepliesSetting"].clone();
        assert_eq!(
            setting["scheduledEndDateTime"],
            json!({"dateTime": "2026-10-20T08:00:00", "timeZone": "W. Europe Standard Time"})
        );
        assert!(setting.get("scheduledStartDateTime").is_some());
    }

    #[test]
    fn a_new_period_for_replies_that_had_none_is_written() {
        let mut answer = answer();
        answer["automaticRepliesSetting"]["status"] = json!("alwaysEnabled");
        let mut read = parse(&answer, at(20, 10, 10)).unwrap();
        // The old period is over: the form offers a new one, which goes with "scheduled".
        read.scheduled = true;
        let setting = body(&read)["automaticRepliesSetting"].clone();
        assert!(setting.get("scheduledStartDateTime").is_some());
    }

    #[test]
    fn an_untouched_reply_starting_with_a_space_is_not_rewritten() {
        let mut answer = answer();
        answer["automaticRepliesSetting"]["internalReplyMessage"] =
            json!("<p>&nbsp;Hi</p><p><a href=x>y</a></p>");
        let read = parse(&answer, at(1, 0, 0)).unwrap();
        assert_eq!(read.internal, "Hi\ny");
        assert!(
            body(&read)["automaticRepliesSetting"]
                .get("internalReplyMessage")
                .is_none()
        );
        // As the form hands it back: trimmed.
        let form = Form {
            on: read.on,
            internal: read.internal.clone(),
            external_on: read.external_on,
            audience: read.audience,
            external: read.external.clone(),
            scheduled: read.scheduled,
            start: shown(read.start, &Utc),
            end: shown(read.end, &Utc),
            time_zone: read.time_zone.clone(),
            stored: read.stored.clone(),
        };
        let saved = from_form(form, &Utc, (read.start, read.end), at(1, 0, 0)).unwrap();
        assert!(
            body(&saved)["automaticRepliesSetting"]
                .get("internalReplyMessage")
                .is_none()
        );
    }

    #[test]
    fn a_period_in_an_unknown_zone_is_not_read() {
        let mut answer = answer();
        answer["automaticRepliesSetting"]["scheduledStartDateTime"]["timeZone"] =
            json!("Nowhere Time");
        assert!(parse(&answer, at(1, 0, 0)).is_none());
        // Without a period in use, it does not matter.
        answer["automaticRepliesSetting"]["status"] = json!("disabled");
        assert!(parse(&answer, at(1, 0, 0)).is_some());
    }

    #[test]
    fn an_answer_without_automatic_replies_is_none() {
        assert!(parse(&json!({"timeZone": "UTC"}), at(1, 0, 0)).is_none());
    }

    #[test]
    fn times_in_a_zone_are_read_as_instants() {
        let berlin = json!({"dateTime": "2026-10-14T09:00:00.0000000", "timeZone": "W. Europe Standard Time"});
        assert_eq!(moment(&berlin), Some(at(14, 7, 0)));
        let winter =
            json!({"dateTime": "2026-10-27T09:00:00", "timeZone": "W. Europe Standard Time"});
        assert_eq!(moment(&winter), Some(at(27, 8, 0)));
        let iana = json!({"dateTime": "2026-10-14T12:30:00", "timeZone": "Asia/Kolkata"});
        assert_eq!(moment(&iana), Some(at(14, 7, 0)));
        let utc = json!({"dateTime": "2026-10-14T07:00:00"});
        assert_eq!(moment(&utc), Some(at(14, 7, 0)));
        let unknown = json!({"dateTime": "2026-10-14T07:00:00", "timeZone": "Nowhere Time"});
        assert_eq!(moment(&unknown), None);
    }

    #[test]
    fn an_hour_that_happens_twice_goes_out_in_utc() {
        // 25 October 2026, 02:30 happens twice in Berlin: 00:30 and 01:30 UTC.
        for instant in [at(25, 0, 30), at(25, 1, 30)] {
            assert_eq!(
                graph_time(instant, Some("W. Europe Standard Time"))["timeZone"],
                "UTC"
            );
        }
        assert_eq!(
            graph_time(at(25, 2, 30), Some("W. Europe Standard Time"))["dateTime"],
            "2026-10-25T03:30:00"
        );
    }

    #[test]
    fn written_times_read_back_as_the_same_instant() {
        for zone in [
            "W. Europe Standard Time",
            "Pacific Standard Time",
            "Asia/Kolkata",
        ] {
            for instant in [at(14, 7, 0), at(25, 0, 30), at(25, 1, 30), at(31, 23, 0)] {
                assert_eq!(
                    moment(&graph_time(instant, Some(zone))),
                    Some(instant),
                    "{zone} {instant}"
                );
            }
        }
    }

    #[test]
    fn typed_text_is_escaped_and_reads_back_unchanged() {
        let typed = "<script>alert(1)</script>\n\n\"Fish\" & 'chips'  twice\n";
        let html = text_to_html(typed);
        assert!(!html.contains('<') || !html.contains("<script"));
        assert_eq!(
            html,
            "&lt;script&gt;alert(1)&lt;/script&gt;<br><br>&quot;Fish&quot; &amp; &#x27;chips&#x27; &nbsp;twice<br>"
        );
        assert_eq!(html_to_text(&html), typed.trim_end());
        // Indentation and runs of spaces show as typed, and read back.
        let indented = "List:\n  - one\n  - two   three";
        assert_eq!(
            text_to_html(indented),
            "List:<br>&nbsp;&nbsp;- one<br>&nbsp;&nbsp;- two &nbsp;&nbsp;three"
        );
        assert_eq!(html_to_text(&text_to_html(indented)), indented);
    }

    #[test]
    fn html_without_tags_and_odd_entities_stays_readable() {
        assert_eq!(
            html_to_text("Fish &amp chips &unknown; 5 > 3"),
            "Fish &amp chips &unknown; 5 > 3"
        );
        assert_eq!(
            html_to_text("<a href=\"x>y\">Link</a> text<!-- note -->"),
            "Link text"
        );
        assert_eq!(
            html_to_text("<ul><li>One</li><li>Two</li></ul>"),
            "One\nTwo"
        );
        assert_eq!(html_to_text(""), "");
    }

    fn form(start: (u32, u32, u32), end: (u32, u32, u32)) -> Form {
        let point = |(day, hour, minute): (u32, u32, u32)| {
            (
                NaiveDate::from_ymd_opt(2026, 3, day).unwrap(),
                NaiveTime::from_hms_opt(hour, minute, 0).unwrap(),
            )
        };
        Form {
            on: true,
            internal: "  Away  \n".into(),
            external_on: false,
            audience: Audience::All,
            external: String::new(),
            scheduled: true,
            start: point(start),
            end: point(end),
            time_zone: None,
            stored: Stored::default(),
        }
    }

    /// Before every period of the tests.
    fn before() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
    }

    fn kept() -> (DateTime<Utc>, DateTime<Utc>) {
        (at(14, 7, 0), at(19, 6, 0))
    }

    #[test]
    fn the_form_takes_the_computer_zone() {
        let pacific = FixedOffset::west_opt(7 * 3600).unwrap();
        let replies = from_form(form((2, 9, 0), (6, 17, 30)), &pacific, kept(), before()).unwrap();
        assert_eq!(
            replies.start,
            Utc.with_ymd_and_hms(2026, 3, 2, 16, 0, 0).unwrap()
        );
        assert_eq!(
            replies.end,
            Utc.with_ymd_and_hms(2026, 3, 7, 0, 30, 0).unwrap()
        );
        assert_eq!(replies.internal, "Away");
    }

    #[test]
    fn the_end_must_come_after_the_start() {
        assert_eq!(
            from_form(form((6, 9, 0), (6, 9, 0)), &Utc, kept(), before()),
            Err(END_BEFORE_START)
        );
        assert_eq!(
            from_form(form((6, 9, 0), (5, 9, 0)), &Utc, kept(), before()),
            Err(END_BEFORE_START)
        );
    }

    #[test]
    fn a_time_the_clock_skips_is_refused() {
        let berlin = chatsvc::ical::resolve_tzid("Europe/Berlin").unwrap();
        // 29 March 2026: Berlin's clocks go from 02:00 to 03:00.
        assert_eq!(
            from_form(form((29, 2, 30), (30, 9, 0)), &berlin, kept(), before()),
            Err(START_MISSING)
        );
        assert_eq!(
            from_form(form((28, 9, 0), (29, 2, 30)), &berlin, kept(), before()),
            Err(END_MISSING)
        );
    }

    #[test]
    fn replies_that_are_on_need_a_reply() {
        let mut empty = form((2, 9, 0), (6, 17, 30));
        empty.internal = " \n ".into();
        assert_eq!(
            from_form(empty.clone(), &Utc, kept(), before()),
            Err(MESSAGE_MISSING)
        );
        // A wrong time period is said first.
        empty.end = empty.start;
        assert_eq!(
            from_form(empty.clone(), &Utc, kept(), before()),
            Err(END_BEFORE_START)
        );
        empty.on = false;
        assert!(from_form(empty, &Utc, kept(), before()).is_ok());
    }

    #[test]
    fn replies_outside_need_their_reply() {
        let mut outside = form((2, 9, 0), (6, 17, 30));
        outside.external_on = true;
        outside.external = "  ".into();
        assert_eq!(
            from_form(outside.clone(), &Utc, kept(), before()),
            Err(EXTERNAL_MISSING)
        );
        // The reply in your organization is said first.
        outside.internal = String::new();
        assert_eq!(
            from_form(outside.clone(), &Utc, kept(), before()),
            Err(MESSAGE_MISSING)
        );
        outside.internal = "Away".into();
        outside.external = "Away".into();
        assert!(from_form(outside.clone(), &Utc, kept(), before()).is_ok());
        // Off, nothing outside is sent, so nothing is needed.
        outside.external_on = false;
        outside.external = String::new();
        assert!(from_form(outside, &Utc, kept(), before()).is_ok());
    }

    #[test]
    fn an_end_in_the_past_is_refused() {
        let after = Utc.with_ymd_and_hms(2026, 3, 7, 0, 0, 0).unwrap();
        assert_eq!(
            from_form(form((2, 9, 0), (6, 17, 30)), &Utc, kept(), after),
            Err(END_PASSED)
        );
    }

    #[test]
    fn times_left_as_shown_keep_their_instant() {
        let berlin = chatsvc::ical::resolve_tzid("Europe/Berlin").unwrap();
        // 01:30 UTC is the second 02:30 in Berlin on 25 October, and 09:00:30 has seconds:
        // read and saved again, neither moves.
        let kept = (
            at(25, 1, 30),
            Utc.with_ymd_and_hms(2026, 10, 26, 9, 0, 30).unwrap(),
        );
        let mut unchanged = form((1, 0, 0), (1, 0, 0));
        unchanged.start = shown(kept.0, &berlin);
        unchanged.end = shown(kept.1, &berlin);
        let replies = from_form(unchanged.clone(), &berlin, kept, before()).unwrap();
        assert_eq!((replies.start, replies.end), kept);
        // A time picked anew is that minute.
        unchanged.end.1 = NaiveTime::from_hms_opt(11, 0, 0).unwrap();
        let replies = from_form(unchanged, &berlin, kept, before()).unwrap();
        assert_eq!(replies.end, at(26, 10, 0));
    }

    #[test]
    fn without_a_time_period_the_times_are_not_checked() {
        let mut unscheduled = form((6, 9, 0), (5, 9, 0));
        unscheduled.scheduled = false;
        let replies = from_form(unscheduled, &Utc, kept(), before()).unwrap();
        assert!(!replies.scheduled);
        let mut off = form((6, 9, 0), (5, 9, 0));
        off.on = false;
        assert!(from_form(off, &Utc, kept(), before()).is_ok());
    }

    #[test]
    fn replies_are_in_effect_inside_their_period() {
        let mut scheduled = replies();
        assert!(scheduled.in_effect(at(1, 0, 0)));
        assert_eq!(scheduled.next_change(at(1, 0, 0)), None);
        scheduled.scheduled = true;
        assert!(!scheduled.in_effect(at(14, 6, 59)));
        assert_eq!(scheduled.next_change(at(14, 6, 59)), Some(at(14, 7, 0)));
        assert!(scheduled.in_effect(at(14, 7, 0)));
        assert_eq!(scheduled.next_change(at(15, 0, 0)), Some(at(19, 6, 0)));
        assert!(!scheduled.in_effect(at(19, 6, 0)));
        assert_eq!(scheduled.next_change(at(19, 6, 0)), None);
        scheduled.on = false;
        assert!(!scheduled.in_effect(at(15, 0, 0)));
    }

    #[test]
    fn a_new_period_starts_at_the_next_half_hour_for_a_day() {
        assert_eq!(
            default_period(at(14, 9, 10)),
            (at(14, 9, 30), at(15, 9, 30))
        );
        assert_eq!(
            default_period(at(14, 9, 30)),
            (at(14, 10, 0), at(15, 10, 0))
        );
    }
}
