//! Scripted calls for `--demo`: they ring, connect, show made-up audio levels and someone
//! talking, and answer mute, device switches and hangup like the engine does. Nothing leaves
//! the machine and no audio device is opened.

use std::time::{Duration, Instant};

use calling::{
    AudioDevice, CallCommand, CallControl, CallHandle, CallState, CallUpdate, DeviceChoice,
    DeviceLists, EndReason, MuteCommand, Progress, RosterEntry, call_channel,
};

use super::{CallInfo, CallKind, Person};

pub const OWN_MRI: &str = "8:orgid:demo-me";
const RING_START: Duration = Duration::from_millis(900);
const ANSWER_DELAY: Duration = Duration::from_millis(3200);
const CONNECT_DELAY: Duration = Duration::from_millis(1200);
const TICK: Duration = Duration::from_millis(100);
/// Ticks one person keeps talking before the next one (or a pause) follows.
const TURN_TICKS: u32 = 28;

fn device(index: u16, key: &str, name: &str) -> AudioDevice {
    AudioDevice {
        index,
        guid: key.to_owned(),
        name: name.to_owned(),
    }
}

/// Upstream's demo devices.
pub fn devices() -> DeviceLists {
    DeviceLists {
        inputs: vec![
            device(0, "demo-headset-mic", "Headset Microphone"),
            device(1, "demo-builtin-mic", "Built-in Microphone"),
        ],
        outputs: vec![
            device(0, "demo-headset", "Headset"),
            device(1, "demo-speakers", "Speakers"),
        ],
    }
}

/// Priya from the demo chats calls.
pub fn ring() -> calling::IncomingRing {
    calling::IncomingRing {
        ring_id: 9_000_001,
        caller: calling::Caller {
            mri: super::user_mri("demo-priya"),
            display_name: "Priya Natarajan".to_owned(),
        },
        thread_id: Some("demo-chat-priya".to_owned()),
        video: false,
        is_group: false,
        subject: None,
    }
}

pub fn start(info: CallInfo) -> CallHandle {
    let (handle, control) = call_channel();
    crate::runtime::spawn(run(control, info));
    handle
}

fn roster(people: &[Person]) -> Vec<RosterEntry> {
    let me = RosterEntry {
        mri: OWN_MRI.to_owned(),
        display_name: "Sam Sample".to_owned(),
        ..RosterEntry::default()
    };
    std::iter::once(me)
        .chain(
            people
                .iter()
                .enumerate()
                .map(|(index, person)| RosterEntry {
                    mri: person.mri.clone(),
                    display_name: person.name.clone(),
                    // Some people in a group call sit muted, as they do.
                    muted: index % 3 == 2,
                    ..RosterEntry::default()
                }),
        )
        .collect()
}

fn end(control: &CallControl, reason: EndReason) {
    control.send(CallUpdate::State(CallState::Ended { reason }));
}

async fn ring_out(control: &mut CallControl, info: &CallInfo) -> bool {
    let steps: Vec<(Option<Progress>, Duration)> = match info.kind {
        CallKind::Direct | CallKind::Group if !info.incoming => vec![
            (Some(Progress::Calling), RING_START),
            (Some(Progress::Ringing), ANSWER_DELAY),
        ],
        _ => vec![(None, CONNECT_DELAY)],
    };
    for (progress, wait) in steps {
        if let Some(progress) = progress {
            control.send(CallUpdate::Progress(progress));
        }
        if control
            .until_hangup(tokio::time::sleep(wait))
            .await
            .is_err()
        {
            return false;
        }
    }
    true
}

/// A smooth made-up speech level, 0 to about 0.3, as WebRTC's `audioLevel`.
fn speech(tick: u32, seed: f32) -> f32 {
    let t = tick as f32 * 0.1 + seed;
    let syllables = ((t * 7.3).sin() * (t * 3.1).sin()).abs();
    let words = ((t * 0.9).sin() * 0.5 + 0.5).powf(0.6);
    0.004 + 0.3 * syllables * words
}

async fn run(mut control: CallControl, info: CallInfo) {
    control.send(CallUpdate::OwnIdentity {
        mri: OWN_MRI.to_owned(),
    });
    if !ring_out(&mut control, &info).await {
        end(&control, EndReason::Cancelled);
        return;
    }
    let lists = devices();
    let (mut input, mut output) = (DeviceChoice::SystemDefault, DeviceChoice::SystemDefault);
    let mut muted = false;
    control.send(CallUpdate::ListenOnly(false));
    control.send(CallUpdate::Devices(lists.clone()));
    control.send(CallUpdate::Selected {
        input: input.clone(),
        output: output.clone(),
    });
    control.send(CallUpdate::Muted(muted));
    control.send(CallUpdate::State(CallState::Connected {
        since: Instant::now(),
    }));
    control.send(CallUpdate::Roster(roster(&info.people)));

    let talkers: Vec<Option<String>> = info
        .people
        .iter()
        .map(|person| Some(person.mri.clone()))
        .chain([None])
        .collect();
    let mut ticker = tokio::time::interval(TICK);
    let mut tick = 0u32;
    let mut speaking: Option<String> = None;
    loop {
        tokio::select! {
            command = control.recv() => match command {
                None | Some(CallCommand::Hangup) => {
                    end(&control, EndReason::LocalHangup);
                    return;
                }
                Some(CallCommand::Mute(command)) => {
                    muted = match command {
                        MuteCommand::Mute => true,
                        MuteCommand::Unmute => false,
                        MuteCommand::Toggle => !muted,
                    };
                    control.send(CallUpdate::Muted(muted));
                }
                Some(CallCommand::SelectInput(choice)) => {
                    input = choice;
                    control.send(CallUpdate::Selected { input: input.clone(), output: output.clone() });
                }
                Some(CallCommand::SelectOutput(choice)) => {
                    output = choice;
                    control.send(CallUpdate::Selected { input: input.clone(), output: output.clone() });
                }
                Some(CallCommand::RefreshDevices) => control.send(CallUpdate::Devices(lists.clone())),
                Some(_) => {}
            },
            _ = ticker.tick() => {
                tick += 1;
                // The own microphone hears the room, quieter than the person talking.
                let local = if muted { 0.0 } else { speech(tick, 1.7) * 0.6 };
                let turn = talkers[(tick / TURN_TICKS) as usize % talkers.len()].clone();
                let remote = if turn.is_some() { speech(tick, 0.0) } else { 0.002 };
                control.send(CallUpdate::Levels { local, remote });
                if turn != speaking {
                    speaking = turn;
                    control.send(CallUpdate::Speakers(speaking.iter().cloned().collect()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(kind: CallKind) -> CallInfo {
        CallInfo {
            kind,
            title: "Ana".to_owned(),
            conversation_id: Some("demo-chat".to_owned()),
            people: vec![Person {
                mri: "8:orgid:ana".to_owned(),
                name: "Ana".to_owned(),
            }],
            incoming: false,
        }
    }

    async fn next_state(handle: &mut CallHandle) -> CallState {
        loop {
            if let Some(CallUpdate::State(state)) = handle.updates.recv().await {
                return state;
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_outgoing_demo_call_rings_connects_and_ends_on_hangup() {
        let (mut handle, control) = call_channel();
        tokio::spawn(run(control, info(CallKind::Direct)));
        let mut progress = Vec::new();
        let connected = loop {
            match handle.updates.recv().await.expect("update") {
                CallUpdate::Progress(step) => progress.push(step),
                CallUpdate::State(state) => break state,
                _ => {}
            }
        };
        assert_eq!(progress, vec![Progress::Calling, Progress::Ringing]);
        assert!(matches!(connected, CallState::Connected { .. }));
        handle
            .commands
            .send(CallCommand::Mute(MuteCommand::Toggle))
            .expect("mute");
        loop {
            if let Some(CallUpdate::Muted(true)) = handle.updates.recv().await {
                break;
            }
        }
        handle.commands.send(CallCommand::Hangup).expect("hangup");
        assert_eq!(
            next_state(&mut handle).await,
            CallState::Ended {
                reason: EndReason::LocalHangup
            }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_device_chosen_before_the_call_connects_is_used() {
        let (mut handle, control) = call_channel();
        let headset = DeviceChoice::Device("demo-headset".to_owned());
        handle
            .commands
            .send(CallCommand::SelectOutput(headset.clone()))
            .expect("select");
        tokio::spawn(run(control, info(CallKind::Direct)));
        let mut last = None;
        while let Ok(Some(update)) =
            tokio::time::timeout(Duration::from_secs(10), handle.updates.recv()).await
        {
            if let CallUpdate::Selected { output, .. } = update {
                last = Some(output);
            }
            if last.as_ref() == Some(&headset) {
                break;
            }
        }
        assert_eq!(last, Some(headset));
    }

    #[tokio::test(start_paused = true)]
    async fn hanging_up_while_it_rings_cancels() {
        let (mut handle, control) = call_channel();
        tokio::spawn(run(control, info(CallKind::Direct)));
        handle.commands.send(CallCommand::Hangup).expect("hangup");
        assert_eq!(
            next_state(&mut handle).await,
            CallState::Ended {
                reason: EndReason::Cancelled
            }
        );
    }
}
