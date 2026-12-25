//! WebCodecs API implementation
//!
//! Provides spec-compliant WebCodecs API surface for Node.js via NAPI-RS.
//! See: https://developer.mozilla.org/en-US/docs/Web/API/WebCodecs_API

mod after_task;
mod animation;
mod apng;
mod async_scope;
mod audio_config;
mod audio_data;
mod audio_decoder;
mod audio_encoder;
mod avif;
mod avif_rgb;
mod bitstream;
mod bmp_decoder;
mod buffer_source;
mod callbacks;
#[cfg(test)]
mod chrome_cases;
mod closure;
mod codec_core;
mod codec_object;
mod codec_queue;
mod container_codec;
mod decoded_frame;
mod demuxer_base;
mod demuxer_object;
mod encoded_audio_chunk;
mod encoded_video_chunk;
mod env_workers;
mod error;
mod event_target;
mod external_memory;
mod gif_decoder;
mod hardware;
mod hevc_sample_entry;
mod hw_fallback;
mod icc;
mod image_decoder;
mod image_hints;
mod intrinsics;
mod js_ref;
mod jxl;
mod mkv_demuxer;
mod mkv_muxer;
mod module_load;
mod mp4_demuxer;
mod mp4_muxer;
mod muxer_base;
mod muxer_config;
mod muxer_extradata;
mod muxer_track;
mod orientation;
mod video_decoder;
mod video_encoder;
mod video_frame;
mod wake;
mod webidl;
mod webm_demuxer;
mod webm_muxer;
mod webp;

pub use audio_data::AudioData;
pub use encoded_audio_chunk::{
  AudioDecoderConfig, AudioDecoderSupport, AudioEncoderConfig, AudioEncoderSupport,
  EncodedAudioChunk,
};
pub(crate) use encoded_video_chunk::EncodedVideoChunkInner;
pub use encoded_video_chunk::{
  AlphaOption, AvcBitstreamFormat, EncodedVideoChunk, EncodedVideoChunkType, HardwareAcceleration,
  HevcBitstreamFormat, LatencyMode, VideoDecoderConfig, VideoEncoderBitrateMode,
  VideoEncoderConfig,
};
pub use video_encoder::CodecState;
pub use video_frame::{
  VideoColorPrimaries, VideoColorSpaceInit, VideoFrame, VideoMatrixCoefficients, VideoPixelFormat,
  VideoTransferCharacteristics,
};
