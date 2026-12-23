/*
 * Checks the changes of ../patches/ffmpeg that are about broken input, odd
 * timestamps and decoders that start in the middle of a stream. Without them,
 * most of these tests hang, which ends them after a minute, or abort.
 */

#include <math.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <unistd.h>

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/channel_layout.h>
#include <libavutil/intreadwrite.h>
#include <libavutil/lfg.h>
#include <libavutil/opt.h>

#define TIMEOUT 60

#define ENSURE(expr)                                                           \
  do {                                                                         \
    if (!(expr)) {                                                             \
      fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #expr);               \
      exit(1);                                                                 \
    }                                                                          \
  } while (0)

static int failures;
static const char *current;

static void report(int ok, const char *what) {
  printf("%s %s: %s\n", ok ? "ok  " : "FAIL", current, what);
  failures += !ok;
}

static void timed_out(int signal) {
  static const char message[] = "FAIL: the last test does not end\n";
  ENSURE(write(STDOUT_FILENO, message, sizeof(message) - 1) > 0);
  _exit(1);
}

/* ---- Codecs ---------------------------------------------------------------
 */

static AVCodecContext *new_picture_encoder(const char *name, int flags) {
  AVCodecContext *ctx =
      avcodec_alloc_context3(avcodec_find_encoder_by_name(name));

  ENSURE(ctx);
  ctx->width = 64;
  ctx->height = 64;
  ctx->time_base = (AVRational){1, 30};
  ctx->pix_fmt =
      !strncmp(name, "libjxl", 6) ? AV_PIX_FMT_RGB24 : AV_PIX_FMT_YUV420P;
  ctx->flags = flags;
  return ctx;
}

static AVFrame *new_picture(const AVCodecContext *ctx, int64_t pts) {
  AVFrame *frame = av_frame_alloc();

  ENSURE(frame);
  frame->format = ctx->pix_fmt;
  frame->width = ctx->width;
  frame->height = ctx->height;
  frame->pts = pts;
  ENSURE(av_frame_get_buffer(frame, 0) >= 0);
  for (int plane = 0; plane < 3 && frame->data[plane]; plane++) {
    int rows = plane ? (frame->height + 1) / 2 : frame->height;

    for (int i = 0; i < rows * frame->linesize[plane]; i++)
      frame->data[plane][i] = i * (plane + 3) + pts * 7;
  }
  return frame;
}

static AVPacket *encode_one(AVCodecContext *ctx, AVFrame *frame) {
  AVPacket *pkt = av_packet_alloc();

  ENSURE(pkt && avcodec_send_frame(ctx, frame) >= 0);
  if (avcodec_receive_packet(ctx, pkt) < 0)
    av_packet_free(&pkt);
  return pkt;
}

static AVPacket *copy_packet(const uint8_t *data, int size) {
  AVPacket *pkt = av_packet_alloc();

  ENSURE(pkt && av_new_packet(pkt, size) >= 0);
  memcpy(pkt->data, data, size);
  return pkt;
}

/* Sets pps_curr_pic_ref_enabled_flag, and what it needs, in a PPS that has no
 * extension. Returns the new size. */
static int allow_current_picture(uint8_t *nal, int size) {
  /* pps_extension_present_flag, only pps_scc_extension_flag of the 8 others,
   * the flag, no colour transform, no palette, stop bit */
  static const char bits[] = "1"
                             "00010000"
                             "100"
                             "1";
  int end = size * 8 - 1;

  while (!(nal[end >> 3] >> (7 - (end & 7)) & 1))
    end--;
  end--; /* pps_extension_present_flag was the last one */
  ENSURE(!(nal[end >> 3] >> (7 - (end & 7)) & 1));
  memset(nal + size, 0, 3);
  nal[end >> 3] &= 0xff00 >> (end & 7);
  for (const char *bit = bits; *bit; bit++, end++)
    nal[end >> 3] |= (*bit - '0') << (7 - (end & 7));
  return (end + 7) >> 3;
}

/* A block that refers to its own picture waits for itself with frame threads */
static void test_hevc_current_picture(void) {
  static const uint8_t pps_start[] = {0, 0, 0, 1, 34 << 1, 1};
  AVCodecContext *enc = new_picture_encoder("libx265", 0);
  AVCodecContext *dec =
      avcodec_alloc_context3(avcodec_find_decoder(AV_CODEC_ID_HEVC));
  AVFrame *frame = av_frame_alloc();
  uint8_t *pps = NULL;

  current = "hevc";
  av_opt_set(enc->priv_data, "preset", "ultrafast", 0);
  av_opt_set(enc->priv_data, "tune", "zerolatency", 0);
  av_opt_set(enc->priv_data, "x265-params", "log-level=none", 0);
  ENSURE(avcodec_open2(enc, NULL, NULL) >= 0);
  dec->thread_count = 2;
  dec->thread_type = FF_THREAD_FRAME;
  ENSURE(frame && avcodec_open2(dec, NULL, NULL) >= 0);

  for (int i = 0; i < 4; i++) {
    AVFrame *picture = new_picture(enc, i);
    AVPacket *pkt = encode_one(enc, picture);

    ENSURE(pkt);
    if (!i) {
      AVPacket *changed;
      int from, to, size;

      for (from = 0; memcmp(pkt->data + from, pps_start, 6); from++)
        ENSURE(from + 6 < pkt->size);
      for (to = from + 4;
           pkt->data[to] || pkt->data[to + 1] || pkt->data[to + 2] > 1; to++)
        ENSURE(to + 3 < pkt->size);
      pps = av_mallocz(to - from + 8);
      ENSURE(pps);
      memcpy(pps, pkt->data + from, to - from);
      size = allow_current_picture(pps, to - from);
      changed = av_packet_alloc();
      ENSURE(changed && av_new_packet(changed, pkt->size + size) >= 0);
      memcpy(changed->data, pkt->data, from);
      memcpy(changed->data + from, pps, size);
      memcpy(changed->data + from + size, pkt->data + to, pkt->size - to);
      av_shrink_packet(changed, pkt->size + size - (to - from));
      av_packet_free(&pkt);
      pkt = changed;
    }
    while (avcodec_send_packet(dec, pkt) == AVERROR(EAGAIN))
      avcodec_receive_frame(dec, frame);
    av_packet_free(&pkt);
    av_frame_free(&picture);
  }
  avcodec_send_packet(dec, NULL);
  while (avcodec_receive_frame(dec, frame) != AVERROR_EOF)
    ;
  avcodec_free_context(&dec);
  report(1, "a picture that refers to itself does not wait for itself");
  av_free(pps);
  av_frame_free(&frame);
  avcodec_free_context(&enc);
}

typedef struct Outcome {
  int frames;
  int errors;
} Outcome;

static Outcome decode_jxl(const uint8_t *data, int size) {
  AVCodecContext *dec =
      avcodec_alloc_context3(avcodec_find_decoder_by_name("libjxl"));
  AVPacket *pkt = copy_packet(data, size);
  AVFrame *frame = av_frame_alloc();
  Outcome outcome = {0};
  int ret;

  ENSURE(dec && frame && avcodec_open2(dec, NULL, NULL) >= 0);
  if (avcodec_send_packet(dec, pkt) < 0)
    outcome.errors++;
  avcodec_send_packet(dec, NULL);
  while ((ret = avcodec_receive_frame(dec, frame)) != AVERROR_EOF &&
         outcome.errors < 100) {
    outcome.frames += ret >= 0;
    outcome.errors += ret < 0;
  }
  av_frame_free(&frame);
  av_packet_free(&pkt);
  avcodec_free_context(&dec);
  return outcome;
}

#define JXL_PICTURES 3

/* An image, or an animation of JXL_PICTURES */
static uint8_t *encode_jxl(int pictures, int *size) {
  AVCodecContext *enc =
      new_picture_encoder(pictures > 1 ? "libjxl_anim" : "libjxl", 0);
  AVPacket *pkt = av_packet_alloc();
  uint8_t *data = NULL;

  *size = 0;
  ENSURE(pkt && avcodec_open2(enc, NULL, NULL) >= 0);
  for (int i = 0; i <= pictures; i++) {
    AVFrame *picture = i < pictures ? new_picture(enc, i) : NULL;

    ENSURE(avcodec_send_frame(enc, picture) >= 0);
    av_frame_free(&picture);
    while (avcodec_receive_packet(enc, pkt) >= 0) {
      data = av_realloc(data, *size + pkt->size + AV_INPUT_BUFFER_PADDING_SIZE);
      ENSURE(data);
      memcpy(data + *size, pkt->data, pkt->size);
      *size += pkt->size;
      av_packet_unref(pkt);
    }
  }
  memset(data + *size, 0, AV_INPUT_BUFFER_PADDING_SIZE);
  av_packet_free(&pkt);
  avcodec_free_context(&enc);
  return data;
}

static void test_jxl_truncated(void) {
  current = "libjxl";
  for (int pictures = 1; pictures <= JXL_PICTURES;
       pictures += JXL_PICTURES - 1) {
    int size, wrong = 0;
    uint8_t *data = encode_jxl(pictures, &size);
    Outcome outcome = decode_jxl(data, size);

    report(outcome.frames == pictures && !outcome.errors,
           pictures > 1 ? "decodes an animation" : "decodes an image");
    for (int part = 1; part < size; part += 1 + part / 16) {
      outcome = decode_jxl(data, part);
      wrong += outcome.frames >= pictures || outcome.errors != 1;
    }
    report(!wrong, "says once that it is truncated, at every length");

    /* The padding could be the start of a box */
    outcome = decode_jxl(data, size + 3);
    report(outcome.frames == pictures && !outcome.errors,
           "ignores what follows it");
    av_free(data);
  }
}

/* Whether an image with an Exif box of a size has Exif data when it is decoded
 */
static int decodes_exif(int exif_size) {
  static const uint8_t start[] = {0,    0,    0,    12,   'J', 'X', 'L', ' ',
                                  0x0d, 0x0a, 0x87, 0x0a, 0,   0,   0,   20,
                                  'f',  't',  'y',  'p',  'j', 'x', 'l', ' ',
                                  0,    0,    0,    0,    'j', 'x', 'l', ' '};
  /* The camera maker "abc" */
  static const uint8_t exif[] = {0, 0, 0,   0,   'I',  'I', '*', 0, 8, 0,
                                 0, 0, 1,   0,   0x0f, 1,   2,   0, 4, 0,
                                 0, 0, 'a', 'b', 'c',  0,   0,   0, 0, 0};
  AVCodecContext *dec =
      avcodec_alloc_context3(avcodec_find_decoder_by_name("libjxl"));
  AVFrame *frame = av_frame_alloc();
  AVPacket *pkt = av_packet_alloc();
  int image_size, found;
  uint8_t *image = encode_jxl(1, &image_size), *data;

  ENSURE(dec && frame && pkt && image[0] == 0xff && image[1] == 0x0a);
  ENSURE(av_new_packet(pkt, sizeof(start) + 8 + exif_size + 8 + image_size) >=
         0);
  memset(pkt->data, 0, pkt->size);
  memcpy(pkt->data, start, sizeof(start));
  data = pkt->data + sizeof(start);
  AV_WB32(data, 8 + exif_size);
  memcpy(data + 4, "Exif", 4);
  memcpy(data + 8, exif, sizeof(exif));
  data += 8 + exif_size;
  AV_WB32(data, 8 + image_size);
  memcpy(data + 4, "jxlc", 4);
  memcpy(data + 8, image, image_size);

  ENSURE(avcodec_open2(dec, NULL, NULL) >= 0);
  ENSURE(avcodec_send_packet(dec, pkt) >= 0);
  avcodec_send_packet(dec, NULL);
  ENSURE(avcodec_receive_frame(dec, frame) >= 0);
  found = !!av_frame_get_side_data(frame, AV_FRAME_DATA_EXIF);
  av_free(image);
  av_packet_free(&pkt);
  av_frame_free(&frame);
  avcodec_free_context(&dec);
  return found;
}

/* The box can be compressed, so that a file of 1 kB has one of 1 GB */
static void test_jxl_exif(void) {
  current = "libjxl";
  report(decodes_exif(1000) && decodes_exif(1000000), "reads the Exif data");
  report(!decodes_exif(20000000), "does not read any amount of Exif data");
}

#define OPUS_FRAME 960
#define OPUS_RESTART 13

/* A click at the start, and again where the decoder starts. After silence, the
 * prediction is furthest from what a new decoder assumes. */
static float opus_input(int sample) {
  return sample % (OPUS_FRAME * OPUS_RESTART) ? 0 : 1;
}

/* The largest sample of the first packets that a new decoder gets */
static float opus_restart_peak(int independent) {
  AVCodecContext *enc =
      avcodec_alloc_context3(avcodec_find_encoder_by_name("libopus"));
  AVCodecContext *dec =
      avcodec_alloc_context3(avcodec_find_decoder_by_name("opus"));
  AVFrame *frame = av_frame_alloc(), *output = av_frame_alloc();
  float peak = 0;

  ENSURE(enc && dec && frame && output);
  enc->sample_fmt = AV_SAMPLE_FMT_FLT;
  enc->sample_rate = dec->sample_rate = 48000;
  enc->bit_rate = 128000;
  av_channel_layout_default(&enc->ch_layout, 1);
  av_channel_layout_default(&dec->ch_layout, 1);
  ENSURE(avcodec_open2(enc, NULL, NULL) >= 0);
  ENSURE(avcodec_open2(dec, NULL, NULL) >= 0);

  frame->format = enc->sample_fmt;
  frame->sample_rate = enc->sample_rate;
  frame->nb_samples = OPUS_FRAME;
  av_channel_layout_default(&frame->ch_layout, 1);
  ENSURE(av_frame_get_buffer(frame, 0) >= 0);
  for (int i = 0; i < 2 * OPUS_RESTART; i++) {
    AVPacket *pkt;

    ENSURE(av_frame_make_writable(frame) >= 0);
    for (int s = 0; s < OPUS_FRAME; s++)
      ((float *)frame->data[0])[s] = opus_input(i * OPUS_FRAME + s);
    frame->pts = i * OPUS_FRAME;
    if (independent)
      ENSURE(av_opt_set_int(enc->priv_data, "prediction", i != OPUS_RESTART,
                            0) >= 0);
    pkt = encode_one(enc, frame);
    ENSURE(pkt);
    if (i >= OPUS_RESTART) {
      ENSURE(avcodec_send_packet(dec, pkt) >= 0);
      ENSURE(avcodec_receive_frame(dec, output) >= 0);
      for (int s = 0; s < output->nb_samples; s++)
        peak = fmaxf(peak, fabsf(((float *)output->data[0])[s]));
    }
    av_packet_free(&pkt);
  }
  av_frame_free(&output);
  av_frame_free(&frame);
  avcodec_free_context(&dec);
  avcodec_free_context(&enc);
  return peak;
}

static void test_opus_prediction(void) {
  float with, without;

  current = "libopus";
  with = opus_restart_peak(0);
  without = opus_restart_peak(1);
  report(with > 5 && without < 1,
         "a decoder that starts with a packet without prediction is not loud");
}

/* ---- MP4 ------------------------------------------------------------------
 */

static AVFormatContext *new_muxer(const char *options, int streams) {
  AVFormatContext *mux;
  AVDictionary *dict = NULL;

  ENSURE(avformat_alloc_output_context2(&mux, NULL, "mp4", NULL) >= 0);
  ENSURE(avio_open_dyn_buf(&mux->pb) >= 0);
  for (int i = 0; i < streams; i++) {
    AVStream *st = avformat_new_stream(mux, NULL);
    ENSURE(st);
    st->codecpar->codec_type = AVMEDIA_TYPE_VIDEO;
    st->codecpar->codec_id = AV_CODEC_ID_MPEG4;
    st->codecpar->width = st->codecpar->height = 64;
    st->time_base = (AVRational){1, i ? 90000 : 1000000};
  }
  ENSURE(av_dict_parse_string(&dict, options, "=", ":", 0) >= 0);
  ENSURE(avformat_write_header(mux, &dict) >= 0 && !av_dict_count(dict));
  av_dict_free(&dict);
  return mux;
}

static void free_muxer(AVFormatContext *mux) {
  uint8_t *data;

  avio_close_dyn_buf(mux->pb, &data);
  av_free(data);
  avformat_free_context(mux);
}

/* The muxer had assertions about the time between two samples */
static void test_muxer_gaps(void) {
  static const char *const layouts[] = {
      "movflags=negative_cts_offsets",
      "movflags=faststart+negative_cts_offsets",
      "movflags=frag_keyframe+default_base_moof+delay_moov+frag_discont",
      "movflags=frag_keyframe+default_base_moof+delay_moov+frag_discont:"
      "frag_duration=1000000",
      "movflags=frag_keyframe+empty_moov+negative_cts_offsets",
      "movflags=frag_every_frame+empty_moov:avoid_negative_ts=make_zero",
      "use_editlist=0:avoid_negative_ts=make_zero",
  };
  AVLFG random;

  current = "mov";
  av_lfg_init(&random, 1);
  for (int run = 0; run < 20000; run++) {
    int streams = 1 + av_lfg_get(&random) % 2;
    AVFormatContext *mux =
        new_muxer(layouts[run % FF_ARRAY_ELEMS(layouts)], streams);
    int64_t dts[2] = {0};

    for (int i = 0; i < 12; i++) {
      static const int64_t steps[] = {0,
                                      1,
                                      33333,
                                      INT_MAX / 2,
                                      INT_MAX - 1LL,
                                      INT_MAX,
                                      INT_MAX + 1LL,
                                      1LL << 40};
      AVPacket *pkt = copy_packet((const uint8_t *)"packet", 6);
      int stream = av_lfg_get(&random) % streams;

      pkt->stream_index = stream;
      dts[stream] +=
          av_lfg_get(&random) % 4 ? 33333 : steps[av_lfg_get(&random) % 8];
      if (!i && av_lfg_get(&random) % 2)
        dts[stream] = -dts[stream];
      pkt->dts = dts[stream];
      pkt->pts = pkt->dts +
                 (av_lfg_get(&random) % 4 ? 0 : steps[av_lfg_get(&random) % 7]);
      pkt->duration =
          av_lfg_get(&random) % 4 ? 33333 : steps[av_lfg_get(&random) % 7];
      pkt->flags = av_lfg_get(&random) % 2 ? AV_PKT_FLAG_KEY : 0;
      /* An error is fine */
      av_interleaved_write_frame(mux, pkt);
      av_packet_free(&pkt);
    }
    av_write_trailer(mux);
    free_muxer(mux);
  }
  report(1, "gaps of any length do not abort");

  /* The addon sets the start of a track with an empty packet */
  AVFormatContext *mux = new_muxer(layouts[2], 1);
  AVPacket *pkt = av_packet_alloc();
  ENSURE(pkt);
  pkt->pts = 0;
  pkt->dts = -(1LL << 41);
  report(av_write_frame(mux, pkt) >= 0, "a track can start long before zero");
  av_packet_free(&pkt);
  free_muxer(mux);
}

typedef struct Input {
  uint8_t *data;
  int64_t size;
  int64_t position;
} Input;

static int read_input(void *opaque, uint8_t *buffer, int size) {
  Input *input = opaque;

  size = FFMIN(size, input->size - input->position);
  if (size <= 0)
    return AVERROR_EOF;
  memcpy(buffer, input->data + input->position, size);
  input->position += size;
  return size;
}

static int64_t seek_input(void *opaque, int64_t offset, int whence) {
  Input *input = opaque;

  if (whence & AVSEEK_SIZE)
    return input->size;
  if ((whence & ~AVSEEK_FORCE) != SEEK_SET)
    return AVERROR(EINVAL);
  return input->position = offset;
}

/* Reads a file to its end. Frees the data. Returns the number of streams. */
static int demux(uint8_t *data, int size) {
  Input input = {data, size, 0};
  AVFormatContext *ctx = avformat_alloc_context();
  AVPacket *pkt = av_packet_alloc();
  int streams = 0;

  ENSURE(ctx && pkt);
  ctx->pb = avio_alloc_context(av_malloc(32768), 32768, 0, &input, read_input,
                               NULL, seek_input);
  ENSURE(ctx->pb);
  ctx->flags |= AVFMT_FLAG_CUSTOM_IO;
  AVIOContext *pb = ctx->pb;
  if (avformat_open_input(&ctx, NULL, av_find_input_format("mov"), NULL) >= 0) {
    streams = ctx->nb_streams;
    while (av_read_frame(ctx, pkt) >= 0)
      av_packet_unref(pkt);
    avformat_close_input(&ctx);
  }
  av_packet_free(&pkt);
  av_free(pb->buffer);
  avio_context_free(&pb);
  av_free(data);
  return streams;
}

typedef struct Boxes {
  AVIOContext *pb;
  int64_t start[8];
  int depth;
} Boxes;

static void open_box(Boxes *boxes, const char *type) {
  boxes->start[boxes->depth++] = avio_tell(boxes->pb);
  avio_wb32(boxes->pb, 0);
  avio_write(boxes->pb, (const uint8_t *)type, 4);
}

static void close_box(Boxes *boxes) {
  int64_t start = boxes->start[--boxes->depth];
  int64_t end = avio_tell(boxes->pb);

  avio_seek(boxes->pb, start, SEEK_SET);
  avio_wb32(boxes->pb, end - start);
  avio_seek(boxes->pb, end, SEEK_SET);
}

static void write_words(Boxes *boxes, int count, ...) {
  va_list args;

  va_start(args, count);
  while (count--)
    avio_wb32(boxes->pb, va_arg(args, unsigned));
  va_end(args);
}

static void write_box(Boxes *boxes, const char *type, int word, int count) {
  open_box(boxes, type);
  for (int i = 0; i < count; i++)
    avio_wb32(boxes->pb, i == count - 1 ? word : 0);
  close_box(boxes);
}

/* A picture with two rows of one tile, of which only the second has a size */
static void write_image(Boxes *boxes, unsigned items) {
  int64_t grid = avio_tell(boxes->pb) + 8;

  open_box(boxes, "free");
  write_words(boxes, 2, 0x100, 64 << 16 | 128);
  close_box(boxes);

  open_box(boxes, "meta");
  avio_wb32(boxes->pb, 0);
  open_box(boxes, "hdlr");
  write_words(boxes, 2, 0, 0);
  avio_write(boxes->pb, (const uint8_t *)"pict", 4);
  write_words(boxes, 4, 0, 0, 0, 0);
  close_box(boxes);
  open_box(boxes, "iloc");
  write_words(boxes, 2, 0, 0x44000003);
  for (int id = 1; id <= 3; id++) {
    avio_wb16(boxes->pb, id);
    write_words(boxes, 3, 1, (unsigned)grid, 8);
  }
  close_box(boxes);
  open_box(boxes, "iinf");
  write_words(boxes, 2, 1 << 24, items);
  for (int id = 1; id <= 3; id++) {
    open_box(boxes, "infe");
    write_words(boxes, 2, 2 << 24, id << 16);
    avio_write(boxes->pb, (const uint8_t *)(id == 1 ? "grid" : "av01"), 5);
    close_box(boxes);
  }
  close_box(boxes);
  open_box(boxes, "iref");
  avio_wb32(boxes->pb, 0);
  open_box(boxes, "dimg");
  write_words(boxes, 2, 1 << 16 | 2, 2 << 16 | 3);
  close_box(boxes);
  close_box(boxes);
  open_box(boxes, "iprp");
  open_box(boxes, "ipco");
  open_box(boxes, "ispe");
  write_words(boxes, 3, 0, 64, 64);
  close_box(boxes);
  close_box(boxes);
  open_box(boxes, "ipma");
  write_words(boxes, 3, 0, 1, 3 << 16 | 1 << 8 | 1);
  close_box(boxes);
  close_box(boxes);
  close_box(boxes);
}

typedef struct Fragments {
  int image;
  int tracks;
  unsigned second_id; /* of a track, 0 for 2 */
  int indexes;        /* sidx boxes, whose entries come between each other */
  int truns;
  int samples; /* in each trun box, with a composition offset that falls */
} Fragments;

/* Reads a file with a fragment that costs much to read */
static int demux_fragments(Fragments file) {
  Boxes boxes = {0};
  uint8_t *data;
  int size;

  ENSURE(avio_open_dyn_buf(&boxes.pb) >= 0);
  open_box(&boxes, "ftyp");
  avio_write(boxes.pb, (const uint8_t *)"isom\0\0\2\0isommp42", 16);
  close_box(&boxes);
  if (file.image)
    write_image(&boxes, 3);

  open_box(&boxes, "moov");
  for (int i = 0; i < file.tracks; i++) {
    open_box(&boxes, "trak");
    open_box(&boxes, "tkhd");
    write_words(&boxes, 5, 3, 0, 0,
                i == 1 && file.second_id ? file.second_id : i + 1u, 0);
    for (int word = 0; word < 16; word++)
      avio_wb32(boxes.pb, 0);
    close_box(&boxes);
    open_box(&boxes, "mdia");
    open_box(&boxes, "mdhd");
    write_words(&boxes, 6, 0, 0, 0, 1000, 0, 0);
    close_box(&boxes);
    open_box(&boxes, "hdlr");
    write_words(&boxes, 2, 0, 0);
    avio_write(boxes.pb, (const uint8_t *)"vide", 4);
    write_words(&boxes, 4, 0, 0, 0, 0);
    close_box(&boxes);
    open_box(&boxes, "minf");
    open_box(&boxes, "stbl");
    open_box(&boxes, "stsd");
    write_words(&boxes, 2, 0, 1);
    open_box(&boxes, "vp08");
    write_words(&boxes, 7, 0, 1, 0, 0, 0, 0, 64 << 16 | 64);
    write_words(&boxes, 4, 72 << 16, 72 << 16, 0, 1 << 16);
    write_words(&boxes, 7, 0, 0, 0, 0, 0, 0, 0);
    write_words(&boxes, 2, 24, 0xffff << 16);
    close_box(&boxes);
    close_box(&boxes);
    write_box(&boxes, "stts", 0, 2);
    write_box(&boxes, "stsc", 0, 2);
    write_box(&boxes, "stsz", 0, 3);
    write_box(&boxes, "stco", 0, 2);
    close_box(&boxes);
    close_box(&boxes);
    close_box(&boxes);
    close_box(&boxes);
  }
  open_box(&boxes, "mvex");
  open_box(&boxes, "trex");
  write_words(&boxes, 6, 0, 1, 1, 0, 0, 0);
  close_box(&boxes);
  close_box(&boxes);
  close_box(&boxes);

  for (int box = 0; box < file.indexes; box++) {
    open_box(&boxes, "sidx");
    write_words(&boxes, 6, 0, 1, 1000, 0, 0, 65535);
    for (int i = 0; i < 65535; i++)
      write_words(&boxes, 3, 1000 + box, 1, 0x90000000);
    close_box(&boxes);
  }

  open_box(&boxes, "moof");
  write_box(&boxes, "mfhd", 1, 2);
  open_box(&boxes, "traf");
  open_box(&boxes, "tfhd");
  write_words(&boxes, 2, 0x20000, 1);
  close_box(&boxes);
  for (int i = 0; i < file.truns; i++) {
    open_box(&boxes, "trun");
    if (file.samples)
      write_words(&boxes, 4, 0x01000a00, 1, 1, -1 - i);
    else
      write_words(&boxes, 2, 0, 0);
    close_box(&boxes);
  }
  close_box(&boxes);
  close_box(&boxes);
  write_box(&boxes, "mdat", 0, 1 + file.truns * file.samples);

  size = avio_close_dyn_buf(boxes.pb, &data);
  return demux(data, size);
}

static long peak_memory(void) {
  struct rusage usage;

  getrusage(RUSAGE_SELF, &usage);
#ifdef __APPLE__
  return usage.ru_maxrss >> 20;
#else
  return usage.ru_maxrss >> 10;
#endif
}

static void test_fragment_index(void) {
  long before = peak_memory();

  current = "mov";
  ENSURE(demux_fragments(
             (Fragments){.tracks = 1000, .indexes = 1, .truns = 1}) == 1000);
  report(peak_memory() - before < 500, "an index of 1 MB does not take 4 GB");

  alarm(TIMEOUT);
  ENSURE(demux_fragments((Fragments){
             .tracks = 2, .second_id = 1u << 31, .truns = 200}) == 2);
  report(1, "a negative track ID does not make every trun box slow");

  alarm(TIMEOUT);
  ENSURE(demux_fragments(
             (Fragments){.tracks = 1, .indexes = 1, .truns = 400000}) == 1);
  report(1, "a large index does not make every trun box slow");

  alarm(TIMEOUT);
  ENSURE(demux_fragments((Fragments){.tracks = 1, .indexes = 16, .truns = 1}) ==
         1);
  report(1, "indexes that are not in order do not take minutes");

  alarm(TIMEOUT);
  demux_fragments((Fragments){.tracks = 1, .truns = 600000, .samples = 1});
  report(1, "composition offsets that fall do not take minutes");
}

static void test_images(void) {
  long before = peak_memory();
  Boxes boxes = {0};
  uint8_t *data;
  int size;

  current = "mov";
  ENSURE(avio_open_dyn_buf(&boxes.pb) >= 0);
  write_image(&boxes, INT_MAX / 8);
  size = avio_close_dyn_buf(boxes.pb, &data);
  report(!demux(data, size), "a file with only images has no streams");
  report(peak_memory() - before < 500,
         "the number of images in it does not take 2 GB");

  report(demux_fragments((Fragments){.image = 1, .tracks = 1, .truns = 1}) == 1,
         "an image next to a movie is not read");
}

int main(void) {
  void (*const tests[])(void) = {
      test_hevc_current_picture, test_jxl_truncated, test_jxl_exif,
      test_opus_prediction,      test_muxer_gaps,    test_images,
      test_fragment_index,
  };

  setvbuf(stdout, NULL, _IOLBF, 0);
  av_log_set_level(AV_LOG_QUIET);
  signal(SIGALRM, timed_out);
  for (int i = 0; i < FF_ARRAY_ELEMS(tests); i++) {
    alarm(TIMEOUT);
    tests[i]();
  }
  printf("%d failure(s)\n", failures);
  return !!failures;
}
