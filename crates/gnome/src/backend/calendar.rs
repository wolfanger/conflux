//! Calendar requests: a range of events (kept in the cache for the next start), the details of
//! one, Accept / Tentative / Decline, delete, New meeting and Meet now. Follows Rusty Teams'
//! `crates/app-state/src/call/{week,schedule,meeting_create,launcher,join}.rs` for the Teams
//! (Outlook) calendar; the demo keeps a made-up week in memory.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use chatsvc::{Calendar, CalendarEvent, CreatedEvent, EventAttendee, Reply, ResponseType, ShowAs};
use chrono::{DateTime, Duration, Local, NaiveDate, Utc};

use super::{Backend, Engine};
use crate::calendar::{self, Invitee, MeetingDraft, MeetingEdit};
use crate::i18n::{gettext, tr};

pub fn load_failed() -> String {
    gettext("We couldn't load your calendar.")
}

/// The error for the user; the log gets its kind only, the text can hold ids and names.
fn failed(error: chatsvc::Error) -> String {
    let reason = match &error {
        chatsvc::Error::Session(session::Error::Api { status, .. }) => format!("HTTP {status}"),
        _ => "no usable answer".to_owned(),
    };
    log::warn!("calendar request failed: {reason}");
    error.to_string()
}

/// Whether the event as Teams has it now is still one meeting that takes place. One that became a
/// series meanwhile has the series' id: the change would land on all of it.
fn can_still_change(event: &serde_json::Value) -> bool {
    event.get("type").and_then(|kind| kind.as_str()) != Some("seriesMaster")
        && event.get("isCancelled").and_then(|flag| flag.as_bool()) != Some(true)
}

/// Rusty Teams' `err_edit_outdated`.
fn changed_elsewhere() -> String {
    gettext(
        "This meeting was changed elsewhere, or not all of it could be read. Open it again, or \
         change its details and people in Outlook.",
    )
}

pub fn response_failed() -> String {
    gettext("Could not send your response")
}

pub fn delete_failed() -> String {
    gettext("Could not delete the meeting")
}

pub fn meet_now_failed() -> String {
    gettext("Could not start the meeting")
}

fn not_connected() -> String {
    gettext("Not connected to Teams yet")
}

/// Upstream's subject for Meet now.
const MEET_NOW_SUBJECT: &str = "Meet now";
/// The cache keeps three months back and a year ahead, as Rusty Teams does.
const CACHE_KEEP_DAYS: i64 = 90;
const CACHE_KEEP_AHEAD_DAYS: i64 = 365;

impl Backend {
    pub(super) fn live_engine(&self) -> Result<Arc<Engine>, String> {
        self.engine
            .as_ref()
            .and_then(|engine| engine.borrow().clone())
            .ok_or_else(not_connected)
    }

    /// What the cache has for the range, to show before the network answers.
    pub fn cached_events(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<CalendarEvent> {
        if self.demo {
            return Vec::new();
        }
        let payloads = self
            .store
            .cached_calendar_events(from, to)
            .unwrap_or_else(|error| {
                log::warn!("calendar cache not read: {error}");
                Vec::new()
            });
        payloads
            .iter()
            .filter_map(|payload| serde_json::from_str(payload).ok())
            .collect()
    }

    /// The events of a range, from Teams; saved to the cache.
    pub async fn load_events(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<CalendarEvent>, String> {
        if self.demo {
            return Ok(demo_events(from, to));
        }
        let engine = self.live_engine()?;
        let store = self.store.clone();
        crate::runtime::run(async move {
            let events = Calendar::new(engine.remote().session())
                .calendar_view(from, to)
                .await
                .map_err(|error| error.to_string())?;
            save_cache(&store, from, to, &events);
            Ok(events)
        })
        .await
        .unwrap_or_else(|| Err(load_failed()))
    }

    /// The event with its attendees, location and description, which the list leaves out.
    pub async fn event_details(&self, event: &CalendarEvent) -> Result<CalendarEvent, String> {
        if self.demo {
            return Ok(event.clone());
        }
        let engine = self.live_engine()?;
        let mut event = event.clone();
        crate::runtime::run(async move {
            let details = Calendar::new(engine.remote().session())
                .event_details(&event.object_id, calendar::own_uid(&event).as_deref())
                .await
                .map_err(|error| error.to_string())?;
            chatsvc::apply_event_details(&mut event, &details);
            Ok(event)
        })
        .await
        .unwrap_or_else(|| Err(load_failed()))
    }

    /// Accept, Tentative or Decline, sent to the organizer as Teams does by default.
    pub async fn respond(&self, event: &CalendarEvent, reply: Reply) -> Result<(), String> {
        if self.demo {
            demo_state()
                .responses
                .insert(event.object_id.clone(), response_for(reply));
            return Ok(());
        }
        let engine = self.live_engine()?;
        let (id, uid) = (event.object_id.clone(), calendar::own_uid(event));
        crate::runtime::run(async move {
            Calendar::new(engine.remote().session())
                .respond(&id, uid.as_deref(), reply, true, "")
                .await
                .map_err(|error| error.to_string())
        })
        .await
        .unwrap_or_else(|| Err(response_failed()))
    }

    /// Answers with another time, which the organizer can take. `reply`: Tentative or Decline,
    /// Teams takes no proposal with an accept.
    pub async fn propose_new_time(
        &self,
        event: &CalendarEvent,
        reply: Reply,
        time: chatsvc::ProposedTime,
        comment: String,
    ) -> Result<(), String> {
        if self.demo {
            return self.respond(event, reply).await;
        }
        let engine = self.live_engine()?;
        let (id, uid) = (event.object_id.clone(), calendar::own_uid(event));
        crate::runtime::run(async move {
            Calendar::new(engine.remote().session())
                .propose_new_time(&id, uid.as_deref(), reply, time, &comment)
                .await
                .map_err(failed)
        })
        .await
        .unwrap_or_else(|| Err(response_failed()))
    }

    /// Deletes the event. With a `note` it is a meeting you organize that is called off: everyone
    /// invited gets the cancellation with it. `series`: every meeting of its series, not only this.
    pub async fn delete_event(
        &self,
        event: &CalendarEvent,
        note: Option<String>,
        series: bool,
    ) -> Result<(), String> {
        let (id, uid) = delete_target(event, series);
        if self.demo {
            let mut state = demo_state();
            state.deleted.insert(id);
            state
                .created
                .retain(|created| created.object_id != event.object_id);
            return Ok(());
        }
        let engine = self.live_engine()?;
        crate::runtime::run(async move {
            let calendar = Calendar::new(engine.remote().session());
            match note {
                Some(note) => calendar.cancel_event(&id, uid.as_deref(), &note).await,
                None => calendar.delete_event(&id, uid.as_deref()).await,
            }
            .map_err(|error| error.to_string())
        })
        .await
        .unwrap_or_else(|| Err(delete_failed()))
    }

    /// Creates a Teams meeting and invites the people. Their addresses are looked up when only
    /// the person is known, and the times go in your mailbox's time zone, as in Rusty Teams.
    pub async fn create_meeting(&self, draft: MeetingDraft) -> Result<CreatedEvent, String> {
        if self.demo {
            let mut state = demo_state();
            state.serial += 1;
            let event = demo_created(&draft, state.serial);
            let created = CreatedEvent {
                id: event.object_id.clone(),
                ical_uid: None,
                join_url: event.join_url.clone(),
            };
            state.created.push(event);
            return Ok(created);
        }
        let engine = self.live_engine()?;
        crate::runtime::run(async move {
            let graph = engine.remote();
            let attendees = attendees(graph, &draft.people).await?;
            let event = new_event(draft, mailbox_zone(graph).await, attendees);
            Calendar::new(graph.session())
                .create_event(&event)
                .await
                .map_err(failed)
        })
        .await
        .unwrap_or_else(|| Err(gettext("The request was cancelled.")))
    }

    /// A meeting of yours with its full text and people, read fresh from Teams for an edit.
    pub async fn event_for_edit(&self, event: &CalendarEvent) -> Result<MeetingEdit, String> {
        if self.demo {
            return Ok(MeetingEdit::new(event.clone()));
        }
        let engine = self.live_engine()?;
        let mut event = event.clone();
        crate::runtime::run(async move {
            let details = Calendar::new(engine.remote().session())
                .event_details(&event.object_id, calendar::own_uid(&event).as_deref())
                .await
                .map_err(failed)?;
            if !can_still_change(&details) {
                return Err(changed_elsewhere());
            }
            // A text deleted elsewhere must not come back with the edit.
            event.body_html = None;
            chatsvc::apply_event_details(&mut event, &details);
            chatsvc::apply_event_schedule(&mut event, &details);
            if let Some(all_day) = details.get("isAllDay").and_then(|value| value.as_bool()) {
                event.all_day = all_day;
            }
            Ok(MeetingEdit::new(event))
        })
        .await
        .unwrap_or_else(|| Err(load_failed()))
    }

    /// Saves an edit: only what changed goes to Teams, which tells everyone invited. Of a series
    /// only this meeting changes.
    pub async fn update_meeting(
        &self,
        edit: &MeetingEdit,
        draft: MeetingDraft,
    ) -> Result<(), String> {
        if self.demo {
            let event = demo_edited(edit, &draft);
            demo_state().edited.insert(event.object_id.clone(), event);
            return Ok(());
        }
        let engine = self.live_engine()?;
        let edit = edit.clone();
        crate::runtime::run(async move {
            let graph = engine.remote();
            let zone = mailbox_zone(graph).await;
            let original = edit.original(&Local);
            let before = attendees(graph, &original.people).await?;
            let original = with_roles(new_event(original, zone.clone(), before), &edit);
            let after = attendees(graph, &draft.people).await?;
            let edited = with_roles(new_event(draft, zone, after), &edit);
            let calendar = Calendar::new(graph.session());
            let (id, current) = calendar
                .event_for_update(
                    &edit.event.object_id,
                    calendar::own_uid(&edit.event).as_deref(),
                )
                .await
                .map_err(failed)?;
            if !can_still_change(&current) {
                return Err(changed_elsewhere());
            }
            let patch = chatsvc::event_update_body(&original, &edited, &current)
                .ok_or_else(changed_elsewhere)?;
            calendar.update_event(&id, patch).await.map_err(failed)
        })
        .await
        .unwrap_or_else(|| Err(gettext("The request was cancelled.")))
    }

    /// Forwards a meeting someone else organizes to more people, with an optional note: the
    /// occurrence, or its whole series. As Rusty Teams' `forward_event`; the demo forwards
    /// nothing.
    pub async fn forward_event(
        &self,
        event: &CalendarEvent,
        series: bool,
        people: Vec<Invitee>,
        comment: String,
    ) -> Result<(), String> {
        if self.demo {
            return Ok(());
        }
        let engine = self.live_engine()?;
        let (event_id, ical_uid) = calendar::forward_target(event, series);
        crate::runtime::run(async move {
            let graph = engine.remote();
            let recipients = attendees(graph, &people).await?;
            Calendar::new(graph.session())
                .forward(&event_id, ical_uid.as_deref(), &recipients, &comment)
                .await
                .map_err(|error| error.to_string())
        })
        .await
        .unwrap_or_else(|| Err(gettext("The request was cancelled.")))
    }

    /// The mailbox's Outlook categories with a color: name to color preset, as Rusty Teams'
    /// `load_categories`. None when they cannot be read.
    pub async fn category_presets(&self) -> Option<HashMap<String, u8>> {
        if self.demo {
            return Some(demo_category_presets());
        }
        let engine = self.live_engine().ok()?;
        let read = crate::runtime::run(async move { engine.remote().master_categories().await });
        match read.await? {
            Ok(categories) => Some(
                categories
                    .into_iter()
                    .filter_map(|category| Some((category.name, category.preset?)))
                    .collect(),
            ),
            Err(error) => {
                log::info!("calendar: Outlook categories not read: {error}");
                None
            }
        }
    }

    /// Meet now: a new meeting to join at once; its link.
    pub async fn meet_now(&self) -> Result<String, String> {
        if self.demo {
            return Ok(demo_join_url("meetnow"));
        }
        let engine = self.live_engine()?;
        crate::runtime::run(async move {
            Calendar::new(engine.remote().session())
                .create_meet_now(MEET_NOW_SUBJECT)
                .await
                .map_err(|error| error.to_string())
        })
        .await
        .unwrap_or_else(|| Err(meet_now_failed()))
    }
}

fn response_for(reply: Reply) -> ResponseType {
    match reply {
        Reply::Accept => ResponseType::Accepted,
        Reply::Tentative => ResponseType::Tentative,
        Reply::Decline => ResponseType::Declined,
    }
}

fn cache_key(event: &CalendarEvent) -> String {
    format!(
        "{}:{}:{}@{}",
        event.source.label(),
        event.account_id.as_deref().unwrap_or_default(),
        event.object_id,
        event.start.timestamp()
    )
}

fn save_cache(
    store: &store::Store,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    events: &[CalendarEvent],
) {
    let rows: Vec<store::CachedCalendarEvent> = events
        .iter()
        .filter_map(|event| {
            Some(store::CachedCalendarEvent {
                key: cache_key(event),
                start: event.start,
                end: event.end,
                payload: serde_json::to_string(event).ok()?,
            })
        })
        .collect();
    let now = Utc::now();
    let keep = (
        now - Duration::days(CACHE_KEEP_DAYS),
        now + Duration::days(CACHE_KEEP_AHEAD_DAYS),
    );
    if let Err(error) = store.replace_calendar_events(from, to, &rows, keep) {
        log::warn!("calendar cache not saved: {error}");
    }
}

/// The demo's calendar changes: answers, deleted events and new meetings.
#[derive(Default)]
struct DemoState {
    anchor: Option<DateTime<Utc>>,
    responses: HashMap<String, ResponseType>,
    deleted: HashSet<String>,
    created: Vec<CalendarEvent>,
    /// Your meetings as you changed them, by id.
    edited: HashMap<String, CalendarEvent>,
    serial: u64,
}

fn demo_state() -> std::sync::MutexGuard<'static, DemoState> {
    static STATE: std::sync::LazyLock<Mutex<DemoState>> = std::sync::LazyLock::new(Mutex::default);
    STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A link the demo's meetings accept, in the format of upstream's demo.
fn demo_join_url(id: &str) -> String {
    format!(
        "https://teams.microsoft.com/l/meetup-join/19%3ameeting_{id}%40thread.v2/0?context=%7b%22Tid%22%3a%22demo-tenant%22%2c%22Oid%22%3a%22demo-organizer%22%7d"
    )
}

const MEI: &str = "Mei Lin";
const JONAS: &str = "Jonas Weber";
const PRIYA: &str = "Priya Natarajan";
const TOMAS: &str = "Tomás Ortega";
const YOU: &str = "Sam Sample";

/// Some demo meetings carry an Outlook category, as in Rusty Teams' demo.
fn demo_categories(subject: &str) -> Vec<String> {
    let name = match subject {
        "Design review" => "Blue category",
        "Planning" => "Green category",
        "Sprint retro" => "Purple category",
        "Architecture deep dive" => "Orange category",
        _ => return Vec::new(),
    };
    vec![name.to_owned()]
}

/// The demo's categories with their Outlook color presets.
fn demo_category_presets() -> HashMap<String, u8> {
    [
        ("Blue category", 7),
        ("Green category", 4),
        ("Purple category", 8),
        ("Orange category", 1),
    ]
    .into_iter()
    .map(|(name, preset)| (name.to_owned(), preset))
    .collect()
}

fn demo_meeting(
    id: String,
    subject: &str,
    start: DateTime<Utc>,
    minutes: i64,
    organizer: &str,
    response: ResponseType,
) -> CalendarEvent {
    let show_as = match response {
        _ if subject.starts_with("Following: ") => ShowAs::Free,
        ResponseType::Tentative | ResponseType::NotResponded => ShowAs::Tentative,
        _ => ShowAs::Busy,
    };
    CalendarEvent {
        join_url: Some(demo_join_url(&id)),
        object_id: id,
        subject: subject.to_owned(),
        start,
        end: start + Duration::minutes(minutes),
        online: true,
        organizer_name: Some(organizer.to_owned()),
        response,
        show_as,
        location: Some("Microsoft Teams meeting".to_owned()),
        categories: demo_categories(subject),
        ..Default::default()
    }
}

/// The meetings close to the demo's start: one starting in three minutes, so Join and the
/// reminder show up, and some later today and tomorrow. Upstream's `demo_events`.
fn demo_near(anchor: DateTime<Utc>) -> Vec<CalendarEvent> {
    let near = |id: &str, subject: &str, from_now: i64, minutes: i64, organizer: &str, response| {
        demo_meeting(
            format!("demo-near-{id}"),
            subject,
            anchor + Duration::minutes(from_now),
            minutes,
            organizer,
            response,
        )
    };
    let mut sync = near("sync", "Weekly sync", 3, 30, MEI, ResponseType::Accepted);
    sync.thread_id = Some("demo-chat-sync".to_owned());
    sync.series = true;
    sync.series_master_id = Some("demo-sync-series".to_owned());
    // A meeting of your own with a guest: calling it off asks for a note.
    let mut roadmap = near(
        "roadmap",
        "Roadmap sync",
        420,
        45,
        YOU,
        ResponseType::Organizer,
    );
    roadmap.series = true;
    roadmap.series_master_id = Some("demo-roadmap-series".to_owned());
    roadmap.attendees = [
        (YOU, ResponseType::Organizer),
        (JONAS, ResponseType::Accepted),
    ]
    .map(|(name, response)| EventAttendee {
        name: name.to_owned(),
        address: Some(demo_address(name)),
        response,
        required: true,
    })
    .to_vec();
    vec![
        sync,
        near(
            "design",
            "Design review",
            240,
            60,
            JONAS,
            ResponseType::NotResponded,
        ),
        roadmap,
        near(
            "planning",
            "Planning",
            1700,
            45,
            PRIYA,
            ResponseType::Tentative,
        ),
    ]
}

/// A working week of meetings, with overlaps and all-day events. Upstream's `demo_week`.
fn demo_week(monday: NaiveDate) -> Vec<CalendarEvent> {
    let slots: [(&str, &str, i64, i64, i64, ResponseType); 8] = [
        (
            "Team standup",
            MEI,
            0,
            9 * 60 + 30,
            15,
            ResponseType::Accepted,
        ),
        (
            "Release review",
            YOU,
            0,
            11 * 60,
            60,
            ResponseType::Organizer,
        ),
        (
            "Customer sync",
            PRIYA,
            0,
            11 * 60 + 30,
            60,
            ResponseType::NotResponded,
        ),
        (
            "Team standup",
            MEI,
            1,
            9 * 60 + 30,
            15,
            ResponseType::Accepted,
        ),
        (
            "Architecture deep dive",
            TOMAS,
            2,
            14 * 60,
            90,
            ResponseType::Tentative,
        ),
        ("1:1 Jonas", JONAS, 3, 10 * 60, 30, ResponseType::Accepted),
        (
            "Following: Design office hours",
            TOMAS,
            3,
            13 * 60,
            60,
            ResponseType::Tentative,
        ),
        ("Sprint retro", MEI, 4, 15 * 60, 60, ResponseType::Accepted),
    ];
    let mut events: Vec<CalendarEvent> = slots
        .iter()
        .enumerate()
        .map(
            |(index, (subject, organizer, day, minute, minutes, response))| {
                let start = calendar::midnight(monday + Duration::days(*day), &Local)
                    + Duration::minutes(*minute);
                let mut event = demo_meeting(
                    format!("demo-week-{monday}-{index}"),
                    subject,
                    start,
                    *minutes,
                    organizer,
                    *response,
                );
                if *subject == "1:1 Jonas" {
                    with_demo_details(&mut event);
                }
                event
            },
        )
        .collect();
    let all_day = |id: &str, subject: &str, first: i64, days: i64, show_as| CalendarEvent {
        object_id: format!("demo-week-{monday}-{id}"),
        subject: subject.to_owned(),
        start: calendar::midnight(monday + Duration::days(first), &Local),
        end: calendar::midnight(monday + Duration::days(first + days), &Local),
        all_day: true,
        show_as,
        // Your own entries: no Accept or Decline on them.
        response: ResponseType::Organizer,
        ..Default::default()
    };
    events.push(all_day(
        "offsite",
        "Team offsite",
        3,
        5,
        ShowAs::WorkingElsewhere,
    ));
    events.push(all_day("away", "Mei Lin away", 1, 1, ShowAs::OutOfOffice));
    events
}

/// What to delete: the event, or its whole series by the series' own id. An event's iCal UID finds
/// it when Graph does not know the id; for a series it would find one meeting, so it is left out.
fn delete_target(event: &CalendarEvent, series: bool) -> (String, Option<String>) {
    match event.series_master_id.as_ref().filter(|_| series) {
        Some(master) => (master.clone(), None),
        None => (event.object_id.clone(), calendar::own_uid(event)),
    }
}

/// One meeting with the roster and description a real invitation has, for the details.
fn with_demo_details(event: &mut CalendarEvent) {
    let attendee = |name: &str, response, required| EventAttendee {
        name: name.to_owned(),
        address: None,
        response,
        required,
    };
    event.attendees = vec![
        attendee(JONAS, ResponseType::Organizer, true),
        attendee(YOU, ResponseType::Accepted, true),
        attendee(MEI, ResponseType::Accepted, true),
        attendee(PRIYA, ResponseType::Tentative, true),
        attendee(TOMAS, ResponseType::NotResponded, false),
    ];
    event.body_html = Some(
        "<p>Release 42 follow-up and the hiring plan.</p>\
         <p>________________________________________________________________________________</p>\
         <p><b>Microsoft Teams meeting</b></p>\
         <p>Meeting ID: 123 456 789 0<br>Passcode: demo</p>"
            .to_owned(),
    );
}

fn demo_created(draft: &MeetingDraft, serial: u64) -> CalendarEvent {
    let mut event = demo_meeting(
        format!("demo-new-{serial}"),
        &draft.subject,
        draft.start,
        (draft.end - draft.start).num_minutes(),
        YOU,
        ResponseType::Organizer,
    );
    event.show_as = draft.show_as;
    event.attendees = draft
        .people
        .iter()
        .map(|person| EventAttendee {
            name: person.name.clone(),
            address: Some(demo_mail(person)),
            response: ResponseType::NotResponded,
            required: true,
        })
        .collect();
    event.body_html = demo_body(&draft.details);
    event
}

fn demo_address(name: &str) -> String {
    format!("{}@demo.example", name.to_lowercase().replace(' ', "."))
}

fn demo_mail(person: &Invitee) -> String {
    let mail = person.mail.clone();
    mail.unwrap_or_else(|| demo_address(&person.name))
}

fn demo_body(details: &str) -> Option<String> {
    (!details.is_empty()).then(|| {
        details
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('\n', "<br>")
    })
}

/// People who stay keep their answers, as in Teams; who is removed is gone.
fn demo_edited(edit: &MeetingEdit, draft: &MeetingDraft) -> CalendarEvent {
    let mut event = edit.event.clone();
    event.subject = draft.subject.clone();
    (event.start, event.end) = (draft.start, draft.end);
    event.show_as = draft.show_as;
    let invited: Vec<(String, &Invitee)> = draft
        .people
        .iter()
        .map(|person| (demo_mail(person), person))
        .collect();
    let organizer = event.clone();
    event.attendees.retain(|attendee| {
        organizer.is_organizer(attendee)
            || invited
                .iter()
                .any(|(mail, _)| attendee.address.as_ref() == Some(mail))
    });
    for (mail, person) in invited {
        if !event
            .attendees
            .iter()
            .any(|attendee| attendee.address.as_ref() == Some(&mail))
        {
            event.attendees.push(EventAttendee {
                name: person.name.clone(),
                address: Some(mail),
                response: ResponseType::NotResponded,
                required: true,
            });
        }
    }
    if draft.details.trim() != edit.details.trim() {
        event.body_html = demo_body(&draft.details);
    }
    event
}

/// The demo's events in a range: its weeks, the meetings near the start, and your changes.
fn demo_events(from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<CalendarEvent> {
    let mut state = demo_state();
    let anchor = *state.anchor.get_or_insert_with(Utc::now);
    let mut events = demo_near(anchor);
    let mut monday = calendar::week_start(calendar::local_date(from, &Local));
    while calendar::midnight(monday, &Local) < to {
        events.extend(demo_week(monday));
        monday += Duration::weeks(1);
    }
    events.extend(state.created.iter().cloned());
    events.retain(|event| !state.edited.contains_key(&event.object_id));
    events.extend(state.edited.values().cloned());
    events.retain(|event| {
        let deleted = |id: &String| state.deleted.contains(id);
        event.end > from
            && event.start < to
            && !deleted(&event.object_id)
            && !event.series_master_id.as_ref().is_some_and(deleted)
    });
    for event in &mut events {
        event.allow_time_proposals = Some(true);
        if let Some(response) = state.responses.get(&event.object_id) {
            event.response = *response;
        }
    }
    events.sort_by_key(|event| (event.start, event.end));
    events
}

/// The people's addresses, looked up when only the person is known, as Rusty Teams'
/// `attendee_for`.
async fn attendees(
    graph: &graph::Graph,
    people: &[Invitee],
) -> Result<Vec<chatsvc::Attendee>, String> {
    let mut attendees: Vec<chatsvc::Attendee> = Vec::with_capacity(people.len());
    for invitee in people {
        let looked_up = match (&invitee.mail, &invitee.user_id) {
            (None, Some(user_id)) => graph.user_mail(user_id).await.ok().flatten(),
            _ => None,
        };
        let address = invitee
            .mail
            .clone()
            .or(looked_up)
            .ok_or_else(|| tr!("No email address found for {name}.", name = invitee.name))?;
        // The same person can be picked from the chats and be there with their address.
        if attendees
            .iter()
            .any(|known| known.address.eq_ignore_ascii_case(&address))
        {
            continue;
        }
        attendees.push(chatsvc::Attendee {
            name: invitee.name.clone(),
            address,
        });
    }
    Ok(attendees)
}

/// Your mailbox's time zone, in which Teams reads the times.
async fn mailbox_zone(graph: &graph::Graph) -> Option<String> {
    let me = graph.me().await.ok()?;
    let mail = me.mail.or(me.user_principal_name)?;
    graph.time_zone_name(&mail).await.ok().flatten()
}

/// Who was optional stays optional.
fn with_roles(mut event: chatsvc::NewEvent, edit: &MeetingEdit) -> chatsvc::NewEvent {
    let people = std::mem::take(&mut event.attendees);
    (event.optional_attendees, event.attendees) = people
        .into_iter()
        .partition(|person| edit.is_optional(&person.address));
    event
}

/// The event for a New meeting, its times as wall-clock times in the mailbox's zone, as Rusty
/// Teams' `draft_from_form` (112b8117). Teams reads them in that zone, so times picked on a
/// computer in another zone are moved into it first, or everyone is invited for the wrong hour
/// and a repeating meeting repeats on the wrong days. `day_shift`: how many days the mailbox
/// date is ahead of the picked one, so Monday to Friday stays the picked weekdays. A zone that
/// neither table knows is left out: the times then go in UTC, which keeps the moment.
fn new_event(
    draft: MeetingDraft,
    time_zone_name: Option<String>,
    attendees: Vec<chatsvc::Attendee>,
) -> chatsvc::NewEvent {
    let in_zone = |name: &str, moment: DateTime<Utc>| {
        teams_core::local_time(name, moment)
            .map(|local| local.naive_local())
            // IANA names and Windows zones the table does not list.
            .or_else(|| {
                chatsvc::ical::resolve_tzid(name)
                    .map(|zone| moment.with_timezone(&zone).naive_local())
            })
    };
    let zoned = time_zone_name.and_then(|name| {
        let start = in_zone(&name, draft.start)?;
        let end = in_zone(&name, draft.end)?;
        Some((name, start, end))
    });
    let (time_zone_name, local_start, local_end) = match zoned {
        Some((name, start, end)) => (Some(name), start, end),
        None => (None, draft.local_start, draft.local_end),
    };
    chatsvc::NewEvent {
        subject: draft.subject,
        start: draft.start,
        end: draft.end,
        day_shift: (local_start.date() - draft.local_start.date()).num_days(),
        local_start,
        local_end,
        time_zone_name,
        attendees,
        optional_attendees: Vec::new(),
        rooms: Vec::new(),
        repeat: draft.repeat,
        details: draft.details,
        show_as: draft.show_as,
        location: None,
        options: chatsvc::EventOptions {
            repeat_until: draft.repeat_until,
            ..chatsvc::EventOptions::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::Repeat;
    use chrono::{FixedOffset, NaiveTime, TimeZone};
    use serde_json::json;

    use super::*;
    use crate::calendar::RepeatChoice;

    fn weekly(first: NaiveDate) -> Repeat {
        RepeatChoice::Weekly.starting(first)
    }

    fn weekdays(first: NaiveDate) -> Repeat {
        RepeatChoice::Weekdays.starting(first)
    }

    /// Picked on a computer in Pacific daylight time (UTC-7).
    fn pacific_draft(
        date: NaiveDate,
        start: (u32, u32),
        end: (u32, u32),
        repeat: Repeat,
    ) -> MeetingDraft {
        draft_at(
            FixedOffset::west_opt(7 * 3600).unwrap(),
            date,
            start,
            end,
            repeat,
        )
    }

    /// Picked on a computer whose clock is `offset` from UTC.
    fn draft_at(
        offset: FixedOffset,
        date: NaiveDate,
        start: (u32, u32),
        end: (u32, u32),
        repeat: Repeat,
    ) -> MeetingDraft {
        let time = |(hour, minute)| NaiveTime::from_hms_opt(hour, minute, 0).unwrap();
        calendar::draft_from_form(
            calendar::FormValues {
                subject: "Planning".into(),
                date,
                start: time(start),
                end: time(end),
                repeat,
                repeat_until: None,
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
            },
            &offset,
        )
        .unwrap()
    }

    fn day(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, day).unwrap()
    }

    fn berlin(draft: MeetingDraft) -> chatsvc::NewEvent {
        new_event(draft, Some("W. Europe Standard Time".into()), Vec::new())
    }

    #[test]
    fn a_computer_in_another_zone_than_the_mailbox_keeps_the_picked_moment() {
        let event = berlin(pacific_draft(day(14), (11, 0), (11, 30), Repeat::Never));
        assert_eq!(
            event.start,
            Utc.with_ymd_and_hms(2026, 10, 14, 18, 0, 0).unwrap()
        );
        // 18:00 UTC is 20:00 in Berlin summer time, the wall-clock time sent with that zone.
        assert_eq!(event.local_start.to_string(), "2026-10-14 20:00:00");
        assert_eq!(event.local_end.to_string(), "2026-10-14 20:30:00");
        assert_eq!(event.day_shift, 0);
        assert_eq!(
            event.time_zone_name.as_deref(),
            Some("W. Europe Standard Time")
        );
    }

    #[test]
    fn a_series_is_deleted_by_its_own_id_and_one_meeting_by_its_own() {
        let mut event = demo_near(Utc::now())
            .into_iter()
            .find(|event| event.subject == "Roadmap sync")
            .expect("the demo has it");
        event.ical_uid = Some("uid".to_owned());
        // Without the calendar id, which the whole series shares.
        let one = (event.object_id.clone(), None);
        assert_eq!(delete_target(&event, false), one);
        let series = ("demo-roadmap-series".to_owned(), None);
        assert_eq!(delete_target(&event, true), series);
        event.series_master_id = None;
        event.series = false;
        let one = (event.object_id.clone(), Some("uid".to_owned()));
        assert_eq!(delete_target(&event, true), one, "no series to delete");
    }

    const BODY: &str = "<div>Agenda</div><div>________________</div>\
                        <div>Join: https://teams.microsoft.com/meet/1</div>";

    fn own_meeting() -> MeetingEdit {
        let person = |name: &str, response, required| EventAttendee {
            name: name.to_owned(),
            address: Some(demo_address(name)),
            response,
            required,
        };
        MeetingEdit::new(CalendarEvent {
            object_id: "id".into(),
            subject: "Planning".into(),
            start: Utc.with_ymd_and_hms(2026, 12, 14, 14, 10, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 14, 15, 0, 0).unwrap(),
            response: ResponseType::Organizer,
            organizer_name: Some(YOU.into()),
            organizer_address: Some(demo_address(YOU)),
            body_html: Some(BODY.into()),
            attendees: vec![
                person(YOU, ResponseType::Organizer, true),
                person(MEI, ResponseType::Accepted, true),
                person(JONAS, ResponseType::Accepted, false),
            ],
            ..Default::default()
        })
    }

    /// What goes to Teams when the form is saved with `change`.
    fn sent(change: impl FnOnce(&mut calendar::FormValues)) -> serde_json::Value {
        let edit = own_meeting();
        let original = edit.original(&Utc);
        let mut values = calendar::FormValues {
            subject: original.subject.clone(),
            date: original.local_start.date(),
            start: original.local_start.time(),
            end: original.local_end.time(),
            repeat: Repeat::Never,
            repeat_until: None,
            details: original.details.clone(),
            show_as: original.show_as,
            people: original.people.clone(),
        };
        change(&mut values);
        let event = |draft: MeetingDraft| {
            let people = draft.people.iter().map(|person| chatsvc::Attendee {
                name: person.name.clone(),
                address: person.mail.clone().unwrap(),
            });
            let people = people.collect();
            with_roles(new_event(draft, None, people), &edit)
        };
        let edited = event(edit.edited(values, &Utc).unwrap());
        let on_server = |name: &str, role: &str| {
            json!({"type": role, "status": {"response": "accepted"},
                   "emailAddress": {"name": name, "address": demo_address(name)}})
        };
        let current = json!({
            "isOnlineMeeting": true,
            "body": {"contentType": "html", "content": BODY},
            "attendees": [on_server(MEI, "required"), on_server(JONAS, "optional"),
                          on_server("Room 1", "resource")],
        });
        chatsvc::event_update_body(&event(original), &edited, &current).unwrap()
    }

    #[test]
    fn an_edit_sends_only_what_changed() {
        assert_eq!(sent(|_| ()), json!({}));
        assert_eq!(
            sent(|form| form.subject = "Plan".into()),
            json!({"subject": "Plan"})
        );
        let later = sent(|form| form.end = NaiveTime::from_hms_opt(15, 30, 0).unwrap());
        assert_eq!(later.as_object().unwrap().len(), 1);
        assert_eq!(later["end"]["dateTime"], "2026-12-14T15:30:00");
    }

    #[test]
    fn a_meeting_that_became_a_series_or_was_called_off_is_not_changed() {
        assert!(can_still_change(
            &json!({"type": "singleInstance", "isCancelled": false})
        ));
        assert!(can_still_change(&json!({"type": "occurrence"})));
        assert!(!can_still_change(&json!({"type": "seriesMaster"})));
        assert!(!can_still_change(
            &json!({"type": "exception", "isCancelled": true})
        ));
    }

    #[test]
    fn edited_details_keep_the_join_link() {
        let sent = sent(|form| form.details = "New agenda".into());
        let body = sent["body"]["content"].as_str().unwrap();
        assert!(body.contains("New agenda"), "{body}");
        assert!(body.contains("https://teams.microsoft.com/meet/1"));
        assert!(!body.contains("<div>Agenda"));
    }

    #[test]
    fn edited_people_keep_their_roles_and_the_rooms() {
        let sent = sent(|form| {
            form.people.retain(|person| person.name != MEI);
            form.people.push(Invitee {
                user_id: None,
                name: PRIYA.into(),
                mail: Some(demo_address(PRIYA)),
            });
        });
        assert_eq!(sent.as_object().unwrap().len(), 1);
        let people: Vec<_> = sent["attendees"]
            .as_array()
            .unwrap()
            .iter()
            .map(|person| {
                let name = person["emailAddress"]["name"].as_str().unwrap();
                (name, person["type"].as_str().unwrap())
            })
            .collect();
        let expected = [
            (JONAS, "optional"),
            ("Room 1", "resource"),
            (PRIYA, "required"),
        ];
        assert_eq!(people, expected);
    }

    #[test]
    fn a_weekly_meeting_from_another_zone_repeats_on_the_mailbox_day() {
        let body = chatsvc::new_event_body(&berlin(pacific_draft(
            day(14),
            (20, 0),
            (20, 30),
            weekly(day(14)),
        )));
        // Wednesday 20:00 in Pacific time is Thursday 05:00 in Berlin.
        assert_eq!(body["start"]["dateTime"], "2026-10-15T05:00:00");
        assert_eq!(body["start"]["timeZone"], "W. Europe Standard Time");
        assert_eq!(body["recurrence"]["range"]["startDate"], "2026-10-15");
        assert_eq!(
            body["recurrence"]["pattern"]["daysOfWeek"],
            json!(["thursday"])
        );
    }

    #[test]
    fn a_weekday_meeting_keeps_the_picked_weekdays_when_the_mailbox_date_is_ahead() {
        let event = berlin(pacific_draft(day(16), (20, 0), (20, 15), weekdays(day(16))));
        assert_eq!(event.day_shift, 1);
        let body = chatsvc::new_event_body(&event);
        // Friday 20:00 in Pacific time is Saturday 05:00 in Berlin: Monday to Friday there
        // are Tuesday to Saturday in Berlin.
        assert_eq!(body["start"]["dateTime"], "2026-10-17T05:00:00");
        assert_eq!(
            body["recurrence"]["pattern"]["daysOfWeek"],
            json!(["tuesday", "wednesday", "thursday", "friday", "saturday"])
        );
    }

    #[test]
    fn a_weekday_meeting_keeps_the_picked_weekdays_when_the_mailbox_date_is_behind() {
        // Monday 01:00 on a computer in Berlin summer time (UTC+2) is Sunday 16:00 in Pacific
        // daylight time.
        let draft = draft_at(
            FixedOffset::east_opt(2 * 3600).unwrap(),
            day(12),
            (1, 0),
            (1, 30),
            weekdays(day(12)),
        );
        let event = new_event(draft, Some("Pacific Standard Time".into()), Vec::new());
        assert_eq!(event.day_shift, -1);
        let body = chatsvc::new_event_body(&event);
        assert_eq!(body["start"]["dateTime"], "2026-10-11T16:00:00");
        assert_eq!(body["recurrence"]["range"]["startDate"], "2026-10-11");
        // Monday to Friday in Berlin are Sunday to Thursday in Pacific time.
        assert_eq!(
            body["recurrence"]["pattern"]["daysOfWeek"],
            json!(["monday", "tuesday", "wednesday", "thursday", "sunday"])
        );
    }

    #[test]
    fn the_week_between_the_european_and_the_us_clock_change_is_eight_hours_apart() {
        // Europe left summer time on 25 October 2026, the US leaves it on 1 November: on
        // Wednesday 28 October, 11:00 in Pacific daylight time (UTC-7) is 19:00 in Berlin
        // (UTC+1), not 20:00 as the week before.
        let event = berlin(pacific_draft(day(28), (11, 0), (11, 30), weekly(day(28))));
        assert_eq!(
            event.start,
            Utc.with_ymd_and_hms(2026, 10, 28, 18, 0, 0).unwrap()
        );
        assert_eq!(event.local_start.to_string(), "2026-10-28 19:00:00");
        assert_eq!(event.local_end.to_string(), "2026-10-28 19:30:00");
        assert_eq!(event.day_shift, 0);
    }

    #[test]
    fn an_iana_mailbox_zone_is_converted_too() {
        let draft = pacific_draft(day(14), (11, 0), (11, 30), weekly(day(14)));
        let event = new_event(draft, Some("Europe/Berlin".into()), Vec::new());
        assert_eq!(event.local_start.to_string(), "2026-10-14 20:00:00");
        assert_eq!(event.day_shift, 0);
    }

    #[test]
    fn the_mailbox_zone_of_the_computer_keeps_the_picked_times() {
        let draft = pacific_draft(day(14), (11, 0), (11, 30), weekly(day(14)));
        // Pacific Standard Time is UTC-7 in October, as the computer.
        let event = new_event(draft, Some("Pacific Standard Time".into()), Vec::new());
        assert_eq!(event.local_start.to_string(), "2026-10-14 11:00:00");
        assert_eq!(event.local_end.to_string(), "2026-10-14 11:30:00");
        assert_eq!(event.day_shift, 0);
    }

    #[test]
    fn an_unknown_mailbox_zone_goes_out_in_utc() {
        let draft = pacific_draft(day(14), (11, 0), (11, 30), Repeat::Never);
        let event = new_event(draft, Some("Somewhere Standard Time".into()), Vec::new());
        assert_eq!(event.time_zone_name, None);
        assert_eq!(event.local_start.to_string(), "2026-10-14 11:00:00");
        assert_eq!(event.day_shift, 0);
        assert_eq!(
            chatsvc::new_event_body(&event)["start"],
            json!({"dateTime": "2026-10-14T18:00:00", "timeZone": "UTC"})
        );
    }

    #[test]
    fn the_demo_fills_every_week_of_a_range() {
        let monday = calendar::week_start(calendar::local_date(Utc::now(), &Local));
        let from = calendar::midnight(monday, &Local);
        let to = calendar::midnight(monday + Duration::weeks(2), &Local);
        let events = demo_events(from, to);
        let standups = events
            .iter()
            .filter(|event| event.subject == "Team standup")
            .count();
        assert_eq!(standups, 4);
        assert!(events.iter().any(|event| event.subject == "Weekly sync"));
        assert!(events.windows(2).all(|pair| pair[0].start <= pair[1].start));
    }
}
