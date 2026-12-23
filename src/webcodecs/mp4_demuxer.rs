//! Mp4Demuxer - WebCodecs-style demuxer for MP4 containers

use crate::codec::demuxer::InputContainer;
use crate::webcodecs::demuxer_base::{
  DemuxerAudioDecoderConfig, DemuxerChunk, DemuxerFormat, DemuxerInit, DemuxerInner,
  DemuxerTrackInfo, DemuxerVideoDecoderConfig, LoadClaim, demux_with_callbacks, demuxer_members,
  load_buffer_from_js, load_file_from_js, lock_inner, run_blocking,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::{Arc, Mutex};

pub struct Mp4Format;

impl DemuxerFormat for Mp4Format {
  const CONTAINER: InputContainer = InputContainer::IsoBmff;
}

/// MP4 Demuxer for reading encoded video and audio from MP4 container
///
/// Usage:
/// ```javascript
/// const demuxer = new Mp4Demuxer({
///   videoOutput: (chunk) => videoDecoder.decode(chunk),
///   audioOutput: (chunk) => audioDecoder.decode(chunk),
///   error: (err) => console.error(err)
/// });
///
/// await demuxer.load('./video.mp4');
///
/// // Get decoder configs
/// const videoConfig = demuxer.videoDecoderConfig;
/// const audioConfig = demuxer.audioDecoderConfig;
///
/// // Configure decoders
/// videoDecoder.configure(videoConfig);
/// audioDecoder.configure(audioConfig);
///
/// // Start demuxing
/// demuxer.demux();
///
/// // Seek to 5 seconds
/// demuxer.seek(5_000_000);
///
/// demuxer.close();
/// ```
#[napi(async_iterator)]
pub struct Mp4Demuxer {
  inner: Arc<Mutex<DemuxerInner<Mp4Format>>>,
  load_claim: LoadClaim,
}

demuxer_members!(Mp4Demuxer, Mp4DemuxerInit);
