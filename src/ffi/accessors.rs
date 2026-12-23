//! Rust declarations for C accessor functions
//!
//! These functions provide access to FFmpeg struct fields via the thin C accessor library.

use super::avformat::{
  AVCodecParameters, AVFormatContext, AVIOContext, AVInputFormat, AVOutputFormat, AVStream,
  IoCloseFn, IoOpenFn,
};
use super::types::*;
use std::os::raw::{c_char, c_int, c_uint, c_void};

/// AVCodecContext.get_buffer2
pub type GetBuffer = unsafe extern "C" fn(*mut AVCodecContext, *mut AVFrame, c_int) -> c_int;

unsafe extern "C" {
  /// Convert a rect of `src` to RGBA (dst_bgr = 0) or BGRA. Tags are AVCOL_* values; -1 = use src's.
  /// same_format: the target format is the VideoFrame's own; src_x: the VideoFrame is RGBX/BGRX.
  pub fn ffframe_copy_rect_to_rgb(
    src: *const AVFrame,
    x: c_int,
    y: c_int,
    w: c_int,
    h: c_int,
    primaries: c_int,
    trc: c_int,
    matrix: c_int,
    range: c_int,
    target_p3: c_int,
    dst_bgr: c_int,
    same_format: c_int,
    src_x: c_int,
    dst: *mut u8,
    dst_stride: isize,
  ) -> c_int;
  /// Pixel format descriptor facts: out = [flags, nb_components, log2_chroma_w,
  /// log2_chroma_h, depth of component 0]. Returns a negative AVERROR for an unknown format.
  pub fn ffpixfmt_describe(fmt: c_int, out: *mut c_int) -> c_int;
  /// 1 when a palette frame has an entry that is not fully opaque, else 0.
  pub fn ffframe_palette_has_alpha(frame: *const AVFrame) -> c_int;
  /// Convert all of `src` into `dst` (allocated, its own format, `src`'s size) with swscale.
  /// `unspecified_full`: treat a gray/YUV source without a range tag as full range.
  pub fn ffframe_convert_decoded(
    src: *const AVFrame,
    dst: *mut AVFrame,
    unspecified_full: c_int,
  ) -> c_int;
  // ========================================================================
  // AVCodecContext Setters
  // ========================================================================

  pub fn ffctx_set_width(ctx: *mut AVCodecContext, width: c_int);
  pub fn ffctx_set_height(ctx: *mut AVCodecContext, height: c_int);
  pub fn ffctx_set_coded_width(ctx: *mut AVCodecContext, width: c_int);
  pub fn ffctx_set_coded_height(ctx: *mut AVCodecContext, height: c_int);
  pub fn ffctx_set_pix_fmt(ctx: *mut AVCodecContext, pix_fmt: c_int);
  pub fn ffctx_set_bit_rate(ctx: *mut AVCodecContext, bit_rate: i64);
  pub fn ffctx_set_rc_max_rate(ctx: *mut AVCodecContext, rc_max_rate: i64);
  pub fn ffctx_set_rc_buffer_size(ctx: *mut AVCodecContext, rc_buffer_size: c_int);
  pub fn ffctx_set_qmin(ctx: *mut AVCodecContext, qmin: c_int);
  pub fn ffctx_set_qmax(ctx: *mut AVCodecContext, qmax: c_int);
  pub fn ffctx_get_qmin(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_qmax(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_set_gop_size(ctx: *mut AVCodecContext, gop_size: c_int);
  pub fn ffctx_set_max_b_frames(ctx: *mut AVCodecContext, max_b_frames: c_int);
  pub fn ffctx_set_has_b_frames(ctx: *mut AVCodecContext, has_b_frames: c_int);
  pub fn ffctx_get_has_b_frames(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_set_get_buffer(
    ctx: *mut AVCodecContext,
    get_buffer: GetBuffer,
    opaque: *mut std::ffi::c_void,
  );
  pub fn ffctx_get_opaque(ctx: *const AVCodecContext) -> *mut std::ffi::c_void;
  pub fn ffctx_set_time_base(ctx: *mut AVCodecContext, num: c_int, den: c_int);
  pub fn ffctx_set_framerate(ctx: *mut AVCodecContext, num: c_int, den: c_int);
  pub fn ffctx_set_sample_aspect_ratio(ctx: *mut AVCodecContext, num: c_int, den: c_int);
  pub fn ffctx_set_thread_count(ctx: *mut AVCodecContext, thread_count: c_int);
  pub fn ffctx_set_thread_type(ctx: *mut AVCodecContext, thread_type: c_int);
  pub fn ffctx_set_color_primaries(ctx: *mut AVCodecContext, color_primaries: c_int);
  pub fn ffctx_set_color_trc(ctx: *mut AVCodecContext, color_trc: c_int);
  pub fn ffctx_set_colorspace(ctx: *mut AVCodecContext, colorspace: c_int);
  pub fn ffctx_set_color_range(ctx: *mut AVCodecContext, color_range: c_int);
  pub fn ffctx_set_flags(ctx: *mut AVCodecContext, flags: c_int);
  pub fn ffctx_set_flags2(ctx: *mut AVCodecContext, flags2: c_int);
  pub fn ffctx_set_profile(ctx: *mut AVCodecContext, profile: c_int);
  pub fn ffctx_set_level(ctx: *mut AVCodecContext, level: c_int);
  pub fn ffctx_set_hw_device_ctx(ctx: *mut AVCodecContext, hw_device_ctx: *mut AVBufferRef);
  pub fn ffctx_set_hw_frames_ctx(ctx: *mut AVCodecContext, hw_frames_ctx: *mut AVBufferRef);

  /// Set up get_format callback for hardware decoding.
  /// Must be called after setting hw_device_ctx but before avcodec_open2().
  pub fn ffctx_set_hw_get_format(ctx: *mut AVCodecContext, hw_pix_fmt: c_int);

  /// What that callback chooses from the formats a decoder offers, a list that ends with
  /// AV_PIX_FMT_NONE.
  pub fn ff_choose_format(pix_fmts: *const c_int, hw_pix_fmt: c_int) -> c_int;

  // ========================================================================
  // AVCodecHWConfig Accessors
  // ========================================================================

  /// Get the pixel format from a codec hardware config.
  pub fn ffhwconfig_get_pix_fmt(config: *const crate::ffi::hwaccel::AVCodecHWConfig) -> c_int;

  /// Get the methods bitmask from a codec hardware config.
  pub fn ffhwconfig_get_methods(config: *const crate::ffi::hwaccel::AVCodecHWConfig) -> c_int;

  /// Get the device type from a codec hardware config.
  pub fn ffhwconfig_get_device_type(config: *const crate::ffi::hwaccel::AVCodecHWConfig) -> c_int;

  /// Check if codec supports hardware decoding with a specific device type.
  /// Returns the pixel format if supported, or AV_PIX_FMT_NONE if not.
  pub fn ff_codec_get_hw_pix_fmt(codec: *const AVCodec, device_type: c_int) -> c_int;

  // ========================================================================
  // AVCodecContext Getters
  // ========================================================================

  pub fn ffctx_get_width(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_height(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_coded_width(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_coded_height(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_pix_fmt(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_bit_rate(ctx: *const AVCodecContext) -> i64;
  pub fn ffctx_get_gop_size(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_max_b_frames(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_time_base(ctx: *const AVCodecContext, num: *mut c_int, den: *mut c_int);
  pub fn ffctx_get_framerate(ctx: *const AVCodecContext, num: *mut c_int, den: *mut c_int);
  pub fn ffctx_get_profile(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_level(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_extradata(ctx: *const AVCodecContext) -> *const u8;
  pub fn ffctx_get_extradata_size(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_set_extradata(ctx: *mut AVCodecContext, data: *const u8, size: c_int) -> c_int;
  pub fn ffctx_get_flags(ctx: *const AVCodecContext) -> c_int;

  // ========================================================================
  // AVCodecContext Audio Setters
  // ========================================================================

  pub fn ffctx_set_sample_rate(ctx: *mut AVCodecContext, sample_rate: c_int);
  pub fn ffctx_set_sample_fmt(ctx: *mut AVCodecContext, sample_fmt: c_int);
  pub fn ffctx_set_channels(ctx: *mut AVCodecContext, channels: c_int);
  pub fn ffctx_set_channel_layout(ctx: *mut AVCodecContext, channel_layout: u64);
  pub fn ffctx_set_frame_size(ctx: *mut AVCodecContext, frame_size: c_int);

  // ========================================================================
  // AVCodecContext Audio Getters
  // ========================================================================

  pub fn ffctx_get_sample_rate(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_sample_fmt(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_channels(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_channel_layout(ctx: *const AVCodecContext) -> u64;
  pub fn ffctx_get_frame_size(ctx: *const AVCodecContext) -> c_int;
  pub fn ffctx_get_initial_padding(ctx: *const AVCodecContext) -> c_int;

  // ========================================================================
  // AVFrame Setters
  // ========================================================================

  pub fn ffframe_set_width(frame: *mut AVFrame, width: c_int);
  pub fn ffframe_set_height(frame: *mut AVFrame, height: c_int);
  pub fn ffframe_set_format(frame: *mut AVFrame, format: c_int);
  pub fn ffframe_set_pts(frame: *mut AVFrame, pts: i64);
  pub fn ffframe_get_opaque(frame: *const AVFrame) -> *mut std::ffi::c_void;
  pub fn ffframe_set_opaque(frame: *mut AVFrame, opaque: *mut std::ffi::c_void);
  pub fn ffpkt_get_opaque(pkt: *const AVPacket) -> *mut std::ffi::c_void;
  pub fn ffpkt_set_opaque(pkt: *mut AVPacket, opaque: *mut std::ffi::c_void);
  pub fn ffframe_set_duration(frame: *mut AVFrame, duration: i64);
  pub fn ffframe_set_pkt_dts(frame: *mut AVFrame, pkt_dts: i64);
  pub fn ffframe_set_time_base(frame: *mut AVFrame, num: c_int, den: c_int);
  pub fn ffframe_set_key_frame(frame: *mut AVFrame, key_frame: c_int);
  pub fn ffframe_set_pict_type(frame: *mut AVFrame, pict_type: c_int);
  pub fn ffframe_set_color_primaries(frame: *mut AVFrame, color_primaries: c_int);
  pub fn ffframe_set_color_trc(frame: *mut AVFrame, color_trc: c_int);
  pub fn ffframe_set_colorspace(frame: *mut AVFrame, colorspace: c_int);
  pub fn ffframe_set_color_range(frame: *mut AVFrame, color_range: c_int);
  pub fn ffframe_set_sample_aspect_ratio(frame: *mut AVFrame, num: c_int, den: c_int);
  pub fn ffframe_set_quality(frame: *mut AVFrame, quality: c_int);
  pub fn ffframe_set_data(frame: *mut AVFrame, plane: c_int, data: *mut u8);
  pub fn ffframe_set_linesize(frame: *mut AVFrame, plane: c_int, linesize: c_int);

  // ========================================================================
  // AVFrame Getters
  // ========================================================================

  pub fn ffframe_get_width(frame: *const AVFrame) -> c_int;
  pub fn ffframe_get_height(frame: *const AVFrame) -> c_int;
  pub fn ffframe_get_format(frame: *const AVFrame) -> c_int;
  pub fn ffframe_get_pts(frame: *const AVFrame) -> i64;
  pub fn ffframe_get_duration(frame: *const AVFrame) -> i64;
  pub fn ffframe_get_pkt_dts(frame: *const AVFrame) -> i64;
  pub fn ffframe_get_time_base(frame: *const AVFrame, num: *mut c_int, den: *mut c_int);
  pub fn ffframe_get_key_frame(frame: *const AVFrame) -> c_int;
  pub fn ffframe_get_pict_type(frame: *const AVFrame) -> c_int;
  pub fn ffframe_get_color_primaries(frame: *const AVFrame) -> c_int;
  pub fn ffframe_get_color_trc(frame: *const AVFrame) -> c_int;
  pub fn ffframe_get_colorspace(frame: *const AVFrame) -> c_int;
  pub fn ffframe_get_color_range(frame: *const AVFrame) -> c_int;
  pub fn ffframe_get_quality(frame: *const AVFrame) -> c_int;

  // ========================================================================
  // AVFrame Audio Setters
  // ========================================================================

  pub fn ffframe_set_nb_samples(frame: *mut AVFrame, nb_samples: c_int);
  pub fn ffframe_set_sample_rate(frame: *mut AVFrame, sample_rate: c_int);
  pub fn ffframe_set_channels(frame: *mut AVFrame, channels: c_int);
  pub fn ffframe_set_channel_layout(frame: *mut AVFrame, channel_layout: u64);

  // ========================================================================
  // AVFrame Audio Getters
  // ========================================================================

  pub fn ffframe_get_nb_samples(frame: *const AVFrame) -> c_int;
  pub fn ffframe_get_sample_rate(frame: *const AVFrame) -> c_int;
  pub fn ffframe_get_channels(frame: *const AVFrame) -> c_int;
  pub fn ffframe_get_channel_layout(frame: *const AVFrame) -> u64;

  // ========================================================================
  // AVFrame Data Access
  // ========================================================================

  pub fn ffframe_data(frame: *mut AVFrame, plane: c_int) -> *mut u8;
  pub fn ffframe_data_const(frame: *const AVFrame, plane: c_int) -> *const u8;
  pub fn ffframe_linesize(frame: *const AVFrame, plane: c_int) -> c_int;

  /// Get the hardware frames context from an AVFrame.
  /// Returns NULL if the frame has no hardware frames context.
  pub fn ffframe_get_hw_frames_ctx(frame: *const AVFrame) -> *mut AVBufferRef;

  /// Make the luma plane of `alpha` the alpha plane of `frame` (shared buffer) and set `format`
  pub fn ffframe_attach_alpha(frame: *mut AVFrame, alpha: *const AVFrame, format: c_int) -> c_int;

  // ========================================================================
  // AVFrame Audio Data Access (extended_data for planar audio)
  // ========================================================================

  pub fn ffframe_get_extended_data(frame: *mut AVFrame) -> *mut *mut u8;
  pub fn ffframe_get_extended_data_const(frame: *const AVFrame) -> *const *const u8;
  pub fn ffframe_extended_data_plane(frame: *mut AVFrame, plane: c_int) -> *mut u8;
  pub fn ffframe_set_extended_data(frame: *mut AVFrame, extended_data: *mut *mut u8);

  // ========================================================================
  // AVPacket Getters
  // ========================================================================

  pub fn ffpkt_data(pkt: *const AVPacket) -> *const u8;
  pub fn ffpkt_data_mut(pkt: *mut AVPacket) -> *mut u8;
  pub fn ffpkt_size(pkt: *const AVPacket) -> c_int;
  pub fn ffpkt_pts(pkt: *const AVPacket) -> i64;
  pub fn ffpkt_dts(pkt: *const AVPacket) -> i64;
  pub fn ffpkt_duration(pkt: *const AVPacket) -> i64;
  pub fn ffpkt_flags(pkt: *const AVPacket) -> c_int;
  pub fn ffpkt_stream_index(pkt: *const AVPacket) -> c_int;
  pub fn ffpkt_pos(pkt: *const AVPacket) -> i64;

  // ========================================================================
  // AVPacket Setters
  // ========================================================================

  pub fn ffpkt_set_pts(pkt: *mut AVPacket, pts: i64);
  pub fn ffpkt_set_dts(pkt: *mut AVPacket, dts: i64);
  pub fn ffpkt_set_duration(pkt: *mut AVPacket, duration: i64);
  pub fn ffpkt_set_flags(pkt: *mut AVPacket, flags: c_int);
  pub fn ffpkt_set_stream_index(pkt: *mut AVPacket, stream_index: c_int);

  // ========================================================================
  // Hardware Frames Context
  // ========================================================================

  pub fn ffhwframes_set_format(ref_: *mut AVBufferRef, format: c_int);
  pub fn ffhwframes_set_sw_format(ref_: *mut AVBufferRef, sw_format: c_int);
  pub fn ffhwframes_set_width(ref_: *mut AVBufferRef, width: c_int);
  pub fn ffhwframes_set_height(ref_: *mut AVBufferRef, height: c_int);
  pub fn ffhwframes_set_initial_pool_size(ref_: *mut AVBufferRef, initial_pool_size: c_int);

  pub fn ffhwframes_get_format(ref_: *mut AVBufferRef) -> c_int;
  pub fn ffhwframes_get_sw_format(ref_: *mut AVBufferRef) -> c_int;
  pub fn ffhwframes_get_width(ref_: *mut AVBufferRef) -> c_int;
  pub fn ffhwframes_get_height(ref_: *mut AVBufferRef) -> c_int;

  // ========================================================================
  // Utility Functions
  // ========================================================================

  pub fn ff_get_buffer_size(pix_fmt: c_int, width: c_int, height: c_int, align: c_int) -> c_int;

  pub fn ff_image_fill_arrays(
    dst_data: *mut *mut u8,
    dst_linesize: *mut c_int,
    src: *const u8,
    pix_fmt: c_int,
    width: c_int,
    height: c_int,
    align: c_int,
  ) -> c_int;

  // ========================================================================
  // Audio Utility Functions
  // ========================================================================

  /// Get bytes per sample for a given sample format
  pub fn ff_get_bytes_per_sample(sample_fmt: c_int) -> c_int;

  /// Check if sample format is planar
  pub fn ff_sample_fmt_is_planar(sample_fmt: c_int) -> c_int;

  /// Get buffer size required for audio samples
  pub fn ff_get_audio_buffer_size(
    channels: c_int,
    nb_samples: c_int,
    sample_fmt: c_int,
    align: c_int,
  ) -> c_int;

  /// Fill audio data pointers and linesize for packed data
  pub fn ff_samples_fill_arrays(
    audio_data: *mut *mut u8,
    linesize: *mut c_int,
    buf: *const u8,
    channels: c_int,
    nb_samples: c_int,
    sample_fmt: c_int,
    align: c_int,
  ) -> c_int;

  // ========================================================================
  // AVFormatContext Accessors (libavformat)
  // ========================================================================

  pub fn fffmt_set_pb(ctx: *mut AVFormatContext, pb: *mut AVIOContext);
  pub fn fffmt_get_pb(ctx: *mut AVFormatContext) -> *mut AVIOContext;
  pub fn fffmt_get_nb_streams(ctx: *const AVFormatContext) -> c_uint;
  pub fn fffmt_get_stream(ctx: *mut AVFormatContext, index: c_uint) -> *mut AVStream;
  pub fn fffmt_get_duration(ctx: *const AVFormatContext) -> i64;
  pub fn fffmt_get_bit_rate(ctx: *const AVFormatContext) -> i64;
  pub fn fffmt_get_oformat(ctx: *const AVFormatContext) -> *const AVOutputFormat;
  pub fn fffmt_get_iformat(ctx: *const AVFormatContext) -> *const AVInputFormat;
  pub fn fffmt_get_oformat_flags(ctx: *const AVFormatContext) -> c_int;
  pub fn fffmt_set_io_callbacks(ctx: *mut AVFormatContext, io_open: IoOpenFn, io_close2: IoCloseFn);

  // ========================================================================
  // AVStream Accessors
  // ========================================================================

  pub fn ffstream_get_index(stream: *const AVStream) -> c_int;
  pub fn ffstream_get_codecpar(stream: *mut AVStream) -> *mut AVCodecParameters;
  pub fn ffstream_get_codecpar_const(stream: *const AVStream) -> *const AVCodecParameters;
  pub fn ffstream_get_time_base(stream: *const AVStream, num: *mut c_int, den: *mut c_int);
  pub fn ffstream_set_time_base(stream: *mut AVStream, num: c_int, den: c_int);
  pub fn ffstream_get_avg_frame_rate(stream: *const AVStream, num: *mut c_int, den: *mut c_int);
  pub fn ffstream_set_avg_frame_rate(stream: *mut AVStream, num: c_int, den: c_int);
  pub fn ffstream_get_disposition(stream: *const AVStream) -> c_int;
  pub fn ffstream_get_duration(stream: *const AVStream) -> i64;
  pub fn ffstream_get_nb_frames(stream: *const AVStream) -> i64;
  pub fn ffstream_get_start_time(stream: *const AVStream) -> i64;

  // ========================================================================
  // AVCodecParameters Accessors
  // ========================================================================

  pub fn ffcodecpar_get_codec_type(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_codec_type(par: *mut AVCodecParameters, codec_type: c_int);
  pub fn ffcodecpar_get_codec_id(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_codec_id(par: *mut AVCodecParameters, codec_id: c_int);
  pub fn ffcodecpar_get_codec_tag(par: *const AVCodecParameters) -> c_uint;
  pub fn ffcodecpar_set_codec_tag(par: *mut AVCodecParameters, codec_tag: c_uint);
  pub fn ffcodecpar_get_format(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_format(par: *mut AVCodecParameters, format: c_int);
  pub fn ffcodecpar_get_bit_rate(par: *const AVCodecParameters) -> i64;
  pub fn ffcodecpar_set_bit_rate(par: *mut AVCodecParameters, bit_rate: i64);
  pub fn ffcodecpar_get_width(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_width(par: *mut AVCodecParameters, width: c_int);
  pub fn ffcodecpar_get_height(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_height(par: *mut AVCodecParameters, height: c_int);
  pub fn ffcodecpar_get_sample_rate(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_sample_rate(par: *mut AVCodecParameters, sample_rate: c_int);
  pub fn ffcodecpar_get_channels(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_channels(par: *mut AVCodecParameters, channels: c_int);
  pub fn ffcodecpar_get_frame_size(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_frame_size(par: *mut AVCodecParameters, frame_size: c_int);
  pub fn ffcodecpar_get_initial_padding(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_initial_padding(par: *mut AVCodecParameters, samples: c_int);
  pub fn ffcodecpar_set_bits_per_raw_sample(par: *mut AVCodecParameters, bits: c_int);
  pub fn ffcodecpar_get_extradata(par: *const AVCodecParameters) -> *const u8;
  pub fn ffcodecpar_get_extradata_size(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_extradata(
    par: *mut AVCodecParameters,
    data: *const u8,
    size: c_int,
  ) -> c_int;
  pub fn ffcodecpar_get_color_primaries(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_color_primaries(par: *mut AVCodecParameters, color_primaries: c_int);
  pub fn ffcodecpar_get_color_trc(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_color_trc(par: *mut AVCodecParameters, color_trc: c_int);
  pub fn ffcodecpar_get_color_space(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_color_space(par: *mut AVCodecParameters, color_space: c_int);
  pub fn ffcodecpar_get_color_range(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_set_color_range(par: *mut AVCodecParameters, color_range: c_int);
  pub fn ffcodecpar_get_sample_aspect_ratio(
    par: *const AVCodecParameters,
    num: *mut c_int,
    den: *mut c_int,
  );
  pub fn ffcodecpar_set_sample_aspect_ratio(par: *mut AVCodecParameters, num: c_int, den: c_int);
  pub fn ffcodecpar_get_profile(par: *const AVCodecParameters) -> c_int;
  pub fn ffcodecpar_get_level(par: *const AVCodecParameters) -> c_int;

  // ========================================================================
  // AVIOContext Accessors
  // ========================================================================

  pub fn fffio_free(ctx: *mut *mut AVIOContext);
  pub fn fffio_get_opaque(ctx: *mut AVIOContext) -> *mut c_void;
  pub fn fffio_get_error(ctx: *const AVIOContext) -> c_int;
  pub fn fffio_set_seekable(ctx: *mut AVIOContext, seekable: c_int);
}

// ============================================================================
// Encoder Properties
// ============================================================================

unsafe extern "C" {
  /// Name of the codec, a static string
  pub fn ffcodec_get_name(codec: *const AVCodec) -> *const c_char;
  /// AV_CODEC_CAP_* flags
  pub fn ffcodec_get_capabilities(codec: *const AVCodec) -> c_int;
  /// 1 when the codec's private options include `name`
  pub fn ffcodec_has_option(codec: *const AVCodec, name: *const c_char) -> c_int;
  /// 1 when the encoder takes frames in `pix_fmt`, or does not say which formats it takes
  pub fn ffcodec_supports_pix_fmt(codec: *const AVCodec, pix_fmt: c_int) -> c_int;
  /// The sample rates the encoder takes, and how many there are. None when it takes any, or does
  /// not say which.
  pub fn ffcodec_get_sample_rates(codec: *const AVCodec, rates: *mut *const c_int) -> c_int;
  /// Add a region of interest that covers the whole frame, with the given quantizer offset
  pub fn ffframe_add_full_roi(frame: *mut AVFrame, offset_num: c_int, offset_den: c_int) -> c_int;
  /// Set the crop fields to a rect of the frame, for av_frame_apply_cropping()
  pub fn ffframe_set_crop(frame: *mut AVFrame, x: c_int, y: c_int, width: c_int, height: c_int);
}

/// Encoder flag AV_CODEC_CAP_ENCODER_FLUSH: avcodec_flush_buffers() works on the encoder
pub const AV_CODEC_CAP_ENCODER_FLUSH: c_int = 1 << 21;

// ============================================================================
// Thread Type Flags
// ============================================================================

/// Decode more than one frame at once
pub const FF_THREAD_FRAME: c_int = 1;

/// Decode more than one part of a single frame at once
pub const FF_THREAD_SLICE: c_int = 2;

// ============================================================================
// Codec Flags
// ============================================================================

pub mod codec_flag {
  use std::os::raw::c_int;

  /// Use internal 2-pass rate control in first pass mode
  pub const PASS1: c_int = 1 << 9;

  /// Use internal 2-pass rate control in second pass mode
  pub const PASS2: c_int = 1 << 10;

  /// Place global headers in extradata instead of every keyframe
  pub const GLOBAL_HEADER: c_int = 1 << 22;

  /// Don't output frames whose parameters differ from first decoded frame
  pub const DROPCHANGED: c_int = 1 << 5;

  /// Propagate AVPacket.opaque to decoded AVFrame.opaque
  pub const COPY_OPAQUE: c_int = 1 << 7;

  /// Preserve AVFrame.duration through avcodec_send_frame instead of zeroing
  /// it on the internal copy; duration must be in AVCodecContext.time_base units
  pub const FRAME_DURATION: c_int = 1 << 8;

  /// Use only bitexact stuff (except (I)DCT)
  pub const BITEXACT: c_int = 1 << 23;

  /// Allow non-spec-compliant speedup tricks
  pub const FAST: c_int = 1 << 0;

  /// Codec can export data for HW decoding
  pub const EXPORT_DATA: c_int = 1 << 5;

  /// Output even potentially corrupted frames (decoder)
  /// Helps ensure all frames are output even if they have minor issues
  pub const OUTPUT_CORRUPT: c_int = 1 << 3;

  /// Force low delay decoding (decoder)
  /// Reduces frame buffering at the cost of less error resilience
  pub const LOW_DELAY: c_int = 1 << 19;
}

pub mod codec_flag2 {
  use std::os::raw::c_int;

  /// Allow non-compliant speedup tricks
  pub const FAST: c_int = 1 << 0;

  /// Skip bitstream encoding
  pub const NO_OUTPUT: c_int = 1 << 2;

  /// Place global headers at every keyframe instead of in extradata
  pub const LOCAL_HEADER: c_int = 1 << 3;

  /// Show all frames before the first keyframe
  pub const SHOW_ALL: c_int = 1 << 22;

  /// Export motion vectors into frame side data
  pub const EXPORT_MVS: c_int = 1 << 28;

  /// Leave priming samples in the decoded frames instead of dropping them
  pub const SKIP_MANUAL: c_int = 1 << 29;
}
