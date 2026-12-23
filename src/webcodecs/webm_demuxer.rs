//! WebMDemuxer - WebCodecs-style demuxer for WebM containers

use crate::codec::demuxer::{InputContainer, MediaType};
use crate::webcodecs::demuxer_base::{
  DemuxerAudioDecoderConfig, DemuxerChunk, DemuxerInit, DemuxerInner, DemuxerTrackInfo,
  DemuxerVideoDecoderConfig, demuxer_members,
};
use crate::webcodecs::webidl;
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::Arc;

/// WebM Demuxer for reading encoded video and audio from WebM container
///
/// WebM typically contains VP8, VP9, or AV1 video with Opus or Vorbis audio.
#[napi(async_iterator)]
pub struct WebMDemuxer {
  inner: Arc<DemuxerInner>,
}

demuxer_members!(WebMDemuxer, WebMDemuxerInit, InputContainer::Matroska);
