//! Video encoding on top of FFmpeg, without knowledge of WebCodecs or Node.
//!
//! An `EncoderPlan` (resolved settings plus the encoders that fit them) goes into an
//! `EncoderSession`, which takes frames and returns packets. The codec context behind it may
//! be opened, closed and replaced at any time without the caller noticing.

mod backend;
mod level;
mod open_encoder;
mod options;
mod picture;
mod session;
mod settings;
mod timeline;
mod x264_rate;

pub use backend::{EncoderBackend, EncoderCandidate};
pub use level::fits_size;
pub use session::{
  EncodedPacket, EncoderPlan, EncoderSession, HardwareGate, HardwarePermit, HardwarePlan,
  SessionError, StreamInfo,
};
pub use settings::{
  Chroma, ColorTags, ContentHint, FrameParams, LevelVariant, RateControl, VideoCodec,
  VideoEncoderSettings,
};

#[cfg(test)]
pub use settings::test_settings;
