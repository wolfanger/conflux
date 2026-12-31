//! A second call beside the one on hold, after Rusty Teams' `meeting_switch.rs` and `merge.rs`:
//! what may be answered, resumed and merged. `CallUi` keeps the two calls; at most one waits.

use calling::{AcceptMode, Callee, HoldState, Replacement};

use super::model::{CallModel, Consult, ConsultTransfer};
use crate::calls::CallKind;

/// What happens once the open call is on hold. The other call must not open the microphone
/// before that. Only one runs at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    /// A ringing call is answered. `hold_is_ours`: the open call was not on hold before, so it is
    /// taken off hold again when the answer fails.
    Answer {
        ring_id: u64,
        mode: AcceptMode,
        hold_is_ours: bool,
    },
    /// Teams connects the answered call.
    Answering,
    /// The call on hold comes back and the open one waits instead.
    Resume { hold_is_ours: bool },
}

/// Both calls as they are now, to decide what is possible.
pub struct Calls<'a> {
    pub open: &'a CallModel,
    pub held: Option<&'a CallModel>,
    pub consult: Option<&'a Consult>,
    pub switching: bool,
    pub merging: bool,
}

/// The person on hold who joins the open call.
#[derive(Debug, Clone, PartialEq)]
pub struct Merge {
    pub callee: Callee,
    pub replaces: Replacement,
    /// Two one-to-one calls need a group chat of everybody first, as in Teams: the others' user
    /// ids.
    pub group_with: Option<[String; 2]>,
}

/// Connected, and nothing is about to end it. A breakout room is left by its own way back.
fn switchable(call: &CallModel) -> bool {
    call.is_live()
        && !call.lobby
        && call.main_meeting.is_none()
        && call.moving.is_none()
        && !call.leaving
}

impl Calls<'_> {
    /// Another call can be answered: the open one goes on hold.
    pub fn can_answer(&self) -> bool {
        self.held.is_none()
            && self.consult.is_none()
            && !self.switching
            && !self.merging
            && switchable(self.open)
    }

    /// The call on hold can come back. A consultation has its own Resume.
    pub fn can_resume(&self) -> bool {
        self.consult.is_none()
            && !self.switching
            && !self.merging
            && switchable(self.open)
            && self
                .held
                .is_some_and(|held| switchable(held) && held.hold == HoldState::Local)
    }

    /// The call on hold can be left from the open one.
    pub fn can_leave_held(&self) -> bool {
        !self.switching && !self.merging && self.held.is_some_and(|held| !held.leaving)
    }

    /// How the person on hold comes into the open call; `None` when they cannot.
    pub fn merge(&self) -> Option<Merge> {
        let held = self.held?;
        let transferring = self
            .consult
            .is_some_and(|consult| consult.transfer != ConsultTransfer::Idle);
        let ready = self.open.is_live()
            && !self.open.lobby
            && !self.open.leaving
            && !transferring
            && !self.switching
            && !self.merging
            && held.is_live()
            && held.info.kind == CallKind::Direct
            && held.hold == HoldState::Local
            && !held.leaving;
        if !ready {
            return None;
        }
        let replaces = held.replacement.clone()?;
        let waiting = held.peer()?;
        let waiting_id = waiting.user_id?;
        let group_with = match self.open.info.kind {
            CallKind::Direct => Some([self.open.peer()?.user_id?, waiting_id]),
            CallKind::Group => None,
            CallKind::Meeting | CallKind::Test => return None,
        };
        Some(Merge {
            callee: Callee {
                mri: waiting.mri,
                display_name: waiting.name,
            },
            replaces,
            group_with,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use calling::{CallState, CallUpdate, DeviceChoice, MicSettings};

    use super::*;
    use crate::calls::{CallInfo, Person, user_mri};

    fn call(kind: CallKind, id: &str) -> CallModel {
        let info = CallInfo {
            kind,
            people: vec![Person {
                mri: user_mri(id),
                name: id.to_owned(),
            }],
            ..CallInfo::test()
        };
        let mut model = CallModel::new(
            info,
            DeviceChoice::SystemDefault,
            DeviceChoice::SystemDefault,
            MicSettings::default(),
            DeviceChoice::SystemDefault,
        );
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model
    }

    fn on_hold(id: &str) -> CallModel {
        let mut held = call(CallKind::Direct, id);
        held.apply(CallUpdate::Hold(HoldState::Local));
        held.apply(CallUpdate::ReplacementLink(Replacement::of_call("link")));
        held
    }

    fn calls<'a>(open: &'a CallModel, held: Option<&'a CallModel>) -> Calls<'a> {
        Calls {
            open,
            held,
            consult: None,
            switching: false,
            merging: false,
        }
    }

    #[test]
    fn a_second_call_is_answered_beside_a_connected_one_and_a_third_is_not() {
        let open = call(CallKind::Direct, "ana");
        assert!(calls(&open, None).can_answer());
        let held = on_hold("ben");
        assert!(!calls(&open, Some(&held)).can_answer());
        let mut switching = calls(&open, None);
        switching.switching = true;
        assert!(!switching.can_answer());

        let mut ringing = call(CallKind::Direct, "ana");
        ringing.apply(CallUpdate::State(CallState::Connecting));
        assert!(!calls(&ringing, None).can_answer());
        let mut room = call(CallKind::Meeting, "ana");
        room.main_meeting = Some(CallInfo::test());
        assert!(!calls(&room, None).can_answer());
    }

    #[test]
    fn only_a_call_on_our_hold_comes_back() {
        let open = call(CallKind::Meeting, "ana");
        let mut held = on_hold("ben");
        assert!(calls(&open, Some(&held)).can_resume());
        held.apply(CallUpdate::Hold(HoldState::Active));
        assert!(!calls(&open, Some(&held)).can_resume());
        assert!(calls(&open, Some(&held)).can_leave_held());
        held.leaving = true;
        assert!(!calls(&open, Some(&held)).can_leave_held());
        assert!(!calls(&open, None).can_resume());
    }

    #[test]
    fn two_one_to_one_calls_merge_with_a_group_chat_and_a_group_call_without() {
        let held = on_hold("ben");
        let open = call(CallKind::Direct, "ana");
        let merge = calls(&open, Some(&held)).merge().expect("a merge");
        assert_eq!(merge.callee.mri, user_mri("ben"));
        assert_eq!(merge.replaces, Replacement::of_call("link"));
        assert_eq!(merge.group_with, Some(["ana".to_owned(), "ben".to_owned()]));

        let group = call(CallKind::Group, "ana");
        let merge = calls(&group, Some(&held)).merge().expect("a merge");
        assert_eq!(merge.group_with, None);
    }

    #[test]
    fn a_meeting_a_call_without_a_link_and_a_running_merge_do_not_merge() {
        let held = on_hold("ben");
        let meeting = call(CallKind::Meeting, "ana");
        assert_eq!(calls(&meeting, Some(&held)).merge(), None);
        let open = call(CallKind::Direct, "ana");
        let mut merging = calls(&open, Some(&held));
        merging.merging = true;
        assert_eq!(merging.merge(), None);
        assert!(!merging.can_leave_held() && !merging.can_resume());

        let mut bare = call(CallKind::Direct, "ben");
        bare.apply(CallUpdate::Hold(HoldState::Local));
        assert_eq!(calls(&open, Some(&bare)).merge(), None);
        let mut waiting = on_hold("ben");
        waiting.apply(CallUpdate::Hold(HoldState::Active));
        assert_eq!(calls(&open, Some(&waiting)).merge(), None);
    }
}
