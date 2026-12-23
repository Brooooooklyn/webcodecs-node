//! MkvDemuxer - WebCodecs-style demuxer for Matroska containers

use crate::codec::demuxer::{InputContainer, MediaType};
use crate::webcodecs::demuxer_base::{
  DemuxerAudioDecoderConfig, DemuxerChunk, DemuxerInit, DemuxerInner, DemuxerTrackInfo,
  DemuxerVideoDecoderConfig, demuxer_members,
};
use crate::webcodecs::webidl;
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::Arc;

/// MKV Demuxer for reading encoded video and audio from Matroska container
///
/// MKV supports almost any video and audio codec. WebM files are Matroska
/// files, so this reads them too.
#[napi(async_iterator)]
pub struct MkvDemuxer {
  inner: Arc<DemuxerInner>,
}

demuxer_members!(MkvDemuxer, MkvDemuxerInit, InputContainer::Matroska);
