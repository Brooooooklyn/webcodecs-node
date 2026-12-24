// The memory of pictures, see src/codec/picture_buffer.rs.

#include <libavcodec/avcodec.h>
#include <libavutil/buffer.h>
#include <libavutil/error.h>
#include <libavutil/frame.h>
#include <libavutil/imgutils.h>
#include <libavutil/mem.h>
#include <stdint.h>

#ifdef __GLIBC__
#include <sys/mman.h>
#endif

// AddressSanitizer only watches over what comes from the allocator and goes back to it.
#if defined(__has_feature)
#if __has_feature(address_sanitizer)
#define NO_POOLS 1
#endif
#endif

// Room after each plane for SIMD code, the most that libavutil leaves
#define PLANE_PADDING 64

// av_frame_get_buffer() for a picture without line sizes, with memory from `take`, aligned as by
// av_malloc(). `release` gets it back with its size. A picture that needs less than `least` bytes is
// left to av_frame_get_buffer().
int ffframe_get_picture_buffer(AVFrame *frame, int align, size_t least, uint8_t *(*take)(size_t size),
                               void (*release)(void *size, uint8_t *data)) {
  ptrdiff_t linesizes[4];
  size_t sizes[4], total = 4 * (PLANE_PADDING + align);
  int rows = FFALIGN(frame->height, 32);
  int ret = av_image_check_size(frame->width, frame->height, 0, NULL);
  if (ret < 0) return ret;
  // The smallest alignment of the width that aligns the first plane
  for (int i = 1; i <= align; i += i) {
    ret = av_image_fill_linesizes(frame->linesize, frame->format, FFALIGN(frame->width, i));
    if (ret < 0) return ret;
    if (!(frame->linesize[0] & (align - 1))) break;
  }
  for (int i = 0; i < 4; i++) {
    frame->linesize[i] = FFALIGN(frame->linesize[i], align);
    linesizes[i] = frame->linesize[i];
  }
  ret = av_image_fill_plane_sizes(sizes, frame->format, rows, linesizes);
  if (ret < 0) return ret;
  for (int i = 0; i < 4; i++) {
    if (sizes[i] > SIZE_MAX - total) return AVERROR(EINVAL);
    total += sizes[i];
  }
#ifdef NO_POOLS
  if (least > 0) return av_frame_get_buffer(frame, align);
#endif
  if (total < least) return av_frame_get_buffer(frame, align);

  uint8_t *data = take(total);
  if (!data) return AVERROR(ENOMEM);
  frame->buf[0] = av_buffer_create(data, total, release, (void *)total, 0);
  if (!frame->buf[0]) {
    release((void *)total, data);
    return AVERROR(ENOMEM);
  }
  ret = av_image_fill_pointers(frame->data, frame->format, rows, data, frame->linesize);
  if (ret < 0) return ret;
  for (int i = 1; i < 4; i++) {
    if (frame->data[i]) frame->data[i] += i * PLANE_PADDING;
    frame->data[i] = (uint8_t *)FFALIGN((uintptr_t)frame->data[i], align);
  }
  return 0;
}

// avcodec_default_get_buffer2()
int ffpicture_get_decoder_buffer(AVCodecContext *context, AVFrame *frame, int flags) {
#ifdef NO_POOLS
  if (context->codec_type == AVMEDIA_TYPE_VIDEO && !context->hw_frames_ctx) {
    int width = frame->width, height = frame->height, align[AV_NUM_DATA_POINTERS];
    avcodec_align_dimensions2(context, &frame->width, &frame->height, align);
    int ret = av_frame_get_buffer(frame, 64);
    frame->width = width;
    frame->height = height;
    return ret;
  }
#endif
  return avcodec_default_get_buffer2(context, frame, flags);
}

void ffpicture_avoid_pools(AVCodecContext *context) {
#ifdef NO_POOLS
  context->get_buffer2 = ffpicture_get_decoder_buffer;
#endif
}

// A block of its own from the system. The allocators of the other systems do that by themselves with
// blocks of this size. glibc does it until the first one is freed, then it puts them into its heaps.
uint8_t *ffpicture_map(size_t size) {
#ifdef __GLIBC__
  void *data = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  return data == MAP_FAILED ? NULL : data;
#else
  return av_malloc(size);
#endif
}

void ffpicture_unmap(uint8_t *data, size_t size) {
#ifdef __GLIBC__
  munmap(data, size);
#else
  (void)size;
  av_free(data);
#endif
}
