//! Starting and stopping a call's recording and transcription, without GTK. After Rusty Teams'
//! `crates/app-call-model/src/record_rights.rs` (who may, checked in Teams' order, and the
//! reasons it gives) and `recording_menu.rs` (the menu's entries and which of them ask first),
//! with the menu texts in GNOME's title case. Labels and reasons are English, marked for
//! translation: the call window translates them where it shows them.

use calling::{MeetingRole, RecorderOption, RecordingKind, StopScope};

use super::model::CallModel;
use crate::calls::CallKind;
use crate::i18n::{gettext, gettext_noop};

/// The More menu's entry, as Rusty Teams' "Record and transcribe".
pub fn menu_label() -> String {
    gettext("Record and Transcribe")
}

/// What the stop dialogs say, as in Rusty Teams.
pub fn stop_detail() -> String {
    gettext(
        "The file is saved to the organizer's OneDrive and the link arrives in the meeting chat.",
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordFeature {
    Recording,
    Transcription,
}

/// Why you may not start (or stop) it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordBlock {
    Role,
    OrganizerOff,
    OrganizerOnly,
    Busy,
    External,
    CallPolicy,
    MeetingPolicy,
    Capability,
}

impl RecordBlock {
    /// Every reason but a start on its way shows the lock.
    pub fn locked(self) -> bool {
        self != RecordBlock::Busy
    }

    /// Teams' wording, as Rusty Teams has it.
    pub fn reason(self, feature: RecordFeature) -> &'static str {
        match (self, feature) {
            (RecordBlock::Role, RecordFeature::Recording) => {
                gettext_noop("Only meeting organisers and presenters can control recording")
            }
            (RecordBlock::Role, RecordFeature::Transcription) => {
                gettext_noop("Only meeting organisers and presenters can control transcription")
            }
            (RecordBlock::OrganizerOff, _) => gettext_noop(
                "Unavailable because the meeting organiser has disabled recording for this meeting",
            ),
            (RecordBlock::OrganizerOnly, _) => gettext_noop(
                "Only meeting organiser and co-organiser can control recording for this meeting",
            ),
            (RecordBlock::Busy, _) => gettext_noop("Starting…"),
            (RecordBlock::External, _) => {
                gettext_noop("Unavailable to people in a different org from the organiser")
            }
            (RecordBlock::CallPolicy, RecordFeature::Recording) => gettext_noop(
                "Unavailable for this call due to organisation policy. Reach out to your IT admin to get access.",
            ),
            (RecordBlock::MeetingPolicy, RecordFeature::Recording) => gettext_noop(
                "Unavailable for this meeting due to organisation policy. Reach out to your IT admin to get access.",
            ),
            (
                RecordBlock::CallPolicy | RecordBlock::MeetingPolicy,
                RecordFeature::Transcription,
            ) => gettext_noop(
                "Unavailable due to org policy. Reach out to your IT admin to get access.",
            ),
            (RecordBlock::Capability, _) => gettext_noop("Unavailable in this meeting"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordAction {
    Start(RecordingKind),
    Stop(StopScope),
}

impl RecordAction {
    pub fn label(self) -> &'static str {
        match self {
            RecordAction::Start(RecordingKind::Video) => gettext_noop("Start Recording"),
            RecordAction::Start(RecordingKind::AudioOnly) => gettext_noop("Record Audio Only"),
            RecordAction::Start(RecordingKind::TranscriptOnly) => {
                gettext_noop("Start Transcription Only")
            }
            RecordAction::Stop(StopScope::Both | StopScope::RecordingOnly) => {
                gettext_noop("Stop Recording")
            }
            RecordAction::Stop(StopScope::TranscriptionOnly) => gettext_noop("Stop Transcription"),
        }
    }

    /// Stopping asks first; starting does not.
    pub fn confirm_title(self) -> Option<&'static str> {
        match self {
            RecordAction::Start(_) => None,
            RecordAction::Stop(StopScope::Both) => {
                Some(gettext_noop("Stop Recording and Transcription?"))
            }
            RecordAction::Stop(StopScope::RecordingOnly) => Some(gettext_noop("Stop Recording?")),
            RecordAction::Stop(StopScope::TranscriptionOnly) => {
                Some(gettext_noop("Stop Transcription?"))
            }
        }
    }

    /// The menu action's target.
    pub fn key(self) -> &'static str {
        match self {
            RecordAction::Start(RecordingKind::Video) => "start-video",
            RecordAction::Start(RecordingKind::AudioOnly) => "start-audio",
            RecordAction::Start(RecordingKind::TranscriptOnly) => "start-transcript",
            RecordAction::Stop(StopScope::Both) => "stop-both",
            RecordAction::Stop(StopScope::RecordingOnly) => "stop-recording",
            RecordAction::Stop(StopScope::TranscriptionOnly) => "stop-transcription",
        }
    }

    pub fn from_key(key: &str) -> Option<RecordAction> {
        Some(match key {
            "start-video" => RecordAction::Start(RecordingKind::Video),
            "start-audio" => RecordAction::Start(RecordingKind::AudioOnly),
            "start-transcript" => RecordAction::Start(RecordingKind::TranscriptOnly),
            "stop-both" => RecordAction::Stop(StopScope::Both),
            "stop-recording" => RecordAction::Stop(StopScope::RecordingOnly),
            "stop-transcription" => RecordAction::Stop(StopScope::TranscriptionOnly),
            _ => return None,
        })
    }
}

/// What the submenu offers: the three starts, or the stops of what runs.
pub fn record_actions(recording: bool, transcribing: bool) -> Vec<(RecordAction, &'static str)> {
    let labelled = |action: RecordAction| (action, action.label());
    match (recording, transcribing) {
        (false, false) => vec![
            labelled(RecordAction::Start(RecordingKind::Video)),
            labelled(RecordAction::Start(RecordingKind::AudioOnly)),
            labelled(RecordAction::Start(RecordingKind::TranscriptOnly)),
        ],
        (true, true) => vec![
            labelled(RecordAction::Stop(StopScope::RecordingOnly)),
            labelled(RecordAction::Stop(StopScope::TranscriptionOnly)),
            (
                RecordAction::Stop(StopScope::Both),
                gettext_noop("Stop Both"),
            ),
        ],
        (true, false) => vec![labelled(RecordAction::Stop(StopScope::Both))],
        (false, true) => vec![labelled(RecordAction::Stop(StopScope::TranscriptionOnly))],
    }
}

/// A blocked entry: why, and whether it shows the lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Blocked {
    pub reason: &'static str,
    pub locked: bool,
}

impl Blocked {
    fn of(block: RecordBlock, feature: RecordFeature) -> Blocked {
        Blocked {
            reason: block.reason(feature),
            locked: block.locked(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordEntry {
    pub action: RecordAction,
    pub label: &'static str,
    pub blocked: Option<Blocked>,
}

/// The recording part of the More menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordMenu {
    /// Not live yet, in the lobby, or the Echo call.
    Hidden,
    /// Neither may start and nothing runs: the entry itself, disabled, with why.
    Blocked(Blocked),
    Entries(Vec<RecordEntry>),
}

pub fn record_hidden(model: &CallModel) -> bool {
    model.connected_since().is_none() || model.lobby || model.info.kind == CallKind::Test
}

pub fn record_block(model: &CallModel) -> Option<RecordBlock> {
    block(model, RecordFeature::Recording)
}

pub fn transcribe_block(model: &CallModel) -> Option<RecordBlock> {
    block(model, RecordFeature::Transcription)
}

fn can_record(model: &CallModel) -> bool {
    !record_hidden(model) && record_block(model).is_none()
}

/// Checked again when an entry is picked: the call may have changed since the menu opened.
pub fn action_allowed(model: &CallModel, action: RecordAction) -> bool {
    match action {
        RecordAction::Start(RecordingKind::Video | RecordingKind::AudioOnly) => can_record(model),
        _ => !record_hidden(model) && action_block(model, action).is_none(),
    }
}

/// Only the role rules keep you from stopping.
fn stop_block(model: &CallModel) -> Option<RecordBlock> {
    record_block(model)
        .filter(|block| matches!(block, RecordBlock::Role | RecordBlock::OrganizerOnly))
}

pub fn action_block(
    model: &CallModel,
    action: RecordAction,
) -> Option<(RecordBlock, RecordFeature)> {
    match action {
        RecordAction::Start(RecordingKind::TranscriptOnly) => {
            transcribe_block(model).map(|block| (block, RecordFeature::Transcription))
        }
        RecordAction::Start(_) => {
            record_block(model).map(|block| (block, RecordFeature::Recording))
        }
        RecordAction::Stop(_) => stop_block(model).map(|block| (block, RecordFeature::Recording)),
    }
}

/// The whole entry locks only when both are blocked and nothing runs.
fn record_menu_block(model: &CallModel) -> Option<(RecordBlock, RecordFeature)> {
    if model.recording || model.transcribing {
        return None;
    }
    record_block(model)
        .zip(transcribe_block(model))
        .map(|(block, _)| (block, RecordFeature::Recording))
}

pub fn record_menu(model: &CallModel) -> RecordMenu {
    if record_hidden(model) {
        return RecordMenu::Hidden;
    }
    if let Some((block, feature)) = record_menu_block(model) {
        return RecordMenu::Blocked(Blocked::of(block, feature));
    }
    RecordMenu::Entries(
        record_actions(model.recording, model.transcribing)
            .into_iter()
            .map(|(action, label)| RecordEntry {
                action,
                label,
                blocked: action_block(model, action)
                    .map(|(block, feature)| Blocked::of(block, feature)),
            })
            .collect(),
    )
}

/// Teams' checks, in its order: role, the meeting's "Who can record", a start on its way, the
/// organizer's org, the org's policy (calls and meetings apart), the meeting's own switches.
fn block(model: &CallModel, feature: RecordFeature) -> Option<RecordBlock> {
    let capability = model.capability;
    let (own_role, organizer) = model.own_role();
    let organizer = own_role == Some(MeetingRole::Organizer) || organizer || model.join_organizer;
    if own_role == Some(MeetingRole::Attendee) {
        return Some(RecordBlock::Role);
    }
    match capability.recorder_option {
        RecorderOption::Nobody => return Some(RecordBlock::OrganizerOff),
        RecorderOption::OrganizersOnly if !organizer => return Some(RecordBlock::OrganizerOnly),
        _ => {}
    }
    if model.record_pending {
        return Some(RecordBlock::Busy);
    }
    let kind = model.info.kind;
    let foreign = matches!(
        (&model.meeting_tenant, &model.own_tenant),
        (Some(meeting), Some(own)) if !meeting.eq_ignore_ascii_case(own)
    );
    if kind == CallKind::Meeting && foreign {
        return Some(RecordBlock::External);
    }
    let policy = model.recording_policy;
    let (call_allowed, meeting_allowed, capability_allowed) = match feature {
        RecordFeature::Recording => (
            policy.call_recording,
            policy.meeting_recording,
            capability.allow_cloud_recording,
        ),
        RecordFeature::Transcription => (
            policy.call_transcription,
            policy.meeting_transcription,
            capability.allow_transcription,
        ),
    };
    if kind == CallKind::Direct && !call_allowed {
        return Some(RecordBlock::CallPolicy);
    }
    if kind != CallKind::Direct && !meeting_allowed {
        return Some(RecordBlock::MeetingPolicy);
    }
    (capability_allowed == Some(false)).then_some(RecordBlock::Capability)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use calling::{CallState, CallUpdate, DeviceChoice, MeetingCapability, RosterEntry};
    use teams_core::RecordingPolicy;

    use super::*;
    use crate::calls::{CallInfo, Person};

    const ME: &str = "8:orgid:me";

    fn model(kind: CallKind, people: usize) -> CallModel {
        let info = CallInfo {
            kind,
            title: "Standup".to_owned(),
            conversation_id: None,
            people: (0..people)
                .map(|index| Person {
                    mri: format!("8:orgid:p{index}"),
                    name: format!("P{index}"),
                })
                .collect(),
            incoming: false,
            video: false,
            meeting: None,
            thread_root: None,
        };
        let mut model = CallModel::new(
            info,
            DeviceChoice::SystemDefault,
            DeviceChoice::SystemDefault,
            calling::MicSettings::default(),
            DeviceChoice::SystemDefault,
        );
        model.apply(CallUpdate::OwnIdentity { mri: ME.to_owned() });
        model
    }

    fn live(mut model: CallModel) -> CallModel {
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model
    }

    fn meeting() -> CallModel {
        live(model(CallKind::Meeting, 0))
    }

    fn direct() -> CallModel {
        live(model(CallKind::Direct, 1))
    }

    fn group() -> CallModel {
        live(model(CallKind::Group, 2))
    }

    fn with_role(mut model: CallModel, role: Option<MeetingRole>, organizer: bool) -> CallModel {
        model.apply(CallUpdate::Roster(vec![RosterEntry {
            mri: ME.to_owned(),
            role,
            organizer,
            ..RosterEntry::default()
        }]));
        model
    }

    fn capability(update: impl FnOnce(&mut MeetingCapability)) -> MeetingCapability {
        let mut capability = MeetingCapability::default();
        update(&mut capability);
        capability
    }

    #[test]
    fn everything_is_allowed_when_nothing_is_known() {
        for model in [meeting(), direct(), group()] {
            assert_eq!(record_block(&model), None);
            assert_eq!(transcribe_block(&model), None);
            assert!(can_record(&model) && !record_hidden(&model));
        }
    }

    #[test]
    fn hidden_until_live_and_while_in_the_lobby_or_the_echo_call() {
        assert!(record_hidden(&model(CallKind::Meeting, 0)));
        let mut lobby = meeting();
        lobby.apply(CallUpdate::Lobby(true));
        assert!(record_hidden(&lobby) && !can_record(&lobby));
        assert_eq!(record_menu(&lobby), RecordMenu::Hidden);
        assert!(record_hidden(&live(model(CallKind::Test, 1))));
        assert!(!record_hidden(&meeting()));
    }

    #[test]
    fn an_attendee_is_blocked_and_a_presenter_is_not() {
        let model = with_role(meeting(), Some(MeetingRole::Attendee), false);
        assert_eq!(record_block(&model), Some(RecordBlock::Role));
        assert_eq!(transcribe_block(&model), Some(RecordBlock::Role));
        let model = with_role(meeting(), Some(MeetingRole::Presenter), false);
        assert_eq!(record_block(&model), None);
    }

    #[test]
    fn the_recorder_option_off_blocks_everyone_even_the_organizer() {
        let mut model = with_role(meeting(), Some(MeetingRole::Organizer), false);
        model.apply(CallUpdate::Capability(capability(|capability| {
            capability.recorder_option = RecorderOption::Nobody
        })));
        assert_eq!(record_block(&model), Some(RecordBlock::OrganizerOff));
        assert_eq!(transcribe_block(&model), Some(RecordBlock::OrganizerOff));
    }

    #[test]
    fn the_organizer_only_option_blocks_presenters() {
        let organizers_only =
            capability(|capability| capability.recorder_option = RecorderOption::OrganizersOnly);
        for (role, organizer, blocked) in [
            (
                Some(MeetingRole::Presenter),
                false,
                Some(RecordBlock::OrganizerOnly),
            ),
            (Some(MeetingRole::Organizer), false, None),
            (None, true, None),
        ] {
            let mut model = with_role(meeting(), role, organizer);
            model.capability = organizers_only;
            assert_eq!(record_block(&model), blocked);
        }
    }

    #[test]
    fn the_organizer_you_joined_as_starts_and_stops_under_organizer_only() {
        let mut model = with_role(meeting(), Some(MeetingRole::Presenter), false);
        model.capability =
            capability(|capability| capability.recorder_option = RecorderOption::OrganizersOnly);
        model.join_organizer = true;
        assert_eq!(record_block(&model), None);
        assert!(action_allowed(
            &model,
            RecordAction::Start(RecordingKind::Video)
        ));
        model.recording = true;
        assert!(action_allowed(
            &model,
            RecordAction::Stop(StopScope::RecordingOnly)
        ));
    }

    #[test]
    fn your_last_listed_role_holds_while_the_roster_leaves_you_out() {
        let mut model = with_role(meeting(), Some(MeetingRole::Attendee), false);
        model.apply(CallUpdate::Roster(vec![RosterEntry {
            mri: "8:orgid:other".to_owned(),
            ..RosterEntry::default()
        }]));
        assert_eq!(record_block(&model), Some(RecordBlock::Role));
        assert!(!action_allowed(
            &model,
            RecordAction::Start(RecordingKind::Video)
        ));
    }

    #[test]
    fn a_start_in_flight_blocks_with_a_reason_without_a_lock() {
        let mut model = meeting();
        model.apply(CallUpdate::RecordingPending(true));
        let block = record_block(&model).unwrap();
        assert_eq!(block, RecordBlock::Busy);
        assert!(!block.locked());
        assert_eq!(transcribe_block(&model), Some(RecordBlock::Busy));
        assert_eq!(
            record_menu(&model),
            RecordMenu::Blocked(Blocked {
                reason: "Starting…",
                locked: false
            })
        );
        model.apply(CallUpdate::RecordingPending(false));
        assert_eq!(record_block(&model), None);
    }

    #[test]
    fn a_meeting_of_another_tenant_is_blocked_but_a_call_is_not() {
        let mut model = meeting();
        model.apply(CallUpdate::MeetingTenant("tenant-a".into()));
        assert_eq!(record_block(&model), None);
        model.own_tenant = Some("tenant-b".into());
        assert_eq!(record_block(&model), Some(RecordBlock::External));
        assert_eq!(transcribe_block(&model), Some(RecordBlock::External));
        model.own_tenant = Some("TENANT-A".into());
        assert_eq!(record_block(&model), None);
        let mut call = direct();
        call.meeting_tenant = Some("tenant-a".into());
        call.own_tenant = Some("tenant-b".into());
        assert_eq!(record_block(&call), None);
    }

    #[test]
    fn direct_calls_use_the_calling_policy_and_the_rest_the_meeting_policy() {
        let no_calls = RecordingPolicy {
            call_recording: false,
            call_transcription: false,
            ..RecordingPolicy::default()
        };
        let no_meetings = RecordingPolicy {
            meeting_recording: false,
            meeting_transcription: false,
            ..RecordingPolicy::default()
        };
        for (mut model, policy, blocked) in [
            (direct(), no_calls, Some(RecordBlock::CallPolicy)),
            (direct(), no_meetings, None),
            (group(), no_calls, None),
            (group(), no_meetings, Some(RecordBlock::MeetingPolicy)),
            (meeting(), no_calls, None),
            (meeting(), no_meetings, Some(RecordBlock::MeetingPolicy)),
        ] {
            model.recording_policy = policy;
            assert_eq!(record_block(&model), blocked);
            assert_eq!(transcribe_block(&model), blocked);
        }
    }

    #[test]
    fn recording_and_transcription_follow_their_own_policy_flags() {
        let mut model = meeting();
        model.recording_policy = RecordingPolicy {
            meeting_transcription: false,
            ..RecordingPolicy::default()
        };
        assert_eq!(record_block(&model), None);
        assert_eq!(transcribe_block(&model), Some(RecordBlock::MeetingPolicy));
        assert!(can_record(&model));
    }

    #[test]
    fn the_meeting_capability_blocks_only_when_it_says_false() {
        let mut model = meeting();
        model.capability = capability(|capability| capability.allow_cloud_recording = Some(true));
        assert_eq!(record_block(&model), None);
        model.capability = capability(|capability| capability.allow_cloud_recording = Some(false));
        assert_eq!(record_block(&model), Some(RecordBlock::Capability));
        assert_eq!(transcribe_block(&model), None);
        model.capability = capability(|capability| capability.allow_transcription = Some(false));
        assert_eq!(record_block(&model), None);
        assert_eq!(transcribe_block(&model), Some(RecordBlock::Capability));
    }

    #[test]
    fn the_checks_run_in_the_order_of_teams() {
        let mut model = with_role(meeting(), Some(MeetingRole::Attendee), false);
        model.capability = capability(|capability| {
            capability.recorder_option = RecorderOption::Nobody;
            capability.allow_cloud_recording = Some(false);
        });
        model.recording_policy.meeting_recording = false;
        model.record_pending = true;
        model.meeting_tenant = Some("a".into());
        model.own_tenant = Some("b".into());
        assert_eq!(record_block(&model), Some(RecordBlock::Role));
        let mut model = with_role(model, None, false);
        assert_eq!(record_block(&model), Some(RecordBlock::OrganizerOff));
        model.capability.recorder_option = RecorderOption::OrganizersAndPresenters;
        assert_eq!(record_block(&model), Some(RecordBlock::Busy));
        model.record_pending = false;
        assert_eq!(record_block(&model), Some(RecordBlock::External));
        model.own_tenant = None;
        assert_eq!(record_block(&model), Some(RecordBlock::MeetingPolicy));
        model.recording_policy.meeting_recording = true;
        assert_eq!(record_block(&model), Some(RecordBlock::Capability));
    }

    #[test]
    fn the_reasons_use_the_teams_wording_per_feature() {
        assert_eq!(
            RecordBlock::Role.reason(RecordFeature::Transcription),
            "Only meeting organisers and presenters can control transcription"
        );
        assert_eq!(
            RecordBlock::CallPolicy.reason(RecordFeature::Recording),
            "Unavailable for this call due to organisation policy. Reach out to your IT admin to get access."
        );
        assert_eq!(
            RecordBlock::MeetingPolicy.reason(RecordFeature::Transcription),
            "Unavailable due to org policy. Reach out to your IT admin to get access."
        );
        assert_eq!(
            RecordBlock::Capability.reason(RecordFeature::Recording),
            "Unavailable in this meeting"
        );
    }

    #[test]
    fn the_menu_locks_only_when_both_features_are_blocked_and_nothing_runs() {
        let mut model = with_role(meeting(), Some(MeetingRole::Attendee), false);
        assert_eq!(
            record_menu(&model),
            RecordMenu::Blocked(Blocked {
                reason: "Only meeting organisers and presenters can control recording",
                locked: true
            })
        );
        model.apply(CallUpdate::Recording(true));
        let RecordMenu::Entries(entries) = record_menu(&model) else {
            panic!("the stop shows while it records");
        };
        assert_eq!(entries.len(), 1);
        assert!(entries[0].blocked.is_some_and(|blocked| blocked.locked));
        let mut model = meeting();
        model.capability = capability(|capability| capability.allow_cloud_recording = Some(false));
        let RecordMenu::Entries(entries) = record_menu(&model) else {
            panic!("transcription alone may still start");
        };
        let blocked: Vec<bool> = entries
            .iter()
            .map(|entry| entry.blocked.is_some())
            .collect();
        assert_eq!(blocked, [true, true, false]);
    }

    #[test]
    fn stopping_is_only_blocked_by_the_role_rules() {
        let mut model = meeting();
        model.recording_policy.meeting_recording = false;
        assert_eq!(stop_block(&model), None);
        let model = with_role(model, Some(MeetingRole::Attendee), false);
        assert_eq!(stop_block(&model), Some(RecordBlock::Role));
    }

    #[test]
    fn each_action_asks_its_own_feature() {
        let mut model = meeting();
        model.recording_policy.meeting_transcription = false;
        let start = RecordAction::Start;
        assert_eq!(action_block(&model, start(RecordingKind::Video)), None);
        assert_eq!(
            action_block(&model, start(RecordingKind::TranscriptOnly)),
            Some((RecordBlock::MeetingPolicy, RecordFeature::Transcription))
        );
        model.recording_policy = RecordingPolicy {
            meeting_recording: false,
            ..RecordingPolicy::default()
        };
        assert_eq!(
            action_block(&model, start(RecordingKind::AudioOnly)),
            Some((RecordBlock::MeetingPolicy, RecordFeature::Recording))
        );
        assert_eq!(
            action_block(&model, RecordAction::Stop(StopScope::Both)),
            None
        );
        assert!(!action_allowed(&model, start(RecordingKind::Video)));
        assert!(action_allowed(&model, RecordAction::Stop(StopScope::Both)));
    }

    fn labels(recording: bool, transcribing: bool) -> Vec<&'static str> {
        record_actions(recording, transcribing)
            .into_iter()
            .map(|(_, label)| label)
            .collect()
    }

    #[test]
    fn nothing_running_offers_the_three_starts() {
        assert_eq!(
            labels(false, false),
            [
                "Start Recording",
                "Record Audio Only",
                "Start Transcription Only"
            ]
        );
    }

    #[test]
    fn recording_with_transcript_offers_the_three_stop_variants() {
        let actions: Vec<RecordAction> = record_actions(true, true)
            .into_iter()
            .map(|(action, _)| action)
            .collect();
        assert_eq!(
            actions,
            [
                RecordAction::Stop(StopScope::RecordingOnly),
                RecordAction::Stop(StopScope::TranscriptionOnly),
                RecordAction::Stop(StopScope::Both),
            ]
        );
        assert_eq!(
            labels(true, true),
            ["Stop Recording", "Stop Transcription", "Stop Both"]
        );
    }

    #[test]
    fn a_single_running_part_offers_the_one_matching_stop() {
        assert_eq!(
            record_actions(true, false),
            [(RecordAction::Stop(StopScope::Both), "Stop Recording")]
        );
        assert_eq!(
            record_actions(false, true),
            [(
                RecordAction::Stop(StopScope::TranscriptionOnly),
                "Stop Transcription"
            )]
        );
    }

    #[test]
    fn only_stops_ask_for_confirmation() {
        assert_eq!(
            RecordAction::Start(RecordingKind::Video).confirm_title(),
            None
        );
        assert_eq!(
            RecordAction::Stop(StopScope::Both).confirm_title(),
            Some("Stop Recording and Transcription?")
        );
        assert_eq!(
            RecordAction::Stop(StopScope::RecordingOnly).confirm_title(),
            Some("Stop Recording?")
        );
        assert_eq!(
            RecordAction::Stop(StopScope::TranscriptionOnly).confirm_title(),
            Some("Stop Transcription?")
        );
    }

    #[test]
    fn every_action_survives_its_menu_key() {
        for (recording, transcribing) in [(false, false), (true, true)] {
            for (action, _) in record_actions(recording, transcribing) {
                assert_eq!(RecordAction::from_key(action.key()), Some(action));
            }
        }
        assert_eq!(RecordAction::from_key("record-everything"), None);
    }
}
