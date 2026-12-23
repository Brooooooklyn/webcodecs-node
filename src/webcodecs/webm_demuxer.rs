//! WebMDemuxer - WebCodecs-style demuxer for WebM containers

use crate::codec::demuxer::InputContainer;
use crate::webcodecs::demuxer_base::{
  DemuxerAudioDecoderConfig, DemuxerChunk, DemuxerFormat, DemuxerInit, DemuxerInner,
  DemuxerTrackInfo, DemuxerVideoDecoderConfig, LoadClaim, demux_with_callbacks, demuxer_members,
  load_buffer_from_js, load_file_from_js, lock_inner, run_blocking,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::{Arc, Mutex};

pub struct WebMFormat;

impl DemuxerFormat for WebMFormat {
  const CONTAINER: InputContainer = InputContainer::Matroska;
}

/// WebM Demuxer for reading encoded video and audio from WebM container
///
/// WebM typically contains VP8, VP9, or AV1 video with Opus or Vorbis audio.
#[napi(async_iterator)]
pub struct WebMDemuxer {
  inner: Arc<Mutex<DemuxerInner<WebMFormat>>>,
  load_claim: LoadClaim,
}

demuxer_members!(WebMDemuxer, WebMDemuxerInit);
