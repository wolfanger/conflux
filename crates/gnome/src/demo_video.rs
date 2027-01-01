//! The demo's video: GStreamer's bouncing ball with a quiet tone, made on first use.

use std::path::Path;

use gst::prelude::*;

/// The clip in the demo's chat, and where its thumbnail is.
pub const CLIP: &str = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-democlip/views/video";

const SECONDS: u32 = 20;
const LONGEST: gst::ClockTime = gst::ClockTime::from_seconds(20);

/// Writes the video to `path`. Takes a moment: not for the main thread.
pub fn write(path: &Path) -> Result<(), String> {
    gst::init().map_err(|error| error.to_string())?;
    let (frames, sounds) = (SECONDS * 30, SECONDS * 44_100 / 1024);
    let pipeline = gst::parse::launch(&format!(
        "videotestsrc num-buffers={frames} pattern=ball \
         ! video/x-raw,width=640,height=360,framerate=30/1 ! vp8enc deadline=1 \
         ! webmmux name=mux ! filesink name=file \
         audiotestsrc num-buffers={sounds} freq=330 volume=0.03 ! audio/x-raw,rate=44100 \
         ! audioconvert ! vorbisenc ! mux."
    ))
    .map_err(|error| error.to_string())?;
    let file = pipeline
        .downcast_ref::<gst::Bin>()
        .and_then(|bin| bin.by_name("file"))
        .ok_or("no file sink")?;
    file.set_property("location", path.to_str().ok_or("the path is not text")?);
    let bus = pipeline.bus().ok_or("no message bus")?;
    let started = pipeline.set_state(gst::State::Playing);
    let ended = started.ok().and_then(|_| {
        bus.timed_pop_filtered(LONGEST, &[gst::MessageType::Eos, gst::MessageType::Error])
    });
    let _ = pipeline.set_state(gst::State::Null);
    match ended {
        Some(message) if message.type_() == gst::MessageType::Eos => Ok(()),
        _ => Err("the demo video could not be made".to_owned()),
    }
}
