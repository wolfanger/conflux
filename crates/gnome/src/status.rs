//! Your Teams status: what the status button shows, the choices Teams offers and how long they
//! last. Labels and durations follow Rusty Teams (`crates/app-base/src/status_choice.rs` and
//! `crates/app-state/src/own_status.rs`), which follow Teams. The status lives in the Teams
//! account, so it is the same in every Teams client.

use crate::format::{Clock, weekday_short};
use crate::i18n::{gettext_noop, pgettext, pgettext_noop, tr};
use chatsvc::{ForcedAvailability, ForcedKind, PresenceStatus, StatusNote};
use chrono::{DateTime, Datelike, Duration, Local, NaiveTime, TimeZone, Utc};
use teams_core::{Activity, Availability, Presence};

pub const CHOICES: [ForcedKind; 6] = [
    ForcedKind::Available,
    ForcedKind::Busy,
    ForcedKind::DoNotDisturb,
    ForcedKind::BeRightBack,
    ForcedKind::Away,
    ForcedKind::Offline,
];

/// Teams' limit for a status message.
pub const NOTE_LIMIT: usize = 280;

/// The colour of the presence dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    Available,
    Busy,
    DoNotDisturb,
    Away,
    OutOfOffice,
    Offline,
    Unknown,
}

impl Shown {
    pub fn css_class(self) -> &'static str {
        match self {
            Shown::Available => "available",
            Shown::Busy => "busy",
            Shown::DoNotDisturb => "do-not-disturb",
            Shown::Away => "away",
            Shown::OutOfOffice => "out-of-office",
            Shown::Offline => "offline",
            Shown::Unknown => "unknown",
        }
    }

    pub const ALL: [Shown; 7] = [
        Shown::Available,
        Shown::Busy,
        Shown::DoNotDisturb,
        Shown::Away,
        Shown::OutOfOffice,
        Shown::Offline,
        Shown::Unknown,
    ];
}

pub fn shown_for(kind: ForcedKind) -> Shown {
    match kind {
        ForcedKind::Available => Shown::Available,
        ForcedKind::Busy => Shown::Busy,
        ForcedKind::DoNotDisturb => Shown::DoNotDisturb,
        ForcedKind::BeRightBack | ForcedKind::Away => Shown::Away,
        ForcedKind::Offline => Shown::Offline,
    }
}

/// The labels here are English, marked for translation: `presence_text` them where they are shown.
///
/// The label in the list of choices.
pub fn choice_label(kind: ForcedKind) -> &'static str {
    match kind {
        ForcedKind::Away => pgettext_noop("presence", "Appear away"),
        ForcedKind::Offline => pgettext_noop("presence", "Appear offline"),
        other => state_label(other),
    }
}

/// The label of a status once it is set.
pub fn state_label(kind: ForcedKind) -> &'static str {
    match kind {
        ForcedKind::Available => pgettext_noop("presence", "Available"),
        ForcedKind::Busy => pgettext_noop("presence", "Busy"),
        ForcedKind::DoNotDisturb => pgettext_noop("presence", "Do not disturb"),
        ForcedKind::BeRightBack => pgettext_noop("presence", "Be right back"),
        ForcedKind::Away => pgettext_noop("presence", "Away"),
        ForcedKind::Offline => pgettext_noop("presence", "Offline"),
    }
}

/// A presence label as it is shown. The context keeps "Busy" apart from the calendar's.
pub fn presence_text(label: &str) -> String {
    if label.is_empty() {
        return String::new();
    }
    pgettext("presence", label)
}

/// Someone else's presence as the chat list and header show it: the dot and the words, after
/// Rusty Teams (`crates/app-state/src/data.rs`: `shown_presence`, `activity_label`,
/// `PresenceKind::label`). A presence from the cache shows no activity, as it may be over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub shown: Shown,
    pub label: &'static str,
    /// The dot shows on the person's picture in the lists.
    pub badge: bool,
}

impl Seen {
    /// Offline without a device Teams names (it sends no `deviceType`, e.g. for someone who never
    /// signed in): the words stay, the dot goes, as Rusty Teams' `mask_offline_badge` (#1375).
    pub fn without_device(self) -> Seen {
        Seen {
            badge: self.badge && self.shown != Shown::Offline,
            ..self
        }
    }
}

impl Shown {
    pub fn label(self) -> &'static str {
        match self {
            Shown::Available => pgettext_noop("presence", "Available"),
            Shown::Busy => pgettext_noop("presence", "Busy"),
            Shown::DoNotDisturb => pgettext_noop("presence", "Do not disturb"),
            Shown::Away => pgettext_noop("presence", "Away"),
            Shown::OutOfOffice => pgettext_noop("presence", "Out of office"),
            Shown::Offline => pgettext_noop("presence", "Offline"),
            Shown::Unknown => "",
        }
    }

    /// As Rusty Teams keeps it in the presence cache.
    pub fn code(self) -> &'static str {
        match self {
            Shown::Available => "Available",
            Shown::Busy => "Busy",
            Shown::DoNotDisturb => "DoNotDisturb",
            Shown::Away => "Away",
            Shown::OutOfOffice => "OutOfOffice",
            Shown::Offline => "Offline",
            Shown::Unknown => "Unknown",
        }
    }

    pub fn from_code(code: &str) -> Shown {
        Shown::ALL
            .into_iter()
            .find(|shown| shown.code() == code)
            .unwrap_or(Shown::Unknown)
    }
}

pub fn shown_of(presence: &Presence) -> Shown {
    if out_of_office(presence) {
        return Shown::OutOfOffice;
    }
    match presence.availability {
        Availability::Available => Shown::Available,
        Availability::Busy => Shown::Busy,
        Availability::DoNotDisturb => Shown::DoNotDisturb,
        Availability::Away => Shown::Away,
        Availability::Offline => Shown::Offline,
        Availability::Unknown => Shown::Unknown,
    }
}

fn activity_label(activity: Activity) -> &'static str {
    match activity {
        Activity::InACall => pgettext_noop("presence", "In a call"),
        Activity::InAConferenceCall | Activity::InAMeeting => {
            pgettext_noop("presence", "In a meeting")
        }
        Activity::Presenting => pgettext_noop("presence", "Presenting"),
        Activity::OutOfOffice => pgettext_noop("presence", "Out of office"),
    }
}

/// Teams says so beside the availability, or as the activity.
fn out_of_office(presence: &Presence) -> bool {
    presence.out_of_office || presence.activity == Some(Activity::OutOfOffice)
}

/// Someone out of office who is active: Teams names both, as here. Away and offline say only out
/// of office.
fn active_out_of_office_label(presence: &Presence) -> &'static str {
    match (presence.activity, presence.availability) {
        (Some(Activity::InACall), _) => pgettext_noop("presence", "In a call, Out of office"),
        (Some(Activity::InAConferenceCall | Activity::InAMeeting), _) => {
            pgettext_noop("presence", "In a meeting, Out of office")
        }
        (Some(Activity::Presenting), _) => pgettext_noop("presence", "Presenting, Out of office"),
        (_, Availability::Available) => pgettext_noop("presence", "Available, Out of office"),
        (_, Availability::Busy) => pgettext_noop("presence", "Busy, Out of office"),
        (_, Availability::DoNotDisturb) => {
            pgettext_noop("presence", "Do not disturb, Out of office")
        }
        (_, Availability::Away | Availability::Offline | Availability::Unknown) => {
            Shown::OutOfOffice.label()
        }
    }
}

/// A presence Teams just reported.
pub fn seen_live(presence: &Presence) -> Seen {
    let shown = shown_of(presence);
    Seen {
        shown,
        label: if out_of_office(presence) {
            active_out_of_office_label(presence)
        } else {
            presence.activity.map_or(shown.label(), activity_label)
        },
        badge: true,
    }
}

/// A presence from the cache, until Teams answers.
pub fn seen_cached(code: &str) -> Seen {
    let shown = Shown::from_code(code);
    Seen {
        shown,
        label: shown.label(),
        badge: true,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub label: String,
    pub shown: Shown,
    /// "until 17:30" for a status with a duration.
    pub until: Option<String>,
}

/// What the status button says: the status you set, else what Teams works out from your
/// activity.
pub fn summary<Zone: TimeZone>(
    status: &PresenceStatus,
    now: &DateTime<Zone>,
    clock: Clock,
) -> Summary
where
    Zone::Offset: std::fmt::Display,
{
    if let Some(forced) = status.forced {
        return Summary {
            label: presence_text(state_label(forced.kind)),
            shown: shown_for(forced.kind),
            until: forced.expires_at.map(|at| until_label(at, now, clock)),
        };
    }
    let activity = status.activity.as_deref().and_then(Activity::from_service);
    let shown = if status.out_of_office || activity == Some(Activity::OutOfOffice) {
        Shown::OutOfOffice
    } else {
        match Availability::from_service(&status.availability) {
            Availability::Available => Shown::Available,
            Availability::Busy => Shown::Busy,
            Availability::DoNotDisturb => Shown::DoNotDisturb,
            Availability::Away => Shown::Away,
            Availability::Offline => Shown::Offline,
            Availability::Unknown => Shown::Unknown,
        }
    };
    let label = match (activity, shown) {
        (Some(Activity::InACall), _) => pgettext_noop("presence", "In a call"),
        (Some(Activity::InAConferenceCall | Activity::InAMeeting), _) => {
            pgettext_noop("presence", "In a meeting")
        }
        (Some(Activity::Presenting), _) => pgettext_noop("presence", "Presenting"),
        (_, Shown::OutOfOffice) => pgettext_noop("presence", "Out of office"),
        (_, Shown::Available) => pgettext_noop("presence", "Available"),
        (_, Shown::Busy) => pgettext_noop("presence", "Busy"),
        (_, Shown::DoNotDisturb) => pgettext_noop("presence", "Do not disturb"),
        (_, Shown::Away) if status.availability == "BeRightBack" => {
            pgettext_noop("presence", "Be right back")
        }
        (_, Shown::Away) => pgettext_noop("presence", "Away"),
        (_, Shown::Offline) => pgettext_noop("presence", "Offline"),
        (_, Shown::Unknown) => pgettext_noop("presence", "Set status"),
    };
    Summary {
        label: presence_text(label),
        shown,
        until: None,
    }
}

/// "until 17:30" today, "until Fri 17:30" on another day.
pub fn until_label<Zone: TimeZone>(
    expires_at: DateTime<Utc>,
    now: &DateTime<Zone>,
    clock: Clock,
) -> String
where
    Zone::Offset: std::fmt::Display,
{
    let local = expires_at.with_timezone(&now.timezone());
    let clock = clock.time(local.time());
    if local.date_naive() == now.date_naive() {
        tr!("until {clock}", clock = clock)
    } else {
        tr!(
            "until {day} {clock}",
            day = weekday_short(local.date_naive()),
            clock = clock,
        )
    }
}

/// "Reset status after" in Teams' Duration dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusDuration {
    HalfHour,
    OneHour,
    TwoHours,
    Today,
    ThisWeek,
}

impl StatusDuration {
    pub const ALL: [StatusDuration; 5] = [
        StatusDuration::HalfHour,
        StatusDuration::OneHour,
        StatusDuration::TwoHours,
        StatusDuration::Today,
        StatusDuration::ThisWeek,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StatusDuration::HalfHour => gettext_noop("30 minutes"),
            StatusDuration::OneHour => gettext_noop("1 hour"),
            StatusDuration::TwoHours => gettext_noop("2 hours"),
            StatusDuration::Today => gettext_noop("Today"),
            StatusDuration::ThisWeek => gettext_noop("This week"),
        }
    }

    pub fn expires_at<Zone: TimeZone>(self, now: DateTime<Zone>) -> DateTime<Utc> {
        match self {
            StatusDuration::HalfHour => after(&now, Duration::minutes(30)),
            StatusDuration::OneHour => after(&now, Duration::hours(1)),
            StatusDuration::TwoHours => after(&now, Duration::hours(2)),
            StatusDuration::Today => end_of_day(&now),
            StatusDuration::ThisWeek => end_of_week(&now),
        }
    }
}

/// "Clear status message after" in Teams' status message dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteDuration {
    Never,
    OneHour,
    FourHours,
    Today,
    ThisWeek,
}

impl NoteDuration {
    pub const ALL: [NoteDuration; 5] = [
        NoteDuration::Never,
        NoteDuration::OneHour,
        NoteDuration::FourHours,
        NoteDuration::Today,
        NoteDuration::ThisWeek,
    ];
    pub const DEFAULT: NoteDuration = NoteDuration::Today;

    pub fn label(self) -> &'static str {
        match self {
            NoteDuration::Never => gettext_noop("Never"),
            NoteDuration::OneHour => gettext_noop("1 hour"),
            NoteDuration::FourHours => gettext_noop("4 hours"),
            NoteDuration::Today => gettext_noop("Today"),
            NoteDuration::ThisWeek => gettext_noop("This week"),
        }
    }

    pub fn expires_at<Zone: TimeZone>(self, now: DateTime<Zone>) -> Option<DateTime<Utc>> {
        match self {
            NoteDuration::Never => None,
            NoteDuration::OneHour => Some(after(&now, Duration::hours(1))),
            NoteDuration::FourHours => Some(after(&now, Duration::hours(4))),
            NoteDuration::Today => Some(end_of_day(&now)),
            NoteDuration::ThisWeek => Some(end_of_week(&now)),
        }
    }
}

fn after<Zone: TimeZone>(now: &DateTime<Zone>, span: Duration) -> DateTime<Utc> {
    (now.clone() + span).with_timezone(&Utc)
}

fn end_of_local_date<Zone: TimeZone>(now: &DateTime<Zone>, days_ahead: i64) -> DateTime<Utc> {
    let last_moment = NaiveTime::from_hms_milli_opt(23, 59, 59, 999).unwrap_or(NaiveTime::MIN);
    let date = now.date_naive() + Duration::days(days_ahead);
    now.timezone()
        .from_local_datetime(&date.and_time(last_moment))
        .latest()
        .map_or_else(
            || after(now, Duration::days(days_ahead + 1)),
            |moment| moment.with_timezone(&Utc),
        )
}

fn end_of_day<Zone: TimeZone>(now: &DateTime<Zone>) -> DateTime<Utc> {
    end_of_local_date(now, 0)
}

/// Teams' week ends on Saturday.
fn end_of_week<Zone: TimeZone>(now: &DateTime<Zone>) -> DateTime<Utc> {
    let days_since_sunday = i64::from(now.weekday().num_days_from_sunday());
    end_of_local_date(now, 6 - days_since_sunday)
}

pub fn forced(kind: ForcedKind, duration: Option<StatusDuration>) -> ForcedAvailability {
    ForcedAvailability {
        kind,
        expires_at: duration.map(|duration| duration.expires_at(Local::now())),
    }
}

/// The status as it looks right after a change, before Teams confirms it.
pub fn with_forced(status: &PresenceStatus, forced: Option<ForcedAvailability>) -> PresenceStatus {
    let availability = match forced {
        Some(forced) => forced.kind.code().to_owned(),
        None => status.availability.clone(),
    };
    PresenceStatus {
        availability,
        forced,
        ..status.clone()
    }
}

pub fn with_note(status: &PresenceStatus, note: Option<StatusNote>) -> PresenceStatus {
    PresenceStatus {
        note,
        ..status.clone()
    }
}

pub fn clamp_note(text: &str) -> String {
    text.chars().take(NOTE_LIMIT).collect()
}

#[cfg(test)]
mod presence_tests {
    use super::*;

    fn presence(availability: Availability, activity: Option<Activity>) -> Presence {
        Presence {
            availability,
            activity,
            out_of_office: false,
        }
    }

    #[test]
    fn others_show_their_activity_over_their_availability() {
        let in_call = seen_live(&presence(Availability::Busy, Some(Activity::InACall)));
        assert_eq!((in_call.shown, in_call.label), (Shown::Busy, "In a call"));
        let meeting = seen_live(&presence(
            Availability::Busy,
            Some(Activity::InAConferenceCall),
        ));
        assert_eq!(meeting.label, "In a meeting");
        let away = seen_live(&presence(Availability::Away, None));
        assert_eq!((away.shown, away.label), (Shown::Away, "Away"));
        let oof = seen_live(&presence(
            Availability::Available,
            Some(Activity::OutOfOffice),
        ));
        assert_eq!(
            (oof.shown, oof.label),
            (Shown::OutOfOffice, "Available, Out of office")
        );
        let away = seen_live(&Presence {
            out_of_office: true,
            ..presence(Availability::Away, None)
        });
        assert_eq!(
            (away.shown, away.label),
            (Shown::OutOfOffice, "Out of office")
        );
        let calling = seen_live(&Presence {
            out_of_office: true,
            ..presence(Availability::Busy, Some(Activity::InACall))
        });
        assert_eq!(calling.label, "In a call, Out of office");
    }

    #[test]
    fn the_cache_keeps_the_dot_by_its_code() {
        for shown in Shown::ALL {
            assert_eq!(Shown::from_code(shown.code()), shown);
        }
        assert_eq!(seen_cached("DoNotDisturb").label, "Do not disturb");
        assert_eq!(seen_cached("junk").shown, Shown::Unknown);
    }

    #[test]
    fn offline_without_a_device_keeps_its_words_but_not_its_dot() {
        let offline = seen_cached("Offline").without_device();
        assert_eq!((offline.shown, offline.label), (Shown::Offline, "Offline"));
        assert!(!offline.badge);
        assert!(seen_cached("Offline").badge);
        // Only Offline loses its dot.
        let available = seen_live(&presence(Availability::Available, None)).without_device();
        assert!(available.badge);
        assert_eq!(available.label, "Available");
    }
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    fn at(text: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(text).expect("time")
    }

    fn live(availability: &str, activity: Option<&str>) -> PresenceStatus {
        PresenceStatus {
            availability: availability.to_owned(),
            activity: activity.map(str::to_owned),
            ..PresenceStatus::default()
        }
    }

    #[test]
    fn a_set_status_wins_and_says_until_when() {
        let now = at("2026-12-14T10:00:00+01:00");
        let status = with_forced(
            &live("Available", None),
            Some(ForcedAvailability {
                kind: ForcedKind::DoNotDisturb,
                expires_at: Some(StatusDuration::OneHour.expires_at(now)),
            }),
        );
        assert_eq!(
            summary(&status, &now, Clock::Hours24),
            Summary {
                label: "Do not disturb".into(),
                shown: Shown::DoNotDisturb,
                until: Some("until 11:00".into()),
            }
        );
        assert_eq!(status.availability, "DoNotDisturb");
    }

    #[test]
    fn without_a_set_status_the_activity_speaks() {
        let now = at("2026-12-14T10:00:00+01:00");
        assert_eq!(
            summary(&live("Busy", Some("InACall")), &now, Clock::Hours24).label,
            "In a call"
        );
        assert_eq!(
            summary(&live("Busy", Some("InAMeeting")), &now, Clock::Hours24).label,
            "In a meeting"
        );
        assert_eq!(
            summary(&live("AvailableIdle", None), &now, Clock::Hours24).shown,
            Shown::Away
        );
        assert_eq!(
            summary(&live("BeRightBack", None), &now, Clock::Hours24).label,
            "Be right back"
        );
        assert_eq!(
            summary(&live("", None), &now, Clock::Hours24).label,
            "Set status"
        );
    }

    #[test]
    fn appear_away_and_offline_are_the_choices_for_away_and_offline() {
        assert_eq!(choice_label(ForcedKind::Away), "Appear away");
        assert_eq!(choice_label(ForcedKind::Offline), "Appear offline");
        assert_eq!(state_label(ForcedKind::Away), "Away");
        assert_eq!(choice_label(ForcedKind::BeRightBack), "Be right back");
    }

    #[test]
    fn durations_end_today_or_on_saturday() {
        // A Monday.
        let now = at("2026-12-14T10:00:00+01:00");
        let today = StatusDuration::Today.expires_at(now);
        assert_eq!(until_label(today, &now, Clock::Hours24), "until 23:59");
        let week = StatusDuration::ThisWeek.expires_at(now);
        assert_eq!(until_label(week, &now, Clock::Hours24), "until Sat 23:59");
        assert_eq!(
            until_label(week, &now, Clock::Hours12),
            "until Sat 11:59\u{a0}PM"
        );
        assert_eq!(NoteDuration::Never.expires_at(now), None);
        assert_eq!(
            NoteDuration::FourHours.expires_at(now),
            Some(at("2026-12-14T14:00:00+01:00").with_timezone(&Utc))
        );
    }

    #[test]
    fn a_status_message_is_cut_at_the_teams_limit() {
        assert_eq!(clamp_note(&"a".repeat(300)).chars().count(), NOTE_LIMIT);
    }
}
