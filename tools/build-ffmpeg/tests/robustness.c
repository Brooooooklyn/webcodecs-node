/*
 * Checks the changes of ../patches that are about broken input, odd timestamps,
 * decoders that start in the middle of a stream, reads past the end of a buffer
 * and a lack of threads. Without them, many of these tests hang, which ends
 * them after a minute, or abort.
 */

#define _GNU_SOURCE /* RTLD_NEXT */

#include <dlfcn.h>
#include <errno.h>
#include <limits.h>
#include <math.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <unistd.h>

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/adler32.h>
#include <libavutil/channel_layout.h>
#include <libavutil/hdr_dynamic_metadata.h>
#include <libavutil/intreadwrite.h>
#include <libavutil/lfg.h>
#include <libavutil/opt.h>
#include <zlib.h>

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

/* ---- Threads --------------------------------------------------------------
 */

typedef int CreateThread(pthread_t *, const pthread_attr_t *, void *(*)(void *),
                         void *);

#if defined(__linux__) && !defined(__GLIBC__)
/* A static program with musl has no other pthread_create(), but this one */
CreateThread __pthread_create;
#endif

static atomic_int threads_left = INT_MAX; /* that can still be started */
static atomic_int threads_running;

typedef struct Start {
  void *(*run)(void *);
  void *argument;
} Start;

static void *run_thread(void *argument) {
  Start start = *(Start *)argument;
  void *result;

  free(argument);
  result = start.run(start.argument);
  atomic_fetch_sub(&threads_running, 1);
  return result;
}

/* Stands in for the one of the system, and fails as if there were a limit */
int pthread_create(pthread_t *thread, const pthread_attr_t *attributes,
                   void *(*run)(void *), void *argument) {
#if defined(__linux__) && !defined(__GLIBC__)
  CreateThread *create = __pthread_create;
#else
  CreateThread *create = (CreateThread *)dlsym(RTLD_NEXT, "pthread_create");
#endif
  Start *start;
  int error;

  if (threads_left != INT_MAX && atomic_fetch_sub(&threads_left, 1) <= 0)
    return EAGAIN;
  start = malloc(sizeof(*start));
  if (!start)
    return EAGAIN;
  *start = (Start){run, argument};
  atomic_fetch_add(&threads_running, 1);
  error = create(thread, attributes, run_thread, start);
  if (error) {
    atomic_fetch_sub(&threads_running, 1);
    free(start);
  }
  return error;
}

/* ---- Memory ---------------------------------------------------------------
 */

#define BEHIND 64

static atomic_int behind = -1; /* the value of the bytes after each new block */

/* Stands in for the allocators of the system. What depends on the bytes behind
 * a block was read past its end. */
static void *allocate(size_t alignment, size_t size) {
  int value = behind;
  uint8_t *block;

  if (size > SIZE_MAX / 2)
    return NULL;
  block = aligned_alloc(alignment, FFALIGN(size + BEHIND, alignment));
  if (block && value >= 0)
    memset(block + size, value, BEHIND);
  return block;
}

void *malloc(size_t size) { return allocate(16, size); }

int posix_memalign(void **block, size_t alignment, size_t size) {
  *block = allocate(alignment, size);
  return *block ? 0 : ENOMEM;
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

/* Writes bits over the last one of a parameter set, which says that it has no
 * extension. */
static void extend(AVPacket **pkt, int type, const char *bits) {
  const uint8_t start[] = {0, 0, 0, 1, type << 1, 1};
  const uint8_t *data = (*pkt)->data;
  int size = (*pkt)->size, from, to, end;
  uint8_t *set;
  AVPacket *changed;

  for (from = 0; memcmp(data + from, start, 6); from++)
    ENSURE(from + 6 < size);
  for (to = from + 4; data[to] || data[to + 1] || data[to + 2] > 1; to++)
    ENSURE(to + 3 < size);
  set = av_mallocz(to - from + 8);
  ENSURE(set);
  memcpy(set, data + from, to - from);
  end = (to - from) * 8 - 1;
  while (!(set[end >> 3] >> (7 - (end & 7)) & 1))
    end--;
  end--; /* The one before the stop bit */
  ENSURE(!(set[end >> 3] >> (7 - (end & 7)) & 1));
  set[end >> 3] &= 0xff00 >> (end & 7);
  for (const char *bit = bits; *bit; bit++, end++)
    set[end >> 3] |= (*bit - '0') << (7 - (end & 7));
  end = (end + 7) >> 3;

  changed = av_packet_alloc();
  ENSURE(changed && av_new_packet(changed, from + end + size - to) >= 0);
  memcpy(changed->data, data, from);
  memcpy(changed->data + from, set, end);
  memcpy(changed->data + from + end, data + to, size - to);
  av_free(set);
  av_packet_free(pkt);
  *pkt = changed;
}

static AVCodecContext *new_hevc_encoder(int width, int height) {
  AVCodecContext *ctx = new_picture_encoder("libx265", 0);

  ctx->width = width;
  ctx->height = height;
  av_opt_set(ctx->priv_data, "preset", "ultrafast", 0);
  av_opt_set(ctx->priv_data, "tune", "zerolatency", 0);
  av_opt_set(ctx->priv_data, "x265-params", "log-level=none:qp=20", 0);
  ENSURE(avcodec_open2(ctx, NULL, NULL) >= 0);
  return ctx;
}

/* Decodes a video whose PPS has pps_curr_pic_ref_enabled_flag, and whose SPS
 * allows that or not. Returns the number of pictures. */
static int decode_current_picture(int in_sps) {
  /* The extension is there, only its SCC part, the flag, nothing else of that
   * part, stop bit */
  static const char pps[] = "1"
                            "00010000"
                            "100"
                            "1";
  static const char sps[] = "1"
                            "00010000"
                            "10000"
                            "1";
  AVCodecContext *enc = new_hevc_encoder(64, 64);
  AVCodecContext *dec =
      avcodec_alloc_context3(avcodec_find_decoder(AV_CODEC_ID_HEVC));
  AVFrame *frame = av_frame_alloc();
  int pictures = 0;

  dec->thread_count = 2;
  dec->thread_type = FF_THREAD_FRAME;
  ENSURE(frame && avcodec_open2(dec, NULL, NULL) >= 0);

  for (int i = 0; i < 4; i++) {
    AVFrame *picture = new_picture(enc, i);
    AVPacket *pkt = encode_one(enc, picture);

    ENSURE(pkt);
    if (!i) {
      extend(&pkt, 34, pps);
      if (in_sps)
        extend(&pkt, 33, sps);
    }
    while (avcodec_send_packet(dec, pkt) == AVERROR(EAGAIN))
      pictures += avcodec_receive_frame(dec, frame) >= 0;
    av_packet_free(&pkt);
    av_frame_free(&picture);
  }
  avcodec_send_packet(dec, NULL);
  for (int ret = 0; ret != AVERROR_EOF; pictures += ret >= 0)
    ret = avcodec_receive_frame(dec, frame);
  avcodec_free_context(&dec);
  av_frame_free(&frame);
  avcodec_free_context(&enc);
  return pictures;
}

static void test_hevc_current_picture(void) {
  current = "hevc";
  /* A block that refers to its own picture waits for ever with frame threads */
  decode_current_picture(1);
  report(1, "a picture that refers to itself does not wait for itself");
  report(decode_current_picture(0) == 4,
         "a PPS extension is ignored that the profile does not have");
}

/* The largest difference between a sample before and after coding */
static int coding_error(int width, int height) {
  AVCodecContext *enc = new_hevc_encoder(width, height);
  AVCodecContext *dec =
      avcodec_alloc_context3(avcodec_find_decoder(AV_CODEC_ID_HEVC));
  AVFrame *frame = av_frame_alloc();
  int largest = 0;

  dec->flags = AV_CODEC_FLAG_LOW_DELAY;
  dec->thread_count = 1;
  ENSURE(frame && avcodec_open2(dec, NULL, NULL) >= 0);
  for (int i = 0; i < 40; i++) {
    AVFrame *picture = new_picture(enc, i);
    AVPacket *pkt;

    /* Moves to all sides, so that blocks refer to every border */
    for (int y = 0; y < height; y++)
      for (int x = 0; x < width; x++)
        picture->data[0][y * picture->linesize[0] + x] =
            128 + 60 * sin((x + 12 * sin(i / 3.0)) / 4) +
            40 * cos((y + 12 * cos(i / 3.0)) / 5);
    for (int plane = 1; plane < 3; plane++)
      memset(picture->data[plane], 128,
             (height + 1) / 2 * picture->linesize[plane]);
    pkt = encode_one(enc, picture);
    ENSURE(pkt && avcodec_send_packet(dec, pkt) >= 0);
    ENSURE(avcodec_receive_frame(dec, frame) >= 0);
    for (int y = 0; y < height; y++)
      for (int x = 0; x < width; x++)
        largest =
            FFMAX(largest, abs(frame->data[0][y * frame->linesize[0] + x] -
                               picture->data[0][y * picture->linesize[0] + x]));
    av_packet_free(&pkt);
    av_frame_free(&picture);
  }
  av_frame_free(&frame);
  avcodec_free_context(&dec);
  avcodec_free_context(&enc);
  return largest;
}

/* The encoder refers to other samples than the decoder when it does not extend
 * all borders of its pictures */
static void test_hevc_narrow(void) {
  static const int sizes[][2] = {{16, 16}, {32, 32}, {32, 128}, {40, 128}};

  current = "libx265";
  for (int i = 0; i < FF_ARRAY_ELEMS(sizes); i++) {
    int width = sizes[i][0], height = sizes[i][1];
    int error = coding_error(width, height);
    char what[128];

    snprintf(what, sizeof(what), "%dx%d pictures: samples are off by up to %d",
             width, height, error);
    report(error < 32, what);
  }
}

/* x265 waited for ever for a thread that did not start, while avcodec_open2()
 * held a lock that other encoders need */
static void test_x265_threads(void) {
  /* All kinds of threads that it has: 2 workers, 2 for the lookahead and 2 for
   * frames, and only those for frames */
  static const struct {
    const char *params;
    int threads;
  } cases[] = {
      {"log-level=none:pools=4:lookahead-threads=2:frame-threads=2", 6},
      {"log-level=none:pools=none:frame-threads=2", 2}};

  current = "libx265";
  for (int i = 0; i < FF_ARRAY_ELEMS(cases); i++) {
    int limit, remaining = 0, encodes = 0;
    char what[128];

    for (limit = 0; !encodes && limit < 100; limit++) {
      AVCodecContext *enc = new_picture_encoder("libx265", 0);
      int before = threads_running, ret;

      enc->width = 640;
      enc->height = 360;
      av_opt_set(enc->priv_data, "preset", "ultrafast", 0);
      av_opt_set(enc->priv_data, "tune", "zerolatency", 0);
      av_opt_set(enc->priv_data, "x265-params", cases[i].params, 0);
      threads_left = limit;
      ret = avcodec_open2(enc, NULL, NULL);
      threads_left = INT_MAX;
      if (ret >= 0) {
        AVFrame *picture = new_picture(enc, 0);
        AVPacket *pkt = av_packet_alloc();

        ENSURE(pkt && avcodec_send_frame(enc, picture) >= 0);
        avcodec_send_frame(enc, NULL);
        encodes = avcodec_receive_packet(enc, pkt) >= 0;
        av_packet_free(&pkt);
        av_frame_free(&picture);
      }
      avcodec_free_context(&enc);
      remaining += threads_running - before;
    }
    limit--;
    snprintf(what, sizeof(what),
             "needs %d threads, and does not open with less", limit);
    report(encodes && limit == cases[i].threads, what);
    report(!remaining, "stops the threads that it could start");
  }
}

#define PASS_FILES 3

/* What x265 writes in a first pass, each under another name until the end */
static const char *const pass_files[PASS_FILES] = {"stats", "stats.cutree",
                                                   "analysis"};

static int count_files(const char *suffix, const char *content) {
  int count = 0;

  for (int i = 0; i < PASS_FILES; i++) {
    char name[64], start[16] = {0};
    FILE *file;

    snprintf(name, sizeof(name), "%s%s", pass_files[i], suffix);
    file = fopen(name, "rb");
    if (!file)
      continue;
    ENSURE(fread(start, 1, sizeof(start) - 1, file) || feof(file));
    fclose(file);
    count += !content || !strcmp(start, content);
  }
  return count;
}

static int open_first_pass(const char *more_params) {
  AVCodecContext *enc = new_picture_encoder("libx265", 0);
  char params[256];
  int ret;

  snprintf(params, sizeof(params),
           "log-level=none:pools=none:frame-threads=1:pass=1:stats=stats:"
           "cutree=1:analysis-save=analysis:analysis-save-reuse-level=2%s",
           more_params);
  av_opt_set(enc->priv_data, "preset", "ultrafast", 0);
  av_opt_set(enc->priv_data, "x265-params", params, 0);
  ret = avcodec_open2(enc, NULL, NULL);
  avcodec_free_context(&enc);
  return ret >= 0;
}

/* An encoder that did not open put its empty files in the place of those of an
 * earlier encode */
static void test_x265_files(void) {
  char directory[] = "/tmp/robustness-XXXXXX";

  current = "libx265";
  ENSURE(mkdtemp(directory) && !chdir(directory));
  for (int i = 0; i < PASS_FILES; i++) {
    FILE *file = fopen(pass_files[i], "wb");

    ENSURE(file && fputs("earlier", file) >= 0 && !fclose(file));
  }
  /* This is an error after it has opened its own files */
  ENSURE(!open_first_pass(":lambda-file=missing"));
  report(count_files("", "earlier") == PASS_FILES,
         "keeps the files of an earlier encode when it does not open");
  report(!count_files(".temp", NULL), "removes its temporary files");
  ENSURE(open_first_pass(""));
  report(count_files("", NULL) == PASS_FILES && !count_files("", "earlier"),
         "replaces the files of an earlier encode");
  for (int i = 0; i < PASS_FILES; i++)
    remove(pass_files[i]);
  ENSURE(!chdir("/"));
  rmdir(directory);
}

typedef enum Message {
  HDR10_PLUS_PADDED,
  HDR10_PLUS_TOO_LONG,
  HDR10_PLUS_CUT,
  CAPTIONS_CUT,
  MESSAGES
} Message;

static const char *const message_names[MESSAGES] = {
    "HDR10+ metadata with zeros after it",
    "HDR10+ metadata that is too long",
    "HDR10+ metadata that is cut off",
    "captions that are cut off",
};

/* User data as defined by ITU-T T.35. Returns its size. */
static int write_message(uint8_t data[1024], Message message) {
  static const uint8_t captions[] = {0xb5, 0,   0x31, 'G', 'A',
                                     '9',  '4', 3,    0xff};
  /* Version 1 with one window */
  static const uint8_t hdr10_plus[] = {0xb5, 0, 0x3c, 0, 1, 4, 1, 0x40, 0};

  memset(data, 0, 1024);
  if (message == CAPTIONS_CUT) {
    memcpy(data, captions, sizeof(captions));
    return sizeof(captions);
  }
  memcpy(data, hdr10_plus, sizeof(hdr10_plus));
  data[1023] = message == HDR10_PLUS_TOO_LONG;
  return message == HDR10_PLUS_CUT ? sizeof(hdr10_plus) : 1024;
}

static void insert(AVPacket **pkt, int at, const uint8_t *data, int size) {
  AVPacket *changed = av_packet_alloc();

  ENSURE(changed && av_new_packet(changed, (*pkt)->size + size) >= 0);
  memcpy(changed->data, (*pkt)->data, at);
  memcpy(changed->data + at, data, size);
  memcpy(changed->data + at + size, (*pkt)->data + at, (*pkt)->size - at);
  av_packet_free(pkt);
  *pkt = changed;
}

/* Puts an SEI message before the first slice */
static void insert_sei(AVPacket **pkt, const uint8_t *message, int size) {
  uint8_t sei[2048] = {0, 0, 0, 1, 39 << 1, 1, 4}, *out = sei + 7;
  int at, zeros = 0, left = size;

  for (at = 0; memcmp((*pkt)->data + at, "\0\0\1", 3) ||
               (*pkt)->data[at + 3] >> 1 >= 32;
       at++)
    ENSURE(at + 4 < (*pkt)->size);
  for (; left >= 255; left -= 255)
    *out++ = 255;
  *out++ = left;
  for (int i = 0; i < size; i++) {
    if (zeros == 2 && message[i] <= 3) {
      *out++ = 3;
      zeros = 0;
    }
    *out++ = message[i];
    zeros = message[i] ? 0 : zeros + 1;
  }
  *out++ = 0x80;
  insert(pkt, at, sei, out - sei);
}

/* Puts a metadata OBU before the first frame */
static void insert_obu(AVPacket **pkt, const uint8_t *message, int size) {
  /* The type 4, for T.35, comes before the message, and a stop bit after it */
  uint8_t obu[2048] = {5 << 3 | 2, (size + 2) | 0x80, (size + 2) >> 7, 4};
  int at = 0;

  memcpy(obu + 4, message, size);
  obu[4 + size] = 0x80;
  for (;;) {
    int header = (*pkt)->data[at], type = header >> 3 & 15;
    int next = at + 1 + (header >> 2 & 1), length = 0, shift = 0;

    if (type == 3 || type == 6)
      break;
    ENSURE(header & 2);
    do {
      ENSURE(next < (*pkt)->size);
      length |= ((*pkt)->data[next] & 0x7f) << shift;
      shift += 7;
    } while ((*pkt)->data[next++] & 0x80);
    at = next + length;
    ENSURE(at < (*pkt)->size);
  }
  insert(pkt, at, obu, 5 + size);
}

typedef struct Decoded {
  int pictures;
  int with_metadata;
  unsigned checksum; /* of the metadata */
} Decoded;

/* Decodes 3 pictures, each with a message that becomes metadata of a type */
static Decoded decode_message(const char *encoder, const char *decoder,
                              const uint8_t *message, int size,
                              enum AVFrameSideDataType type) {
  int av1 = !!strcmp(encoder, "libx265");
  AVCodecContext *enc =
      av1 ? new_picture_encoder(encoder, 0) : new_hevc_encoder(64, 64);
  AVCodecContext *dec =
      avcodec_alloc_context3(avcodec_find_decoder_by_name(decoder));
  AVFrame *frame = av_frame_alloc();
  Decoded decoded = {0};

  if (av1) {
    av_opt_set(enc->priv_data, "usage", "realtime", 0);
    av_opt_set(enc->priv_data, "cpu-used", "8", 0);
    ENSURE(avcodec_open2(enc, NULL, NULL) >= 0);
  }
  ENSURE(frame && avcodec_open2(dec, NULL, NULL) >= 0);
  for (int i = 0; i <= 3; i++) {
    AVFrame *picture = new_picture(enc, i);
    AVPacket *pkt = i < 3 ? encode_one(enc, picture) : NULL;

    ENSURE(pkt || i == 3);
    if (pkt)
      (av1 ? insert_obu : insert_sei)(&pkt, message, size);
    avcodec_send_packet(dec, pkt);
    while (avcodec_receive_frame(dec, frame) >= 0) {
      const AVFrameSideData *metadata = av_frame_get_side_data(frame, type);

      decoded.pictures++;
      if (metadata) {
        decoded.with_metadata++;
        decoded.checksum =
            av_adler32_update(decoded.checksum, metadata->data, metadata->size);
      }
    }
    av_packet_free(&pkt);
    av_frame_free(&picture);
  }
  av_frame_free(&frame);
  avcodec_free_context(&dec);
  avcodec_free_context(&enc);
  return decoded;
}

/* A picture was lost with the metadata next to it */
static void test_broken_metadata(void) {
  static const char *const codecs[][2] = {{"libx265", "hevc"},
                                          {"libaom-av1", "libdav1d"},
                                          {"libaom-av1", "libaom-av1"}};

  for (int i = 0; i < FF_ARRAY_ELEMS(codecs); i++) {
    current = codecs[i][1];
    for (int message = 0; message < MESSAGES; message++) {
      uint8_t data[1024];
      int size = write_message(data, message);
      Decoded decoded = decode_message(codecs[i][0], codecs[i][1], data, size,
                                       AV_FRAME_DATA_DYNAMIC_HDR_PLUS);
      char what[128];

      snprintf(what, sizeof(what), "%d of 3 pictures, %d with metadata: %s",
               decoded.pictures, decoded.with_metadata, message_names[message]);
      report(decoded.pictures == 3 &&
                 decoded.with_metadata ==
                     (message == HDR10_PLUS_PADDED ? 3 : 0),
             what);
    }
  }
}

/* The AV1 decoders return the message in a buffer without padding */
static void test_metadata_end(void) {
  /* Film grain that ends in the middle of the points of its curve */
  static const uint8_t film_grain[] = {0xb5, 0x58, 0x90, 1, 0x80, 0x7f, 0x88,
                                       0,    4,    1,    0, 0x10, 0x27, 0x0c};
  static const char *const decoders[] = {"libdav1d", "libaom-av1"};

  for (int i = 0; i < FF_ARRAY_ELEMS(decoders); i++) {
    Decoded decoded[2];

    current = decoders[i];
    for (int run = 0; run < 2; run++) {
      behind = run ? 0xff : 0;
      decoded[run] =
          decode_message("libaom-av1", decoders[i], film_grain,
                         sizeof(film_grain), AV_FRAME_DATA_FILM_GRAIN_PARAMS);
      behind = -1;
      ENSURE(decoded[run].with_metadata == 3);
    }
    report(decoded[0].checksum == decoded[1].checksum,
           "metadata that is cut off does not go on with other memory");
  }
}

static unsigned encode_alpha(const char *name, int width, int height) {
  AVCodecContext *enc = new_picture_encoder(name, 0);
  AVFrame *picture;
  AVPacket *pkt;
  const uint8_t *alpha;
  unsigned checksum;
  size_t size;

  enc->width = width;
  enc->height = height;
  enc->pix_fmt = AV_PIX_FMT_YUVA420P;
  av_opt_set(enc->priv_data, "deadline", "realtime", 0);
  av_opt_set(enc->priv_data, "auto-alt-ref", "0", 0);
  av_opt_set(enc->priv_data, "lag-in-frames", "0", 0);
  ENSURE(avcodec_open2(enc, NULL, NULL) >= 0);
  picture = new_picture(enc, 0);
  memset(picture->data[3], 200, height * picture->linesize[3]);
  pkt = encode_one(enc, picture);
  ENSURE(pkt);
  alpha =
      av_packet_get_side_data(pkt, AV_PKT_DATA_MATROSKA_BLOCKADDITIONAL, &size);
  ENSURE(alpha);
  checksum = av_adler32_update(0, alpha, size);
  av_packet_free(&pkt);
  av_frame_free(&picture);
  avcodec_free_context(&enc);
  return checksum;
}

/* The encoder of the alpha gets planes for the chroma that FFmpeg makes */
static void test_vpx_alpha(void) {
  static const char *const encoders[] = {"libvpx", "libvpx-vp9"};

  for (int i = 0; i < FF_ARRAY_ELEMS(encoders); i++) {
    unsigned checksums[2];

    current = encoders[i];
    for (int run = 0; run < 2; run++) {
      behind = run ? 0xff : 0;
      checksums[run] = encode_alpha(encoders[i], 129, 1);
      behind = -1;
    }
    report(checksums[0] == checksums[1],
           "the alpha of a picture with one row does not depend on what is "
           "behind it");
  }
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

typedef struct Contents {
  int streams;
  int packets;
  int with_metadata;  /* packets with HDR10+ metadata */
  int with_additions; /* packets with a BlockAdditional */
} Contents;

/* Returns NULL if FFmpeg refuses the file. The size of a pipe is not known. */
static AVFormatContext *open_input(const char *format, Input *input,
                                   int is_pipe) {
  AVFormatContext *ctx = avformat_alloc_context();
  AVIOContext *pb =
      avio_alloc_context(av_malloc(32768), 32768, 0, input, read_input, NULL,
                         is_pipe ? NULL : seek_input);

  ENSURE(ctx && pb);
  ctx->pb = pb;
  if (avformat_open_input(&ctx, NULL, av_find_input_format(format), NULL) < 0) {
    av_free(pb->buffer);
    avio_context_free(&pb);
  }
  return ctx;
}

static void close_input(AVFormatContext *ctx) {
  AVIOContext *pb = ctx->pb;

  avformat_close_input(&ctx);
  av_free(pb->buffer);
  avio_context_free(&pb);
}

/* Reads a file to its end. Frees the data. */
static Contents demux_input(const char *format, uint8_t *data, int size,
                            int is_pipe) {
  Input input = {data, size, 0};
  AVFormatContext *ctx = open_input(format, &input, is_pipe);
  AVPacket *pkt = av_packet_alloc();
  Contents contents = {0};

  ENSURE(pkt);
  if (ctx) {
    contents.streams = ctx->nb_streams;
    while (av_read_frame(ctx, pkt) >= 0) {
      contents.packets++;
      contents.with_metadata +=
          !!av_packet_get_side_data(pkt, AV_PKT_DATA_DYNAMIC_HDR10_PLUS, NULL);
      contents.with_additions += !!av_packet_get_side_data(
          pkt, AV_PKT_DATA_MATROSKA_BLOCKADDITIONAL, NULL);
      av_packet_unref(pkt);
    }
    close_input(ctx);
  }
  av_packet_free(&pkt);
  av_free(data);
  return contents;
}

static Contents demux(const char *format, uint8_t *data, int size) {
  return demux_input(format, data, size, 0);
}

typedef struct Boxes {
  AVIOContext *pb;
  int64_t start[16];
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
  int samples;      /* in each trun box, with a composition offset that falls */
  int bare_samples; /* in each trun box, which says nothing else of them */
  int is_pipe;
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
  /* Each of them has one byte */
  write_words(&boxes, 3, 0x20010, 1, 1);
  close_box(&boxes);
  for (int i = 0; i < file.truns; i++) {
    open_box(&boxes, "trun");
    if (file.samples)
      write_words(&boxes, 4, 0x01000a00, 1, 1, -1 - i);
    else
      write_words(&boxes, 2, 0, file.bare_samples);
    close_box(&boxes);
  }
  close_box(&boxes);
  close_box(&boxes);
  write_box(&boxes, "mdat", 0, 1 + file.truns * file.samples);

  size = avio_close_dyn_buf(boxes.pb, &data);
  return demux_input("mov", data, size, file.is_pipe).streams;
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

  before = peak_memory();
  alarm(TIMEOUT);
  demux_fragments((Fragments){
      .tracks = 1, .truns = 100, .bare_samples = 1000000, .is_pipe = 1});
  report(peak_memory() - before < 500,
         "samples that a pipe need not have do not take 4 GB");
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
  report(!demux("mov", data, size).streams,
         "a file with only images has no streams");
  report(peak_memory() - before < 500,
         "the number of images in it does not take 2 GB");

  report(demux_fragments((Fragments){.image = 1, .tracks = 1, .truns = 1}) == 1,
         "an image next to a movie is not read");
}

/* ---- WebM -----------------------------------------------------------------
 */

static AVFormatContext *new_webm_muxer(enum AVPixelFormat format, int live) {
  AVFormatContext *mux;
  AVDictionary *options = NULL;
  AVStream *st;

  ENSURE(avformat_alloc_output_context2(&mux, NULL, "webm", NULL) >= 0);
  ENSURE(avio_open_dyn_buf(&mux->pb) >= 0);
  st = avformat_new_stream(mux, NULL);
  ENSURE(st);
  st->codecpar->codec_type = AVMEDIA_TYPE_VIDEO;
  st->codecpar->codec_id = AV_CODEC_ID_VP9;
  st->codecpar->format = format;
  st->codecpar->width = st->codecpar->height = 64;
  av_dict_set_int(&options, "live", live, 0);
  ENSURE(avformat_write_header(mux, &options) >= 0);
  av_dict_free(&options);
  return mux;
}

/* The header of a live file has to say at once that there are BlockAdditions */
static void test_live_alpha(void) {
  static const uint8_t max_id[] = {0x55, 0xee, 0x81, 1};
  AVFormatContext *mux = new_webm_muxer(AV_PIX_FMT_YUVA420P, 1);
  uint8_t *data;
  int size, found = 0;

  current = "webm";
  size = avio_close_dyn_buf(mux->pb, &data);
  for (int i = 0; i + (int)sizeof(max_id) <= size; i++)
    found += !memcmp(data + i, max_id, sizeof(max_id));
  report(found == 1, "a live file announces the BlockAdditions of its alpha");
  av_free(data);
  avformat_free_context(mux);
}

/* The demuxer dropped the block, and all behind it in the cluster */
static void test_block_addition(void) {
  /* The start of HDR10+ metadata, up to the number of windows */
  static const uint8_t start[] = {0xb5, 0, 0x3c, 0, 1, 4, 1, 0x40};
  static const uint8_t frame[] = {0x86, 0, 0, 0}; /* that is shown */
  uint8_t message[1024];

  current = "webm";
  for (int broken = 0; broken < 2; broken++) {
    AVFormatContext *mux = new_webm_muxer(AV_PIX_FMT_YUV420P, 0);
    Contents contents;
    uint8_t *data;
    int size, found = 0;
    char what[128];

    for (int i = 0; i < 4; i++) {
      AVPacket *pkt = copy_packet(frame, sizeof(frame));
      size_t metadata_size;
      AVDynamicHDRPlus *metadata = av_dynamic_hdr_plus_alloc(&metadata_size);

      /* What follows the 6 bytes that identify it, without the other zeros */
      write_message(message, HDR10_PLUS_PADDED);
      ENSURE(av_dynamic_hdr_plus_from_t35(metadata, message + 6, 32) >= 0);
      ENSURE(av_packet_add_side_data(pkt, AV_PKT_DATA_DYNAMIC_HDR10_PLUS,
                                     (uint8_t *)metadata, metadata_size) >= 0);
      pkt->pts = pkt->dts = i * 33;
      pkt->flags = i ? 0 : AV_PKT_FLAG_KEY;
      ENSURE(av_write_frame(mux, pkt) >= 0);
      av_packet_free(&pkt);
    }
    ENSURE(av_write_trailer(mux) >= 0);
    size = avio_close_dyn_buf(mux->pb, &data);
    avformat_free_context(mux);
    /* There cannot be 0 windows */
    for (int i = 0; i + (int)sizeof(start) <= size; i++)
      if (!memcmp(data + i, start, sizeof(start)) && found++ == 1 && broken)
        data[i + 7] = 0;
    ENSURE(found == 4);

    contents = demux("webm", data, size);
    snprintf(what, sizeof(what), "%d of 4 blocks, %d with metadata: %s",
             contents.packets, contents.with_metadata,
             broken ? "one HDR10+ message is broken" : "all are right");
    report(contents.packets == 4 && contents.with_metadata == 4 - broken, what);
  }
}

/* ---- Matroska -------------------------------------------------------------
 */

#define CLUSTER 0x1f43b675
#define CUES 0x1c53bb6b
#define TAGS 0x1254c367
#define SIMPLE_BLOCK 0xa3
#define KEY_FRAME 0x80
#define FIXED_LACES 4

static void write_id(Boxes *file, unsigned id) {
  for (int shift = 24; shift >= 0; shift -= 8)
    if (id >> shift)
      avio_w8(file->pb, id >> shift & 0xff);
}

/* The length of an element is unknown until it is closed */
static void open_element(Boxes *file, unsigned id) {
  write_id(file, id);
  file->start[file->depth++] = avio_tell(file->pb);
  avio_wb64(file->pb, (1LL << 57) - 1);
}

static void close_element(Boxes *file) {
  int64_t start = file->start[--file->depth];
  int64_t end = avio_tell(file->pb);

  avio_seek(file->pb, start, SEEK_SET);
  avio_wb64(file->pb, 1LL << 56 | (end - start - 8));
  avio_seek(file->pb, end, SEEK_SET);
}

static void write_element(Boxes *file, unsigned id, const void *data,
                          int size) {
  open_element(file, id);
  avio_write(file->pb, data, size);
  close_element(file);
}

static void write_number(Boxes *file, unsigned id, unsigned value) {
  open_element(file, id);
  avio_wb32(file->pb, value);
  close_element(file);
}

static void write_zeros(Boxes *file, int size) {
  static const uint8_t zeros[4096];

  for (; size > 0; size -= sizeof(zeros))
    avio_write(file->pb, zeros, FFMIN(size, sizeof(zeros)));
}

/* With zeros as its data */
static void write_block(Boxes *file, unsigned id, int time, int flags,
                        int size) {
  open_element(file, id);
  avio_w8(file->pb, 0x81); /* the number of the track */
  avio_wb16(file->pb, time);
  avio_w8(file->pb, flags);
  write_zeros(file, size);
  close_element(file);
}

/* A cluster with a key frame of 5 bytes */
static void write_cluster(Boxes *file, int time) {
  open_element(file, CLUSTER);
  write_number(file, 0xe7, time);
  write_block(file, SIMPLE_BLOCK, 0, KEY_FRAME, 5);
  close_element(file);
}

typedef struct Track {
  const char *codec;
  const uint8_t *description;
  int description_size;
  int stripped; /* bytes that all frames start with and do not have */
  int mappings; /* of BlockAdditions, all empty */
} Track;

/* Writes the header, in a segment whose length is not known */
static Boxes start_matroska(Track track) {
  Boxes file = {0};

  ENSURE(avio_open_dyn_buf(&file.pb) >= 0);
  open_element(&file, 0x1a45dfa3);
  write_element(&file, 0x4282, "matroska", 8);
  close_element(&file);
  open_element(&file, 0x18538067);
  open_element(&file, 0x1654ae6b);
  open_element(&file, 0xae);
  write_number(&file, 0xd7, 1);
  write_number(&file, 0x83, track.codec[0] == 'V' ? 1 : 2);
  write_element(&file, 0x86, track.codec, strlen(track.codec));
  if (track.description)
    write_element(&file, 0x63a2, track.description, track.description_size);
  if (track.stripped) {
    open_element(&file, 0x6d80);
    open_element(&file, 0x6240);
    open_element(&file, 0x5034);
    write_number(&file, 0x4254, 3);
    open_element(&file, 0x4255);
    write_zeros(&file, track.stripped);
    for (int i = 0; i < 4; i++)
      close_element(&file);
  }
  for (int i = 0; i < track.mappings; i++)
    write_element(&file, 0x41e4, "", 0);
  close_element(&file);
  close_element(&file);
  return file;
}

/* A position as the SeekHead and the cues have it */
static int64_t segment_position(const Boxes *file) {
  return avio_tell(file->pb) - file->start[0] - 8;
}

/* Names an element at a position that is not known yet. Returns where to write
 * it. */
static int64_t write_seek_head(Boxes *file, unsigned id) {
  int64_t at;

  open_element(file, 0x114d9b74);
  open_element(file, 0x4dbb);
  write_number(file, 0x53ab, id);
  write_number(file, 0x53ac, 0);
  at = avio_tell(file->pb) - 4;
  close_element(file);
  close_element(file);
  return at;
}

static void name_next_element(Boxes *file, int64_t seek_head) {
  int64_t position = segment_position(file), end = avio_tell(file->pb);

  avio_seek(file->pb, seek_head, SEEK_SET);
  avio_wb32(file->pb, position);
  avio_seek(file->pb, end, SEEK_SET);
}

static Contents demux_matroska(Boxes *file) {
  uint8_t *data;
  int size = avio_close_dyn_buf(file->pb, &data);

  return demux("matroska", data, size);
}

/* Tags in each other, up to ten that differ in the last one. Each has a
 * language and TagDefault, which wrote all that is in it twice. */
static void write_tags(Boxes *file, int levels) {
  open_element(file, TAGS);
  open_element(file, 0x7373);
  for (int i = 1; i < levels + 10; i++) {
    uint8_t name = 'a' + i;

    open_element(file, 0x67c8);
    write_element(file, 0x45a3, &name, 1);
    write_element(file, 0x447a, "eng", 3);
    write_number(file, 0x4484, 1);
    write_element(file, 0x4487, "value", 5);
    if (i >= levels)
      close_element(file);
  }
  for (int i = 0; i < levels + 1; i++)
    close_element(file);
}

/* A file with tags at its start and, named by the SeekHead, at its end */
static int demux_tags(int levels_at_start, int levels_at_end) {
  Boxes file = start_matroska((Track){"V_VP8"});
  int64_t seek_head = write_seek_head(&file, TAGS);

  write_tags(&file, levels_at_start);
  for (int i = 0; i < 3; i++)
    write_cluster(&file, i * 1000);
  name_next_element(&file, seek_head);
  write_tags(&file, levels_at_end);
  return demux_matroska(&file).packets;
}

/* Tags and chapters could take hours, and nobody asks for them */
static void test_tags(void) {
  /* An atom with an ID and a start */
  uint8_t chapter[] = {0xb6, 0x8d, 0x73, 0xc4, 0x84, 0, 0, 0,
                       0,    0x91, 0x84, 0,    0,    0, 0};
  Boxes file;

  current = "matroska";
  report(demux_tags(1, 1) == 3, "all packets of a file with tags");
  alarm(TIMEOUT);
  report(demux_tags(12, 1) == 3, "tags in tags do not take hours");
  alarm(TIMEOUT);
  report(demux_tags(1, 12) == 3, "nor do those that the SeekHead names");

  alarm(TIMEOUT);
  file = start_matroska((Track){"V_VP8"});
  open_element(&file, 0x1043a770);
  open_element(&file, 0x45b9);
  for (int i = 400000; i > 0; i--) {
    AV_WB32(chapter + 5, i);
    AV_WB32(chapter + 11, 400000 - i);
    avio_write(file.pb, chapter, sizeof(chapter));
  }
  close_element(&file);
  close_element(&file);
  write_cluster(&file, 0);
  report(demux_matroska(&file).packets == 1,
         "chapters with IDs that fall do not take minutes");
}

/* Blocks with laces of a size, and additions to them */
static Contents demux_laces(Track track, int blocks, int laces, int lace_size,
                            int additions, int addition_size) {
  Boxes file = start_matroska(track);

  open_element(&file, CLUSTER);
  write_number(&file, 0xe7, 0);
  for (int block = 0; block < blocks; block++) {
    /* It starts with the number of laces, less one */
    uint8_t start[] = {0x81, 0, 0, FIXED_LACES, laces - 1};

    open_element(&file, 0xa0);
    open_element(&file, 0xa1);
    avio_write(file.pb, start, sizeof(start));
    write_zeros(&file, laces * lace_size);
    close_element(&file);
    open_element(&file, 0x75a1);
    for (int i = 0; i < additions; i++) {
      open_element(&file, 0xa6);
      open_element(&file, 0xa5);
      write_zeros(&file, addition_size);
      close_element(&file);
      close_element(&file);
    }
    close_element(&file);
    close_element(&file);
  }
  close_element(&file);
  return demux_matroska(&file);
}

/* All packets of a block are allocated before the first one is returned */
static void test_laces(void) {
  /* 50000 rows of 100 bytes, which become packets of one byte */
  uint8_t cook[78] = {[27] = 100, [40] = 0xc3, 0x50, 0, 100, 0, 1};
  /* One row of 65535 bytes, so that each lace completes a group */
  uint8_t cook_row[78] = {[27] = 1, [40] = 0, 1, 0xff, 0xff, 0, 1};
  Contents contents;
  long before;

  current = "matroska";
  contents = demux_laces((Track){"A_PCM/INT/LIT"}, 2, 8, 100, 1, 16);
  report(contents.packets == 16 && contents.with_additions == 16,
         "each lace has the additions of its block");
  contents = demux_laces((Track){"V_VP8"}, 1, 1, 5, 1000, 100000);
  report(contents.packets == 1 && contents.with_additions == 1,
         "a block without laces can have any additions");

  before = peak_memory();
  demux_laces((Track){"A_PCM/INT/LIT", .stripped = 9000000}, 1, 256, 1, 0, 0);
  report(peak_memory() - before < 500,
         "256 laces with 9 MB of stripped data do not take 2 GB");
  before = peak_memory();
  demux_laces((Track){"A_PCM/INT/LIT"}, 1, 256, 1, 1, 9000000);
  report(peak_memory() - before < 500,
         "256 laces with an addition of 9 MB do not take 2 GB");
  before = peak_memory();
  demux_laces((Track){"A_REAL/COOK", cook, sizeof(cook)}, 250, 200, 100, 0, 0);
  report(peak_memory() - before < 500,
         "5 MB of RealAudio do not become 5 million packets at once");
  contents = demux_laces((Track){"A_REAL/COOK", cook_row, sizeof(cook_row)}, 1,
                         76, 65535, 0, 0);
  report(contents.packets == 65535, "nor do they when each lace has a group");

  contents = demux_laces((Track){"A_PCM/INT/LIT"}, 1, 256, 1, 10000, 1);
  report(contents.packets < 10, "not every lace gets 10000 additions");
  alarm(TIMEOUT);
  /* The parser drops empty packets, so that one call reads all blocks */
  contents = demux_laces((Track){"V_VP8"}, 1000000, 256, 0, 1, 1);
  report(!contents.packets, "empty laces do not become packets");

  alarm(TIMEOUT);
  contents =
      demux_laces((Track){"V_VP8", .mappings = 400000}, 1, 1, 5, 100000, 1);
  report(contents.packets == 1 && contents.with_additions == 1,
         "additions are not looked for in any number of mappings");
}

/* What is longer than the rest of the file */
static void test_lengths(void) {
  /* A cluster of an unknown length with a time, and a block of 16 MB */
  static const uint8_t cluster[] = {0x1f, 0x43, 0xb6, 0x75, 0xff, 0xe7, 0x81,
                                    0,    0xa3, 0x11, 0,    0,    0};
  int64_t ends[9]; /* of each packet */
  int header, size, wrong = 0;
  Boxes file = start_matroska((Track){"V_VP8"});
  uint8_t *data;

  current = "matroska";
  header = avio_tell(file.pb);
  for (int i = 0; i < FF_ARRAY_ELEMS(ends); i++) {
    if (i % 3 == 0) {
      open_element(&file, CLUSTER);
      write_number(&file, 0xe7, i * 1000);
    }
    if (i % 3 == 1) {
      open_element(&file, 0xa0);
      write_block(&file, 0xa1, i, 0, 30);
      open_element(&file, 0x75a1);
      open_element(&file, 0xa6);
      write_element(&file, 0xa5, "addition", 8);
      close_element(&file);
      close_element(&file);
      close_element(&file);
    } else {
      write_block(&file, SIMPLE_BLOCK, i, KEY_FRAME, 30);
    }
    ends[i] = avio_tell(file.pb);
    /* The length of the second cluster stays unknown */
    if (i == 5)
      file.depth--;
    else if (i % 3 == 2)
      close_element(&file);
  }
  size = avio_close_dyn_buf(file.pb, &data);
  for (int is_pipe = 0; is_pipe < 2; is_pipe++)
    for (int part = header + 12; part <= size; part++) {
      int packets = 0;

      while (packets < FF_ARRAY_ELEMS(ends) && ends[packets] <= part)
        packets++;
      wrong += demux_input("matroska", av_memdup(data, part), part, is_pipe)
                   .packets != packets;
    }
  av_free(data);
  report(!wrong, "a file that is cut off has all packets before that");

  alarm(TIMEOUT);
  file = start_matroska((Track){"V_VP8"});
  for (int i = 0; i < 500000; i++)
    avio_write(file.pb, cluster, sizeof(cluster));
  demux_matroska(&file);
  report(1, "blocks that are longer than the file do not take minutes");
}

/* After an error, the demuxer goes back to the last element that was right */
static void test_errors(void) {
  /* An unknown element with a cluster in it */
  static const uint8_t hidden[] = {0x42, 0x01, 0x88, 0x1f, 0x43, 0xb6,
                                   0x75, 0xff, 0xe7, 0x81, 0};
  static const uint8_t wrong[4];
  const int attachments = 12000;
  Boxes file = start_matroska((Track){"V_VP8"});
  long before;

  current = "matroska";
  for (int i = 0; i < 3; i++) {
    open_element(&file, CLUSTER);
    write_number(&file, 0xe7, i * 1000);
    write_block(&file, SIMPLE_BLOCK, 0, KEY_FRAME, 5);
    if (i == 1)
      avio_write(file.pb, wrong, sizeof(wrong));
    write_block(&file, SIMPLE_BLOCK, 1, 0, 5);
    close_element(&file);
  }
  report(demux_matroska(&file).packets == 5,
         "an error only costs the rest of its cluster");

  alarm(TIMEOUT);
  file = start_matroska((Track){"V_VP8"});
  for (int i = 0; i < 600000; i++)
    avio_write(file.pb, hidden, sizeof(hidden));
  avio_write(file.pb, wrong, sizeof(wrong));
  write_cluster(&file, 0);
  report(demux_matroska(&file).packets == 1,
         "one error behind many elements does not take minutes");

  /* The contents of each attachment are all that follow */
  alarm(TIMEOUT);
  before = peak_memory();
  file = start_matroska((Track){"V_VP8"});
  avio_write(file.pb, wrong, sizeof(wrong));
  for (int left = attachments * 20; left > 0; left -= 20) {
    write_id(&file, 0x1941a469);
    avio_wb32(file.pb, 1 << 28 | (left - 8));
    write_id(&file, 0x61a7);
    avio_wb32(file.pb, 1 << 28 | (left - 14));
    write_id(&file, 0x465c);
    avio_wb32(file.pb, 1 << 28 | (left - 20));
  }
  write_cluster(&file, 0);
  report(demux_matroska(&file).packets == 1 && peak_memory() - before < 500,
         "attachments in attachments do not take gigabytes");
}

/* Elements of a few bytes that take a hundred each, or are read many times */
static void test_costs(void) {
  /* An unknown element with the start of the tracks in it */
  static const uint8_t hidden[] = {0x42, 0x01, 0x85, 0x16,
                                   0x54, 0xae, 0x6b, 0xff};
  static const uint8_t encoding[] = {0x62, 0x40, 0x80};
  static const uint8_t attachment[] = {0x61, 0xa7, 0x80};
  int64_t positions[50];
  uint8_t description[20000], *zeros;
  uLongf description_size = sizeof(description);
  long before = peak_memory();
  int packets = 0;
  Boxes file = start_matroska((Track){"V_VP8"});
  Contents contents;

  current = "matroska";
  /* Each start of the tracks is followed by the same list, and by an error */
  write_id(&file, 0x1654ae6b);
  avio_w8(file.pb, 0xff);
  for (int i = 0; i < 900; i++)
    avio_write(file.pb, hidden, sizeof(hidden));
  avio_wb16(file.pb, 0xaeff);
  avio_wb24(file.pb, 0x6d80ff);
  for (int i = 0; i < 33000; i++)
    avio_write(file.pb, encoding, sizeof(encoding));
  avio_w8(file.pb, 0);
  write_cluster(&file, 0);
  report(demux_matroska(&file).packets == 1 && peak_memory() - before < 500,
         "one error behind a list of 100 KB does not take 2 GB");

  /* The SeekHead has many names for the attachments at the end */
  before = peak_memory();
  file = start_matroska((Track){"V_VP8"});
  open_element(&file, 0x114d9b74);
  for (int i = 0; i < FF_ARRAY_ELEMS(positions); i++) {
    open_element(&file, 0x4dbb);
    write_number(&file, 0x53ab, 0x4200 + i);
    write_number(&file, 0x53ac, 0);
    positions[i] = avio_tell(file.pb) - 4;
    close_element(&file);
  }
  close_element(&file);
  write_cluster(&file, 0);
  for (int i = 0; i < FF_ARRAY_ELEMS(positions); i++)
    name_next_element(&file, positions[i]);
  open_element(&file, 0x1941a469);
  open_element(&file, 0x61a7);
  write_element(&file, 0x466e, "name", 4);
  write_element(&file, 0x4660, "image/png", 9);
  write_element(&file, 0x465c, "image", 5);
  close_element(&file);
  for (int i = 0; i < 700000; i++)
    avio_write(file.pb, attachment, sizeof(attachment));
  close_element(&file);
  contents = demux_matroska(&file);
  report(contents.streams == 2 && peak_memory() - before < 500,
         "attachments with 50 names in the SeekHead are read once");

  /* Compressed descriptions of 9 MB */
  before = peak_memory();
  zeros = av_mallocz(9000000);
  ENSURE(zeros &&
         compress(description, &description_size, zeros, 9000000) == Z_OK);
  av_free(zeros);
  file = start_matroska((Track){"V_VP8"});
  open_element(&file, 0x1654ae6b);
  for (int i = 2; i < 102; i++) {
    open_element(&file, 0xae);
    write_number(&file, 0xd7, i);
    write_number(&file, 0x83, 1);
    write_element(&file, 0x86, "V_VP8", 5);
    write_element(&file, 0x63a2, description, description_size);
    open_element(&file, 0x6d80);
    open_element(&file, 0x6240);
    write_number(&file, 0x5032, 2);
    open_element(&file, 0x5034);
    write_number(&file, 0x4254, 0);
    for (int j = 0; j < 4; j++)
      close_element(&file);
  }
  close_element(&file);
  write_cluster(&file, 0);
  contents = demux_matroska(&file);
  report(contents.streams == 101 && contents.packets == 1 &&
             peak_memory() - before < 500,
         "1 MB of compressed descriptions does not take 2 GB");

  /* The demuxer does not know the size of a pipe */
  for (int is_pipe = 0; is_pipe < 2; is_pipe++) {
    uint8_t *data;
    int size;

    file = start_matroska((Track){"V_VP8"});
    open_element(&file, CLUSTER);
    write_number(&file, 0xe7, 0);
    write_block(&file, SIMPLE_BLOCK, 0, KEY_FRAME, 50000000);
    write_block(&file, SIMPLE_BLOCK, 1, 0, 5);
    close_element(&file);
    size = avio_close_dyn_buf(file.pb, &data);
    packets += demux_input("matroska", data, size, is_pipe).packets;
  }
  report(packets == 4, "the first frame of a file or pipe can have 50 MB");
}

static void write_cue(Boxes *file, int time, int64_t position) {
  /* A time, and the track and position */
  uint8_t cue[] = {0xbb, 0x91, 0xb3, 0x84, 0,    0, 0, 0, 0xb7, 0x89,
                   0xf7, 0x81, 1,    0xf1, 0x84, 0, 0, 0, 0};

  AV_WB32(cue + 4, time);
  AV_WB32(cue + 15, position);
  avio_write(file->pb, cue, sizeof(cue));
}

static void test_cues(void) {
  /* There are two for the fourth cluster, and the last one is right */
  static const int order[] = {5, 9, 2, 0, 7, -3, 1, 8, 3, 6, 4};
  int64_t positions[10], seek_head;
  int right = 0;
  Boxes file = start_matroska((Track){"A_PCM/INT/LIT"});
  Input input = {0};
  AVFormatContext *ctx;
  AVPacket *pkt = av_packet_alloc();

  current = "matroska";
  seek_head = write_seek_head(&file, CUES);
  for (int i = 0; i < FF_ARRAY_ELEMS(positions); i++) {
    positions[i] = segment_position(&file);
    write_cluster(&file, i * 1000);
  }
  name_next_element(&file, seek_head);
  open_element(&file, CUES);
  for (int i = 0; i < FF_ARRAY_ELEMS(order); i++)
    write_cue(&file, abs(order[i]) * 1000,
              positions[order[i] < 0 ? 8 : order[i]]);
  close_element(&file);
  input.size = avio_close_dyn_buf(file.pb, &input.data);
  ctx = open_input("matroska", &input, 0);
  ENSURE(ctx && pkt);
  for (int i = 0; i < FF_ARRAY_ELEMS(positions); i++)
    if (av_seek_frame(ctx, 0, i * 1000 + 500, AVSEEK_FLAG_BACKWARD) >= 0 &&
        av_read_frame(ctx, pkt) >= 0) {
      right += pkt->pts == i * 1000;
      av_packet_unref(pkt);
    }
  close_input(ctx);
  av_free(input.data);
  av_packet_free(&pkt);
  report(right == FF_ARRAY_ELEMS(positions),
         "seeks to the right key frames when the cues are not in order");

  alarm(TIMEOUT);
  file = start_matroska((Track){"V_VP8"});
  open_element(&file, CUES);
  for (int i = 500000; i > 0; i--)
    write_cue(&file, i, 0);
  close_element(&file);
  write_cluster(&file, 0);
  report(demux_matroska(&file).packets == 1,
         "cues from the end to the start do not take minutes");
}

int main(void) {
  void (*const tests[])(void) = {
      test_hevc_current_picture,
      test_hevc_narrow,
      test_broken_metadata,
      test_metadata_end,
      test_vpx_alpha,
      test_jxl_truncated,
      test_jxl_exif,
      test_opus_prediction,
      test_muxer_gaps,
      test_images,
      test_fragment_index,
      test_live_alpha,
      test_block_addition,
      test_tags,
      test_laces,
      test_lengths,
      test_errors,
      test_costs,
      test_cues,
      test_x265_files,
      /* The last one, because it can leave a lock behind when it fails */
      test_x265_threads,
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
