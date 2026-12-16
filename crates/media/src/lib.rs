//! Calls and media: voice and video connections, screen capture, H.264, and
//! voice messages. Kept apart from the Discord data crate because it pulls in
//! the heavy native pieces (Opus, OpenH264, PipeWire, WASAPI).

pub mod sounds;
pub mod video;
pub mod voice;
pub mod voicemsg;
