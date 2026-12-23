//! MkvDemuxer - WebCodecs-style demuxer for Matroska containers

use crate::codec::demuxer::InputContainer;
use crate::webcodecs::demuxer_base::{
  DemuxerAudioDecoderConfig, DemuxerChunk, DemuxerInit, DemuxerInner, DemuxerTrackInfo,
  DemuxerVideoDecoderConfig, LoadClaim, demux_with_callbacks, demuxer_members, load_buffer_from_js,
  load_file_from_js, lock_inner, run_blocking,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::{Arc, Mutex};

/// MKV Demuxer for reading encoded video and audio from Matroska container
///
/// MKV supports almost any video and audio codec. WebM files are Matroska
/// files, so this reads them too.
#[napi(async_iterator)]
pub struct MkvDemuxer {
  inner: Arc<Mutex<DemuxerInner>>,
  load_claim: LoadClaim,
}

demuxer_members!(MkvDemuxer, MkvDemuxerInit, InputContainer::Matroska);
