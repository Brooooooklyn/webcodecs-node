/*
 * Checks the encoder options added by ../patches against the real libraries:
 * the QP is read back from the bitstream, dropped layers are really dropped
 * before decoding, and rates are measured.
 *
 * Usage: wrapper_options [encoder...]
 */

#include <math.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavcodec/bsf.h>
#include <libavutil/hash.h>
#include <libavutil/imgutils.h>
#include <libavutil/opt.h>
#include <libavutil/pixdesc.h>
#include <libavutil/video_enc_params.h>

#define WIDTH 320
#define HEIGHT 192
#define FPS 30
#define MAX_PACKETS 256
#define HASH_SIZE 64

#define CHECK(expr)                                                            \
  do {                                                                         \
    int check_ret = (expr);                                                    \
    if (check_ret < 0) {                                                       \
      fprintf(stderr, "%s:%d: %s: %s\n", __FILE__, __LINE__, #expr,            \
              av_err2str(check_ret));                                          \
      exit(1);                                                                 \
    }                                                                          \
  } while (0)

#define ENSURE(expr) CHECK((expr) ? 0 : AVERROR_BUG)

/* Which of the options a wrapper has. */
#define FRAME_QP 1
#define LIVE_CONFIG 2
#define ENCODER_FLUSH 4
#define TEMPORAL_LAYERS 8
/* Changes the rate without the option, once it runs with a peak equal to it. */
#define LIVE_VBV 16

typedef struct Encoder {
  const char *name;
  const char *label;
  enum AVPixelFormat pix_fmt;
  const char *options;
  int features;
  int max_quantizer;
  /* The quantizer that the library uses for a requested one. */
  int (*effective_quantizer)(int);
} Encoder;

static int same(int quantizer) { return quantizer; }

/* 64 steps, rounded up as Chromium does. */
static int vp9_av1_step(int q_index) {
  if (q_index > 249)
    return 255;
  if (q_index > 244)
    return 249;
  return (q_index + 3) / 4 * 4;
}

static int vp8_step(int q_index) {
  static const uint8_t steps[] = {
      0,  1,  2,  3,  4,  5,  7,   8,   9,   10,  12,  13,  15,  17,  18,  19,
      20, 21, 23, 24, 25, 26, 27,  28,  29,  30,  31,  33,  35,  37,  39,  41,
      43, 45, 47, 49, 51, 53, 55,  57,  59,  61,  64,  67,  70,  73,  76,  79,
      82, 85, 88, 91, 94, 97, 100, 103, 106, 109, 112, 115, 118, 121, 124, 127};
  int i = 0;
  while (steps[i] < q_index)
    i++;
  return steps[i];
}

#define VP9_REALTIME "deadline=realtime:cpu-used=8:lag-in-frames=0"
/* With a positive speed, VP8 adapts to the time that the encoder takes. */
#define VP8_REALTIME "deadline=realtime:cpu-used=-8:lag-in-frames=0"
#define ALL (FRAME_QP | LIVE_CONFIG | ENCODER_FLUSH | TEMPORAL_LAYERS)

static const Encoder encoders[] = {
    {"libx264", "libx264", AV_PIX_FMT_YUV420P,
     "preset=ultrafast:tune=zerolatency", FRAME_QP | TEMPORAL_LAYERS | LIVE_VBV,
     51, same},
    /* Everything that could vary the QP or add delay. */
    {"libx264", "libx264 placebo", AV_PIX_FMT_YUV420P, "preset=placebo",
     FRAME_QP | TEMPORAL_LAYERS, 51, same},
    {"libx264", "libx264 10-bit", AV_PIX_FMT_YUV420P10, "preset=medium",
     FRAME_QP | TEMPORAL_LAYERS, 51, same},
    {"libx265", "libx265", AV_PIX_FMT_YUV420P,
     "preset=ultrafast:tune=zerolatency:x265-params=log-level=1", FRAME_QP, 51,
     same},
    {"libx265", "libx265 10-bit", AV_PIX_FMT_YUV420P10,
     "preset=medium:x265-params=log-level=1", FRAME_QP, 51, same},
    {"libvpx", "libvpx", AV_PIX_FMT_YUV420P, VP8_REALTIME, ALL, 127, vp8_step},
    {"libvpx", "libvpx alpha", AV_PIX_FMT_YUVA420P,
     VP8_REALTIME ":auto-alt-ref=0", ALL, 127, vp8_step},
    {"libvpx-vp9", "libvpx-vp9", AV_PIX_FMT_YUV420P, VP9_REALTIME, ALL, 255,
     vp9_av1_step},
    {"libvpx-vp9", "libvpx-vp9 10-bit", AV_PIX_FMT_YUV420P10, VP9_REALTIME, ALL,
     255, vp9_av1_step},
    {"libvpx-vp9", "libvpx-vp9 good", AV_PIX_FMT_YUV420P,
     "deadline=good:cpu-used=4:lag-in-frames=5",
     FRAME_QP | LIVE_CONFIG | ENCODER_FLUSH, 255, vp9_av1_step},
    {"libvpx-vp9", "libvpx-vp9 alpha", AV_PIX_FMT_YUVA420P, VP9_REALTIME, ALL,
     255, vp9_av1_step},
    {"libaom-av1", "libaom-av1", AV_PIX_FMT_YUV420P,
     "usage=realtime:cpu-used=10:lag-in-frames=0", ALL, 255, vp9_av1_step},
    {"libaom-av1", "libaom-av1 10-bit", AV_PIX_FMT_YUV420P10,
     "usage=realtime:cpu-used=11:lag-in-frames=0", ALL, 255, vp9_av1_step},
    {"libaom-av1", "libaom-av1 good", AV_PIX_FMT_YUV420P,
     "usage=good:cpu-used=6:lag-in-frames=5",
     FRAME_QP | LIVE_CONFIG | ENCODER_FLUSH, 255, vp9_av1_step},
};

static const char *current;
static int failures;

static void report(int ok, const char *fmt, ...) {
  va_list args;
  va_start(args, fmt);
  printf("%s %s: ", ok ? "ok  " : "FAIL", current);
  vprintf(fmt, args);
  printf("\n");
  va_end(args);
  failures += !ok;
}

/* ---- Bitstream inspection ------------------------------------------------ */

typedef struct Syntax {
  int hevc_init_qp;
  int hevc_slice_qp;
  int base_q;
  int varying; /* the stream allows a QP that differs within the frame */
} Syntax;

static Syntax syntax;

static void log_callback(void *avcl, int level, const char *fmt, va_list args) {
  char line[1024];
  char name[128];
  const char *value;
  int v;

  if (level <= AV_LOG_WARNING) {
    av_log_default_callback(avcl, level, fmt, args);
    return;
  }
  if (level != AV_LOG_INFO)
    return;

  /* trace_headers: position, name, bits = value */
  vsnprintf(line, sizeof(line), fmt, args);
  value = strrchr(line, '=');
  if (!value || sscanf(line, "%*d %127s", name) != 1)
    return;
  v = atoi(value + 1);

  if (!strcmp(name, "init_qp_minus26"))
    syntax.hevc_init_qp = 26 + v;
  else if (!strcmp(name, "slice_qp_delta"))
    syntax.hevc_slice_qp = v;
  else if (!strcmp(name, "base_q_idx") || !strcmp(name, "base_qindex"))
    syntax.base_q = v;
  else if (!strcmp(name, "cu_qp_delta_enabled_flag") ||
           !strcmp(name, "segmentation_enabled") ||
           !strcmp(name, "delta_q_present"))
    syntax.varying |= v;
}

/* ---- Encoding and decoding ----------------------------------------------- */

typedef struct Packets {
  AVPacket *list[MAX_PACKETS];
  int nb;
} Packets;

static void free_packets(Packets *packets) {
  for (int i = 0; i < packets->nb; i++)
    av_packet_free(&packets->list[i]);
  packets->nb = 0;
}

static int has_alpha(const AVCodecContext *ctx) {
  return av_pix_fmt_desc_get(ctx->pix_fmt)->flags & AV_PIX_FMT_FLAG_ALPHA;
}

static AVCodecContext *new_encoder(const Encoder *encoder) {
  const AVCodec *codec = avcodec_find_encoder_by_name(encoder->name);
  AVCodecContext *ctx = avcodec_alloc_context3(codec);

  ENSURE(ctx);
  ctx->width = WIDTH;
  ctx->height = HEIGHT;
  ctx->pix_fmt = encoder->pix_fmt;
  ctx->time_base = (AVRational){1, FPS};
  ctx->framerate = (AVRational){FPS, 1};
  ctx->gop_size = 1000;
  ctx->thread_count = 2;
  CHECK(
      av_opt_set_from_string(ctx->priv_data, encoder->options, NULL, "=", ":"));
  return ctx;
}

static void set_rate(AVCodecContext *ctx, int64_t rate) {
  ctx->bit_rate = ctx->rc_max_rate = ctx->rc_min_rate = rate;
  ctx->rc_buffer_size = rate / 2;
}

static void set_option(AVCodecContext *ctx, const char *name, int64_t value) {
  CHECK(av_opt_set_int(ctx->priv_data, name, value, 0));
}

/* A moving pattern with noise, so that the size depends on the quantizer. */
static void draw(AVFrame *frame, int index) {
  const AVPixFmtDescriptor *desc = av_pix_fmt_desc_get(frame->format);
  unsigned seed = 12345;

  CHECK(av_frame_make_writable(frame));
  for (int p = 0; p < desc->nb_components; p++) {
    int chroma = p == 1 || p == 2;
    int w = chroma ? WIDTH / 2 : WIDTH, h = chroma ? HEIGHT / 2 : HEIGHT;
    int shift = desc->comp[p].depth - 8;

    for (int y = 0; y < h; y++) {
      uint8_t *row = frame->data[p] + y * frame->linesize[p];
      for (int x = 0; x < w; x++) {
        double v = 128 + 50 * sin((x + index * 3) / 7.0) +
                   30 * cos((y + index * 2) / 5.0);
        seed = seed * 1103515245u + 12345u;
        v += seed >> 16 & 31;
        if (shift)
          ((uint16_t *)row)[x] = (int)v << shift | (seed >> 24 & 3);
        else
          row[x] = (int)v;
      }
    }
  }
}

static int receive(AVCodecContext *ctx, Packets *out) {
  for (;;) {
    AVPacket *pkt = av_packet_alloc();
    int ret = avcodec_receive_packet(ctx, pkt);

    if (ret < 0) {
      av_packet_free(&pkt);
      return ret == AVERROR(EAGAIN) || ret == AVERROR_EOF ? 0 : ret;
    }
    ENSURE(out->nb < MAX_PACKETS);
    out->list[out->nb++] = pkt;
  }
}

static int send_picture_at(AVCodecContext *ctx, int index, int64_t pts,
                           int quantizer, int key, Packets *out) {
  static AVFrame *frame;
  int ret;

  if (frame && frame->format != ctx->pix_fmt)
    av_frame_free(&frame);
  if (!frame) {
    frame = av_frame_alloc();
    frame->format = ctx->pix_fmt;
    frame->width = WIDTH;
    frame->height = HEIGHT;
    CHECK(av_frame_get_buffer(frame, 0));
  }
  draw(frame, index);
  frame->pts = pts;
  frame->quality = quantizer >= 0 ? (quantizer + 1) * FF_QP2LAMBDA : 0;
  frame->pict_type = key ? AV_PICTURE_TYPE_I : AV_PICTURE_TYPE_NONE;
  ret = avcodec_send_frame(ctx, frame);
  return ret < 0 ? ret : receive(ctx, out);
}

static int send_picture(AVCodecContext *ctx, int index, int quantizer, int key,
                        Packets *out) {
  return send_picture_at(ctx, index, index, quantizer, key, out);
}

static int drain(AVCodecContext *ctx, Packets *out) {
  int ret = avcodec_send_frame(ctx, NULL);
  return ret < 0 ? ret : receive(ctx, out);
}

static int temporal_id(const AVPacket *pkt) {
  size_t size;
  const uint8_t *data =
      av_packet_get_side_data(pkt, AV_PKT_DATA_STRINGS_METADATA, &size);
  AVDictionary *dict = NULL;
  const AVDictionaryEntry *entry;
  int id = -1;

  if (!data)
    return -1;
  CHECK(av_packet_unpack_dictionary(data, size, &dict));
  entry = av_dict_get(dict, "temporal_id", NULL, 0);
  if (entry && av_dict_count(dict) == 1)
    id = atoi(entry->value);
  av_dict_free(&dict);
  return id;
}

/* The packets of the alpha plane, which is a stream of its own. */
static Packets alpha_packets(const Packets *packets) {
  Packets alpha = {0};

  for (int i = 0; i < packets->nb; i++) {
    const AVPacket *pkt = packets->list[i];
    size_t size;
    const uint8_t *data = av_packet_get_side_data(
        pkt, AV_PKT_DATA_MATROSKA_BLOCKADDITIONAL, &size);
    AVPacket *copy = av_packet_alloc();

    ENSURE(copy && data && size > 8);
    CHECK(av_new_packet(copy, size - 8));
    memcpy(copy->data, data + 8, size - 8);
    CHECK(av_packet_copy_props(copy, pkt));
    alpha.list[alpha.nb++] = copy;
  }
  return alpha;
}

typedef struct Picture {
  int decoded;
  int qp;      /* -1 if the decoder does not tell */
  int uniform; /* every block has that QP */
  char hash[2 * HASH_SIZE + 1];
} Picture;

static void inspect(const AVFrame *frame, Picture *pic) {
  AVFrameSideData *sd =
      av_frame_get_side_data(frame, AV_FRAME_DATA_VIDEO_ENC_PARAMS);
  int size = av_image_get_buffer_size(frame->format, WIDTH, HEIGHT, 1);
  uint8_t *data = av_malloc(size);
  struct AVHashContext *hash;

  ENSURE(data);
  CHECK(av_image_copy_to_buffer(data, size, (const uint8_t *const *)frame->data,
                                frame->linesize, frame->format, WIDTH, HEIGHT,
                                1));
  CHECK(av_hash_alloc(&hash, "MD5"));
  av_hash_init(hash);
  av_hash_update(hash, data, size);
  av_hash_final_hex(hash, (uint8_t *)pic->hash, sizeof(pic->hash));
  av_hash_freep(&hash);
  av_free(data);

  pic->decoded = 1;
  pic->qp = -1;
  if (sd) {
    AVVideoEncParams *par = (AVVideoEncParams *)sd->data;
    int delta =
        par->nb_blocks ? av_video_enc_params_block(par, 0)->delta_qp : 0;
    pic->qp = par->qp + delta;
    if (par->type == AV_VIDEO_ENC_PARAMS_H264)
      pic->qp -= 6 * (av_pix_fmt_desc_get(frame->format)->comp[0].depth - 8);
    pic->uniform = 1;
    for (unsigned i = 0; i < par->nb_blocks; i++)
      pic->uniform &= av_video_enc_params_block(par, i)->delta_qp == delta;
  }
}

static int receive_pictures(AVCodecContext *ctx, Picture *pictures) {
  AVFrame *frame = av_frame_alloc();
  int ret;

  while ((ret = avcodec_receive_frame(ctx, frame)) >= 0) {
    ENSURE(frame->pts >= 0 && frame->pts < MAX_PACKETS);
    inspect(frame, &pictures[frame->pts]);
  }
  av_frame_free(&frame);
  return ret == AVERROR(EAGAIN) || ret == AVERROR_EOF ? 0 : ret;
}

/* Decode the packets of the layers up to max_id. */
static int decode_with(const AVCodec *codec, const Packets *packets, int max_id,
                       Picture *pictures) {
  AVCodecContext *ctx = avcodec_alloc_context3(codec);
  int ret = 0;

  ENSURE(codec && ctx);
  memset(pictures, 0, MAX_PACKETS * sizeof(*pictures));
  ctx->err_recognition = AV_EF_CRCCHECK | AV_EF_BITSTREAM | AV_EF_EXPLODE;
  ctx->export_side_data = AV_CODEC_EXPORT_DATA_VIDEO_ENC_PARAMS;
  ctx->pkt_timebase = (AVRational){1, FPS};
  CHECK(avcodec_open2(ctx, codec, NULL));

  for (int i = 0; ret >= 0 && i < packets->nb; i++) {
    if (temporal_id(packets->list[i]) > max_id)
      continue;
    ret = avcodec_send_packet(ctx, packets->list[i]);
    if (ret >= 0)
      ret = receive_pictures(ctx, pictures);
  }
  if (ret >= 0)
    ret = avcodec_send_packet(ctx, NULL);
  if (ret >= 0)
    ret = receive_pictures(ctx, pictures);
  avcodec_free_context(&ctx);
  return ret;
}

static int decode(enum AVCodecID id, const Packets *packets, int max_id,
                  Picture *pictures) {
  /* The decoder of FFmpeg itself needs hardware for AV1. */
  return decode_with(id == AV_CODEC_ID_AV1
                         ? avcodec_find_decoder_by_name("libdav1d")
                         : avcodec_find_decoder(id),
                     packets, max_id, pictures);
}

/* ---- Tests --------------------------------------------------------------- */

/* The quantizer that the headers of a packet carry. */
static void parse_headers(AVBSFContext *bsf, const AVPacket *pkt) {
  AVPacket *copy = av_packet_clone(pkt);

  ENSURE(copy);
  CHECK(av_bsf_send_packet(bsf, copy));
  CHECK(av_bsf_receive_packet(bsf, copy));
  av_packet_free(&copy);
}

static void check_quantizers(const Encoder *encoder, const AVCodecContext *ctx,
                             const Packets *packets, const int *requests,
                             const char *what) {
  static Picture pictures[MAX_PACKETS];
  AVBSFContext *bsf;
  int bad = 0, varying = 0;

  CHECK(av_bsf_alloc(av_bsf_get_by_name("trace_headers"), &bsf));
  CHECK(avcodec_parameters_from_context(bsf->par_in, ctx));
  CHECK(av_bsf_init(bsf));
  CHECK(decode(ctx->codec_id, packets, 3, pictures));

  for (int i = 0; i < packets->nb; i++) {
    int pts = packets->list[i]->pts;
    int expected, actual;

    if (requests[pts] < 0)
      continue;
    expected = encoder->effective_quantizer(requests[pts]);

    memset(&syntax, 0, offsetof(Syntax, hevc_init_qp));
    syntax.varying = 0;
    parse_headers(bsf, packets->list[i]);
    if (ctx->codec_id == AV_CODEC_ID_H264) {
      actual = pictures[pts].qp;
      syntax.varying = !pictures[pts].uniform;
    } else if (ctx->codec_id == AV_CODEC_ID_HEVC) {
      actual = syntax.hevc_init_qp + syntax.hevc_slice_qp;
    } else {
      actual = syntax.base_q;
    }

    if (actual != expected) {
      printf("     frame %d: requested %d, expected %d, got %d\n", pts,
             requests[pts], expected, actual);
      bad++;
    }
    varying += !!syntax.varying;
  }
  av_bsf_free(&bsf);
  report(!bad && !varying,
         "%s: %d packets, %d with a wrong quantizer, "
         "%d where it varies within the frame",
         what, packets->nb, bad, varying);
}

/* The pictures of the lower layers do not depend on the upper layers. */
static void check_layers(enum AVCodecID id, const Packets *packets, int layers,
                         const char *plane) {
  static Picture all[MAX_PACKETS], some[MAX_PACKETS];

  CHECK(decode(id, packets, layers, all));
  for (int max_id = layers - 1; max_id >= 0; max_id--) {
    int kept = 0, differs = 0, ret = decode(id, packets, max_id, some);

    for (int i = 0; i < packets->nb; i++) {
      if (temporal_id(packets->list[i]) > max_id)
        continue;
      kept++;
      differs += !some[i].decoded || !all[i].decoded ||
                 strcmp(some[i].hash, all[i].hash);
    }
    report(ret >= 0 && !differs,
           "%d layers%s: %d of %d frames differ without the layers "
           "above %d%s%s",
           layers, plane, differs, kept, max_id, ret < 0 ? ", " : "",
           ret < 0 ? av_err2str(ret) : "");
  }
}

/* The decoders for AV1 return the same pictures. */
static void compare_av1_decoders(const Packets *packets) {
  static Picture dav1d[MAX_PACKETS], aom[MAX_PACKETS];
  int differs = 0;

  CHECK(decode(AV_CODEC_ID_AV1, packets, 3, dav1d));
  CHECK(
      decode_with(avcodec_find_decoder_by_name("libaom-av1"), packets, 3, aom));
  for (int i = 0; i < packets->nb; i++)
    differs += !dav1d[i].decoded || !aom[i].decoded ||
               strcmp(dav1d[i].hash, aom[i].hash);
  report(!differs, "%d of %d frames differ between libdav1d and libaom",
         differs, packets->nb);
}

static void test_frame_qp(const Encoder *encoder, int layers) {
  AVCodecContext *ctx = new_encoder(encoder);
  Packets packets = {0};
  int requests[MAX_PACKETS];
  int max = encoder->max_quantizer, nb = 40, ret = 0;
  char what[64];

  /* The key frames that are due after the interval are exact as well. */
  ctx->gop_size = 17;
  set_option(ctx, "frame_qp", 1);
  if (layers > 1)
    set_option(ctx, "temporal_layers", layers);
  if (encoder->features & LIVE_CONFIG)
    set_rate(ctx, 500000);
  CHECK(avcodec_open2(ctx, NULL, NULL));

  for (int i = 0; i < nb && ret >= 0; i++) {
    /* extremes, large steps, single steps, and frames without a request */
    const int steps[] = {max / 2, max, 0, max, 1, max / 3, -1, max - 1};
    if (i % 16 < 8)
      requests[i] = steps[i % 8];
    else
      requests[i] = i % 5 == 0 ? -1 : i * 7 % (max + 1);
    ret = send_picture(ctx, i, requests[i], i == 13 || i == 19, &packets);
  }
  if (ret >= 0)
    ret = drain(ctx, &packets);
  snprintf(what, sizeof(what), "frame_qp, %d layer(s)", layers);
  if (ret < 0 || packets.nb != nb)
    report(0, "%s: %d packets, %s", what, packets.nb, av_err2str(ret));
  else
    check_quantizers(encoder, ctx, &packets, requests, what);
  if (layers > 1 && packets.nb == nb)
    check_layers(ctx->codec_id, &packets, layers, " with frame_qp");
  if (ctx->codec_id == AV_CODEC_ID_AV1)
    compare_av1_decoders(&packets);
  if (packets.nb && has_alpha(ctx)) {
    Packets alpha = alpha_packets(&packets);
    check_quantizers(encoder, ctx, &alpha, requests, "frame_qp, alpha plane");
    free_packets(&alpha);
  }
  free_packets(&packets);
  avcodec_free_context(&ctx);

  /* An impossible request is an error, not a different quantizer. */
  ctx = new_encoder(encoder);
  set_option(ctx, "frame_qp", 1);
  if (encoder->features & LIVE_CONFIG)
    set_rate(ctx, 500000);
  CHECK(avcodec_open2(ctx, NULL, NULL));
  av_log_set_level(AV_LOG_QUIET);
  ret = send_picture(ctx, 0, max + 1, 0, &packets);
  av_log_set_level(AV_LOG_INFO);
  report(ret == AVERROR(EINVAL), "frame_qp: a request for %d is refused",
         max + 1);
  free_packets(&packets);
  avcodec_free_context(&ctx);
}

static double measure(const Packets *packets, int from, int to, int fps) {
  int64_t bytes = 0;

  for (int i = from; i < to; i++)
    bytes += packets->list[i]->size;
  return bytes * 8.0 * fps / (to - from) / 1000;
}

static void test_live_config(const Encoder *encoder, int layers) {
  /* kbit/s, frames/s */
  static const int phases[][2] = {
      {800, 30}, {200, 30}, {600, 30}, {600, 15}, {200, 30}};
  const int nb_phases = sizeof(phases) / sizeof(*phases), nb = 48;
  AVCodecContext *ctx = new_encoder(encoder);
  Packets packets = {0};
  int ret = 0, keys = 0, ok = 1;
  int64_t pts = 0;

  if (encoder->features & LIVE_CONFIG)
    set_option(ctx, "live_config", 1);
  if (layers > 1)
    set_option(ctx, "temporal_layers", layers);
  set_rate(ctx, phases[0][0] * 1000);
  CHECK(avcodec_open2(ctx, NULL, NULL));

  for (int i = 0; i < nb * nb_phases && ret >= 0; i++) {
    const int *phase = phases[i / nb];
    set_rate(ctx, phase[0] * 1000);
    if (encoder->features & LIVE_CONFIG)
      ctx->framerate = (AVRational){phase[1], 1};
    ret = send_picture_at(ctx, i, pts, -1, 0, &packets);
    pts += av_rescale_q(1, av_inv_q(ctx->framerate), ctx->time_base);
  }
  if (ret >= 0)
    ret = drain(ctx, &packets);
  if (ret < 0 || packets.nb != nb * nb_phases) {
    report(0, "live rate, %d layer(s): %d packets, %s", layers, packets.nb,
           av_err2str(ret));
  } else {
    for (int i = 0; i < packets.nb; i++)
      keys += !!(packets.list[i]->flags & AV_PKT_FLAG_KEY);
    for (int i = 0; i < nb_phases; i++) {
      int fps = encoder->features & LIVE_CONFIG ? phases[i][1] : FPS;
      double rate = measure(&packets, i * nb + nb / 3, (i + 1) * nb, fps);
      if (rate < 0.6 * phases[i][0] || rate > 1.5 * phases[i][0])
        ok = 0;
      printf("     %d kbit/s at %d fps: got %.0f kbit/s\n", phases[i][0], fps,
             rate);
    }
    report(ok && keys == 1, "live rate, %d layer(s): %d key frame(s)", layers,
           keys);
  }
  free_packets(&packets);
  avcodec_free_context(&ctx);
}

/*
 * What LIVE_VBV does not cover, and nothing reports: a new rate below the peak,
 * and a new frame rate. If this fails, the README and the callers can change.
 */
static void test_vbv_limits(const Encoder *encoder) {
  static const struct {
    const char *what;
    int peak, rate, fps, got;
  } cases[] = {{"a peak above the rate", 2, 800, 30, 200},
               {"a new frame rate", 1, 200, 10, 67}};
  const int nb = 48;

  for (int c = 0; c < sizeof(cases) / sizeof(*cases); c++) {
    AVCodecContext *ctx = new_encoder(encoder);
    Packets packets = {0};
    double rate = 0;
    int64_t pts = 0;
    int ret = 0;

    for (int i = 0; i < 2 * nb && ret >= 0; i++) {
      set_rate(ctx, (i < nb ? 200 : cases[c].rate) * 1000);
      ctx->rc_max_rate *= cases[c].peak;
      ctx->rc_min_rate = 0;
      if (i == 0)
        CHECK(avcodec_open2(ctx, NULL, NULL));
      if (i == nb)
        ctx->framerate = (AVRational){cases[c].fps, 1};
      ret = send_picture_at(ctx, i, pts, -1, 0, &packets);
      pts += av_rescale_q(1, av_inv_q(ctx->framerate), ctx->time_base);
    }
    if (ret >= 0)
      ret = drain(ctx, &packets);
    if (ret >= 0 && packets.nb == 2 * nb)
      rate = measure(&packets, nb + nb / 3, 2 * nb, cases[c].fps);
    report(rate > 0.6 * cases[c].got && rate < 1.5 * cases[c].got,
           "%s is not taken live: %.0f kbit/s instead of %d", cases[c].what,
           rate, cases[c].rate);
    free_packets(&packets);
    avcodec_free_context(&ctx);
  }
}

static void test_encoder_flush(const Encoder *encoder, int layers) {
  AVCodecContext *ctx = new_encoder(encoder);
  static Picture pictures[MAX_PACKETS];
  Packets packets = {0};
  int ret = 0, keys = 0, ordered = 1, decoded = 0, ids = 1;
  const int rounds = 3, nb = 11;

  set_option(ctx, "encoder_flush", 1);
  if (layers > 1)
    set_option(ctx, "temporal_layers", layers);
  set_rate(ctx, 500000);
  CHECK(avcodec_open2(ctx, NULL, NULL));

  for (int round = 0; round < rounds && ret >= 0; round++) {
    for (int i = 0; i < nb && ret >= 0; i++)
      ret = send_picture(ctx, round * nb + i, -1, 0, &packets);
    if (ret >= 0)
      ret = drain(ctx, &packets);
    if (packets.nb != (round + 1) * nb)
      break;
    avcodec_flush_buffers(ctx);
  }
  for (int i = 0; i < packets.nb; i++) {
    ordered &= packets.list[i]->pts == i;
    keys += !!(packets.list[i]->flags & AV_PKT_FLAG_KEY);
    if (layers > 1)
      ids &= temporal_id(packets.list[i]) ==
             (layers == 2 ? i & 1 : (const int[]){0, 2, 1, 2}[i & 3]);
  }
  if (ret >= 0)
    ret = decode(ctx->codec_id, &packets, 3, pictures);
  for (int i = 0; i < packets.nb; i++)
    decoded += pictures[i].decoded;
  report(ret >= 0 && packets.nb == rounds * nb && decoded == packets.nb &&
             ordered && ids && (keys == 1 || strstr(encoder->label, "good")),
         "encoder_flush, %d layer(s): %d of %d packets, %d decoded, "
         "%d key frame(s)%s%s",
         layers, packets.nb, rounds * nb, decoded, keys, ret < 0 ? ", " : "",
         ret < 0 ? av_err2str(ret) : "");
  free_packets(&packets);
  avcodec_free_context(&ctx);
}

static void test_temporal_layers(const Encoder *encoder, int layers) {
  /* Forced key frames, some of them in the middle of the pattern, and at last
   * one that is due after the key frame interval. */
  static const int keys[] = {9, 14, 15, 24, 31, 31 + 11};
  AVCodecContext *ctx = new_encoder(encoder);
  Packets packets = {0};
  const int nb = 48;
  int ret = 0, index = 0, wrong_ids = 0;

  set_option(ctx, "temporal_layers", layers);
  set_rate(ctx, 500000);
  ctx->gop_size = 11;
  CHECK(avcodec_open2(ctx, NULL, NULL));

  for (int i = 0; i < nb && ret >= 0; i++) {
    int key = i == 0, id;

    for (int k = 0; k < sizeof(keys) / sizeof(*keys); k++)
      key |= keys[k] == i;
    ret = send_picture(ctx, i, -1, key && i && i != 31 + 11, &packets);
    if (ret < 0)
      break;
    if (packets.nb != i + 1) {
      report(0, "%d layers: frame %d is delayed", layers, i);
      break;
    }
    if (key)
      index = 0;
    id = layers == 2 ? index & 1 : (const int[]){0, 2, 1, 2}[index & 3];
    index++;
    if (temporal_id(packets.list[i]) != id || packets.list[i]->pts != i ||
        !!(packets.list[i]->flags & AV_PKT_FLAG_KEY) != key) {
      printf("     frame %d: layer %d instead of %d, pts %d, flags %d\n", i,
             temporal_id(packets.list[i]), id, (int)packets.list[i]->pts,
             packets.list[i]->flags);
      wrong_ids++;
    }
  }
  if (ret >= 0)
    ret = drain(ctx, &packets);
  if (ret < 0 || packets.nb != nb) {
    report(0, "%d layers: %d of %d packets, %s", layers, packets.nb, nb,
           av_err2str(ret));
  } else {
    report(!wrong_ids, "%d layers: %d packets with a wrong layer, pts or flag",
           layers, wrong_ids);
    check_layers(ctx->codec_id, &packets, layers, "");
    if (has_alpha(ctx)) {
      Packets alpha = alpha_packets(&packets);
      check_layers(ctx->codec_id, &alpha, layers, ", alpha plane");
      free_packets(&alpha);
    }
  }
  free_packets(&packets);
  avcodec_free_context(&ctx);
}

int main(int argc, char **argv) {
  int tested = 0;

  setvbuf(stdout, NULL, _IOLBF, 0);
  av_log_set_callback(log_callback);

  for (int i = 0; i < sizeof(encoders) / sizeof(*encoders); i++) {
    const Encoder *encoder = &encoders[i];
    int selected = argc < 2;

    for (int a = 1; a < argc; a++)
      selected |= !strcmp(argv[a], encoder->name);
    if (!selected)
      continue;
    current = encoder->label;
    tested++;

    for (int layers = 1;
         layers <= (encoder->features & TEMPORAL_LAYERS ? 3 : 1); layers++) {
      if (layers > 1)
        test_temporal_layers(encoder, layers);
      if (encoder->features & FRAME_QP)
        test_frame_qp(encoder, layers);
      if (encoder->features & (LIVE_CONFIG | LIVE_VBV))
        test_live_config(encoder, layers);
      if (encoder->features & LIVE_VBV && layers == 1)
        test_vbv_limits(encoder);
      if (encoder->features & ENCODER_FLUSH)
        test_encoder_flush(encoder, layers);
    }
  }

  if (!tested) {
    fprintf(stderr, "No such encoder\n");
    return 2;
  }
  printf("%d failure(s)\n", failures);
  return !!failures;
}
