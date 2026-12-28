/**
 * Access to the fields of FFmpeg's structs, which are opaque to Rust so that it does not repeat
 * their layout, and code that is easier in C. build.rs compiles it.
 */

#include <math.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/channel_layout.h>
#include <libavutil/csp.h>
#include <libavutil/error.h>
#include <libavutil/frame.h>
#include <libavutil/hwcontext.h>
#include <libavutil/imgutils.h>
#include <libavutil/log.h>
#include <libavutil/mem.h>
#include <libavutil/opt.h>
#include <libavutil/pixdesc.h>
#include <libavutil/samplefmt.h>
#include <libswscale/swscale.h>

#if LIBAVCODEC_VERSION_MAJOR != 63 || LIBAVUTIL_VERSION_MAJOR != 61 || LIBAVFORMAT_VERSION_MAJOR != 63
#error "Unsupported FFmpeg headers: webcodecs-node is pinned to FFmpeg 9.x (libavcodec 63, libavutil 61, libavformat 63)"
#endif

/* ============================================================================
 * AVCodecContext Setters
 * ============================================================================ */

void ffctx_set_width(AVCodecContext* ctx, int width) {
    ctx->width = width;
}

void ffctx_set_height(AVCodecContext* ctx, int height) {
    ctx->height = height;
}

void ffctx_set_pix_fmt(AVCodecContext* ctx, int pix_fmt) {
    ctx->pix_fmt = pix_fmt;
}

void ffctx_set_bit_rate(AVCodecContext* ctx, int64_t bit_rate) {
    ctx->bit_rate = bit_rate;
}

void ffctx_set_rc_max_rate(AVCodecContext* ctx, int64_t rc_max_rate) {
    ctx->rc_max_rate = rc_max_rate;
}

void ffctx_set_rc_buffer_size(AVCodecContext* ctx, int rc_buffer_size) {
    ctx->rc_buffer_size = rc_buffer_size;
}

void ffctx_set_qmax(AVCodecContext* ctx, int qmax) {
    ctx->qmax = qmax;
}

void ffctx_set_has_b_frames(AVCodecContext* ctx, int has_b_frames) {
    ctx->has_b_frames = has_b_frames;
}

int ffctx_get_has_b_frames(const AVCodecContext* ctx) {
    return ctx->has_b_frames;
}

void ffctx_set_time_base(AVCodecContext* ctx, int num, int den) {
    ctx->time_base.num = num;
    ctx->time_base.den = den;
}

void ffctx_set_framerate(AVCodecContext* ctx, int num, int den) {
    ctx->framerate.num = num;
    ctx->framerate.den = den;
}

void ffctx_set_thread_count(AVCodecContext* ctx, int thread_count) {
    ctx->thread_count = thread_count;
}

void ffctx_set_thread_type(AVCodecContext* ctx, int thread_type) {
    ctx->thread_type = thread_type;
}

void ffctx_set_flags(AVCodecContext* ctx, int flags) {
    ctx->flags = flags;
}

void ffctx_set_flags2(AVCodecContext* ctx, int flags2) {
    ctx->flags2 = flags2;
}

void ffctx_set_hw_device_ctx(AVCodecContext* ctx, AVBufferRef* hw_device_ctx) {
    if (ctx->hw_device_ctx) {
        av_buffer_unref(&ctx->hw_device_ctx);
    }
    if (hw_device_ctx) {
        ctx->hw_device_ctx = av_buffer_ref(hw_device_ctx);
    }
}

void ffctx_set_hw_frames_ctx(AVCodecContext* ctx, AVBufferRef* hw_frames_ctx) {
    if (ctx->hw_frames_ctx) {
        av_buffer_unref(&ctx->hw_frames_ctx);
    }
    if (hw_frames_ctx) {
        ctx->hw_frames_ctx = av_buffer_ref(hw_frames_ctx);
    }
}

/* ============================================================================
 * AVCodecContext Getters
 * ============================================================================ */

const uint8_t* ffctx_get_extradata(const AVCodecContext* ctx) {
    return ctx->extradata;
}

int ffctx_get_extradata_size(const AVCodecContext* ctx) {
    return ctx->extradata_size;
}

/** Replace extradata with a copy of `data`, with the padding that FFmpeg requires. */
static int ff_set_extradata(uint8_t** extradata, int* extradata_size, const uint8_t* data, int size) {
    av_freep(extradata);
    *extradata_size = 0;
    if (!data || size <= 0) {
        return 0;
    }
    *extradata = av_mallocz((size_t)size + AV_INPUT_BUFFER_PADDING_SIZE);
    if (!*extradata) {
        return AVERROR(ENOMEM);
    }
    memcpy(*extradata, data, size);
    *extradata_size = size;
    return 0;
}

int ffctx_set_extradata(AVCodecContext* ctx, const uint8_t* data, int size) {
    return ff_set_extradata(&ctx->extradata, &ctx->extradata_size, data, size);
}

/* ============================================================================
 * AVFrame Setters
 * ============================================================================ */

void ffframe_set_width(AVFrame* frame, int width) {
    frame->width = width;
}

void ffframe_set_height(AVFrame* frame, int height) {
    frame->height = height;
}

void ffframe_set_format(AVFrame* frame, int format) {
    frame->format = format;
}

void ffframe_set_pts(AVFrame* frame, int64_t pts) {
    frame->pts = pts;
}

void* ffframe_get_opaque(const AVFrame* frame) {
    return frame ? frame->opaque : NULL;
}

void ffframe_set_opaque(AVFrame* frame, void* opaque) {
    if (frame) frame->opaque = opaque;
}

void ffframe_set_duration(AVFrame* frame, int64_t duration) {
    frame->duration = duration;
}

void ffframe_set_pict_type(AVFrame* frame, int pict_type) {
    frame->pict_type = pict_type;
}

void ffframe_set_color_primaries(AVFrame* frame, int color_primaries) {
    frame->color_primaries = color_primaries;
}

void ffframe_set_color_trc(AVFrame* frame, int color_trc) {
    frame->color_trc = color_trc;
}

void ffframe_set_colorspace(AVFrame* frame, int colorspace) {
    frame->colorspace = colorspace;
}

void ffframe_set_color_range(AVFrame* frame, int color_range) {
    frame->color_range = color_range;
}

void ffframe_set_quality(AVFrame* frame, int quality) {
    frame->quality = quality;
}

/* ============================================================================
 * AVFrame Getters
 * ============================================================================ */

int ffframe_get_width(const AVFrame* frame) {
    return frame->width;
}

int ffframe_get_height(const AVFrame* frame) {
    return frame->height;
}

int ffframe_get_format(const AVFrame* frame) {
    return frame->format;
}

int64_t ffframe_get_pts(const AVFrame* frame) {
    return frame->pts;
}

int64_t ffframe_get_duration(const AVFrame* frame) {
    return frame->duration;
}

int ffframe_get_pict_type(const AVFrame* frame) {
    return frame->pict_type;
}

int ffframe_get_color_primaries(const AVFrame* frame) {
    return frame->color_primaries;
}

int ffframe_get_color_trc(const AVFrame* frame) {
    return frame->color_trc;
}

int ffframe_get_colorspace(const AVFrame* frame) {
    return frame->colorspace;
}

int ffframe_get_color_range(const AVFrame* frame) {
    return frame->color_range;
}

/* ============================================================================
 * AVFrame Data Access
 * ============================================================================ */

uint8_t* ffframe_data(AVFrame* frame, int plane) {
    if (plane < 0 || plane >= AV_NUM_DATA_POINTERS) {
        return NULL;
    }
    return frame->data[plane];
}

AVBufferRef* ffframe_get_hw_frames_ctx(const AVFrame* frame) {
    return frame ? frame->hw_frames_ctx : NULL;
}

int ffframe_linesize(const AVFrame* frame, int plane) {
    if (plane < 0 || plane >= AV_NUM_DATA_POINTERS) {
        return 0;
    }
    return frame->linesize[plane];
}

/* ============================================================================
 * AVPacket Getters
 * ============================================================================ */

const uint8_t* ffpkt_data(const AVPacket* pkt) {
    return pkt->data;
}

int ffpkt_size(const AVPacket* pkt) {
    return pkt->size;
}

int64_t ffpkt_pts(const AVPacket* pkt) {
    return pkt->pts;
}

int64_t ffpkt_dts(const AVPacket* pkt) {
    return pkt->dts;
}

int64_t ffpkt_duration(const AVPacket* pkt) {
    return pkt->duration;
}

int ffpkt_flags(const AVPacket* pkt) {
    return pkt->flags;
}

int ffpkt_stream_index(const AVPacket* pkt) {
    return pkt->stream_index;
}

/* ============================================================================
 * AVPacket Setters
 * ============================================================================ */

void ffpkt_set_pts(AVPacket* pkt, int64_t pts) {
    pkt->pts = pts;
}

void ffpkt_set_dts(AVPacket* pkt, int64_t dts) {
    pkt->dts = dts;
}

void ffpkt_set_opaque(AVPacket* pkt, void* opaque) {
    if (pkt) pkt->opaque = opaque;
}

void ffpkt_set_duration(AVPacket* pkt, int64_t duration) {
    pkt->duration = duration;
}

void ffpkt_set_flags(AVPacket* pkt, int flags) {
    pkt->flags = flags;
}

void ffpkt_set_stream_index(AVPacket* pkt, int stream_index) {
    pkt->stream_index = stream_index;
}

/* ============================================================================
 * Hardware Frames Context Accessors
 * ============================================================================ */

void ffhwframes_set_format(AVBufferRef* ref, int format) {
    AVHWFramesContext* ctx = (AVHWFramesContext*)ref->data;
    ctx->format = format;
}

void ffhwframes_set_sw_format(AVBufferRef* ref, int sw_format) {
    AVHWFramesContext* ctx = (AVHWFramesContext*)ref->data;
    ctx->sw_format = sw_format;
}

void ffhwframes_set_width(AVBufferRef* ref, int width) {
    AVHWFramesContext* ctx = (AVHWFramesContext*)ref->data;
    ctx->width = width;
}

void ffhwframes_set_height(AVBufferRef* ref, int height) {
    AVHWFramesContext* ctx = (AVHWFramesContext*)ref->data;
    ctx->height = height;
}

/* ============================================================================
 * Audio-specific AVCodecContext Setters
 * ============================================================================ */

void ffctx_set_sample_rate(AVCodecContext* ctx, int sample_rate) {
    ctx->sample_rate = sample_rate;
}

void ffctx_set_sample_fmt(AVCodecContext* ctx, int sample_fmt) {
    ctx->sample_fmt = sample_fmt;
}

void ffctx_set_bits_per_raw_sample(AVCodecContext* ctx, int bits) {
    ctx->bits_per_raw_sample = bits;
}

/* The functions of FFmpeg that fill a layout do not free the channel map of the one before. */

void ffctx_set_channels(AVCodecContext* ctx, int channels) {
    av_channel_layout_uninit(&ctx->ch_layout);
    av_channel_layout_default(&ctx->ch_layout, channels);
}

void ffctx_set_channel_layout(AVCodecContext* ctx, uint64_t channel_layout) {
    av_channel_layout_uninit(&ctx->ch_layout);
    av_channel_layout_from_mask(&ctx->ch_layout, channel_layout);
}

/* ============================================================================
 * Audio-specific AVCodecContext Getters
 * ============================================================================ */

int ffctx_get_frame_size(const AVCodecContext* ctx) {
    return ctx->frame_size;
}

int ffctx_get_initial_padding(const AVCodecContext* ctx) {
    return ctx->initial_padding;
}

/* ============================================================================
 * Audio-specific AVFrame Setters
 * ============================================================================ */

void ffframe_set_nb_samples(AVFrame* frame, int nb_samples) {
    frame->nb_samples = nb_samples;
}

void ffframe_set_sample_rate(AVFrame* frame, int sample_rate) {
    frame->sample_rate = sample_rate;
}

void ffframe_set_channels(AVFrame* frame, int channels) {
    av_channel_layout_uninit(&frame->ch_layout);
    av_channel_layout_default(&frame->ch_layout, channels);
}

void ffframe_set_channel_layout(AVFrame* frame, uint64_t channel_layout) {
    av_channel_layout_uninit(&frame->ch_layout);
    av_channel_layout_from_mask(&frame->ch_layout, channel_layout);
}

/* ============================================================================
 * Audio-specific AVFrame Getters
 * ============================================================================ */

int ffframe_get_nb_samples(const AVFrame* frame) {
    return frame->nb_samples;
}

int ffframe_get_sample_rate(const AVFrame* frame) {
    return frame->sample_rate;
}

int ffframe_get_channels(const AVFrame* frame) {
    return frame->ch_layout.nb_channels;
}

/* ============================================================================
 * Audio Frame Data Access (extended_data for planar audio)
 * ============================================================================ */

/** NULL for a plane that the frame does not have. */
uint8_t* ffframe_extended_data_plane(AVFrame* frame, int plane) {
    int planes = av_sample_fmt_is_planar(frame->format) ? frame->ch_layout.nb_channels : 1;
    if (frame->extended_data == NULL || plane < 0 || plane >= planes) {
        return NULL;
    }
    return frame->extended_data[plane];
}

/* ============================================================================
 * Audio Utility Functions
 * ============================================================================ */

int ff_get_audio_buffer_size(int channels, int nb_samples, int sample_fmt, int align) {
    return av_samples_get_buffer_size(NULL, channels, nb_samples, sample_fmt, align);
}

/* ============================================================================
 * AVFormatContext Accessors (libavformat)
 * ============================================================================ */

void fffmt_set_pb(AVFormatContext* ctx, AVIOContext* pb) {
    ctx->pb = pb;
}

AVIOContext* fffmt_get_pb(AVFormatContext* ctx) {
    return ctx->pb;
}

unsigned int fffmt_get_nb_streams(const AVFormatContext* ctx) {
    return ctx->nb_streams;
}

AVStream* fffmt_get_stream(AVFormatContext* ctx, unsigned int index) {
    if (index >= ctx->nb_streams) {
        return NULL;
    }
    return ctx->streams[index];
}

/* Whether the packets of a track of Matroska are encrypted. They start with bytes of the container then. */
int ffstream_is_encrypted(const AVStream* stream) {
    return av_dict_get(stream->metadata, "enc_key_id", NULL, 0) != NULL;
}

int64_t fffmt_get_duration(const AVFormatContext* ctx) {
    return ctx->duration;
}

/* Just above 1 ms, which is what almost every Matroska file has */
static const AVRational MARK = { 1000001, 1000000000 };

/* FFmpeg gives a picture that has no duration in the file that of one at a frame rate, which can be far
 * from right, and does not tell. These two let it always be one unit. It cannot be none for the first
 * picture, because FFmpeg then gives that one the first duration that it finds later.
 *
 * This one names the rate, for codecs whose bitstream names no other. */
void ffstream_set_rate_of_one_unit(AVStream* stream) {
    stream->r_frame_rate = av_inv_q(stream->time_base);
}

/* With a time base above 1 ms and no rate, FFmpeg does not look at the bitstream. So this makes the time
 * base such a one while FFmpeg reads packets: their timestamps are in units, but seeking needs the right
 * one. */
void ffstream_mark_time_base(AVStream* stream) {
    stream->r_frame_rate = (AVRational){ 0, 1 };
    if (stream->time_base.num * 1000LL <= stream->time_base.den) {
        stream->time_base = MARK;
    }
}

/* What FFmpeg reads of a stream when others have not come yet */
#define ENOUGH_TIME (5 * AV_TIME_BASE)
/* A packet counts for so much of that at most. So jumps between timestamps do not end the search, and there
 * are the 20 pictures that show whether a video is even, see ENOUGH_PICTURES in picture_times.rs. */
#define MOST_OF_PACKET (AV_TIME_BASE / 4)
/* Whatever their timestamps say, of one video and of all streams. FFmpeg's work for each grows with their
 * number. */
#define MOST_PACKETS_OF_VIDEO 1000
#define MOST_PACKETS 20000
/* A picture can be decoded before so many that are shown earlier */
#define MOST_REORDERED 16
/* What the decoders that look for the format of several videos may take together: each keeps a picture */
#define MOST_PIXELS (16 * 4096 * 2304)

typedef struct {
    /* From the header, for the whole file. Then its last entry is not of the last packet. */
    int has_index;
    int packets;
    int packets_since_last;
    int is_timed;
    int64_t last;
    int64_t time;
} SeenStream;

typedef struct {
    AVFormatContext* ctx;
    const AVRational* time_bases;
    SeenStream* streams;
    int nb_streams;
    int rounds;
} StreamInfoSearch;

/* The parser of a stream, or NULL if FFmpeg does not give it the packets */
static const AVCodecParserContext* parser_in_use(const AVStream* stream) {
    const AVCodecParserContext* parser = av_stream_get_parser(stream);
    return parser && parser->flags & PARSER_FLAG_FETCHED_OFFSET ? parser : NULL;
}

/* After the first picture, the duration can stay zero: it is shorter than a unit at this rate. Then FFmpeg
 * finds out by the decode times how much of the stream it has read. That is for streams without a parser,
 * see time_of_last_packet(), because a jump between timestamps also counts. */
static void drop_made_up_durations(AVStream* stream) {
    if (!parser_in_use(stream) && av_cmp_q(stream->r_frame_rate, av_inv_q(stream->time_base)) == 0) {
        stream->r_frame_rate = (AVRational){ INT_MAX, 1 };
    }
}

/* When the last packet is shown that FFmpeg read, or decoded if the file only says that. Without a parser,
 * the index tells, which only has key frames. All audio is that. */
static int64_t time_of_last_packet(const AVStream* stream, const SeenStream* seen) {
    const AVCodecParserContext* parser = parser_in_use(stream);
    if (parser) {
        int64_t pts = parser->cur_frame_pts[parser->cur_frame_start_index];
        return pts != AV_NOPTS_VALUE ? pts : parser->cur_frame_dts[parser->cur_frame_start_index];
    }
    const AVIndexEntry* entry = NULL;
    if (!seen->has_index) {
        entry = avformat_index_get_entry((AVStream*)stream, avformat_index_get_entries_count(stream) - 1);
    }
    return entry ? entry->timestamp : AV_NOPTS_VALUE;
}

static void count_packet(SeenStream* seen, int64_t time, AVRational time_base) {
    seen->packets++;
    seen->packets_since_last++;
    /* A single time that is far too late must not stop the count. So time goes on from an earlier one when
     * none has come after the last for longer than pictures can be reordered. */
    int is_later = !seen->is_timed || time > seen->last;
    if (time == AV_NOPTS_VALUE || (!is_later && seen->packets_since_last <= MOST_REORDERED)) {
        return;
    }
    if (seen->is_timed && is_later) {
        int64_t step = av_rescale_q(av_sat_sub64(time, seen->last), time_base, AV_TIME_BASE_Q);
        int64_t most = seen->packets_since_last * (int64_t)MOST_OF_PACKET;
        /* It is negative when it is too large */
        seen->time += step < 0 ? most : FFMIN(step, most);
    }
    seen->is_timed = 1;
    seen->last = time;
    seen->packets_since_last = 0;
}

static int next_round(void* opaque) {
    StreamInfoSearch* search = opaque;
    int is_enough = ++search->rounds > MOST_PACKETS;
    for (int i = 0; i < search->nb_streams; i++) {
        AVStream* stream = search->ctx->streams[i];
        SeenStream* seen = &search->streams[i];
        if (search->time_bases[i].num < 1 || !(stream->event_flags & AVSTREAM_EVENT_FLAG_NEW_PACKETS)) {
            continue;
        }
        stream->event_flags &= ~AVSTREAM_EVENT_FLAG_NEW_PACKETS;
        count_packet(seen, time_of_last_packet(stream, seen), search->time_bases[i]);
        drop_made_up_durations(stream);
        int is_video = stream->codecpar->codec_type == AVMEDIA_TYPE_VIDEO;
        is_enough |= seen->time >= ENOUGH_TIME || (is_video && seen->packets >= MOST_PACKETS_OF_VIDEO);
    }
    return is_enough;
}

/* Options for the decoder of each stream, or NULL when they need none */
static AVDictionary** new_decoder_options(const AVFormatContext* ctx) {
    int videos = 0;
    for (unsigned i = 0; i < ctx->nb_streams; i++) {
        videos += ctx->streams[i]->codecpar->codec_type == AVMEDIA_TYPE_VIDEO;
    }
    AVDictionary** options = videos > 1 ? av_calloc(ctx->nb_streams, sizeof(*options)) : NULL;
    for (unsigned i = 0; options && i < ctx->nb_streams; i++) {
        av_dict_set_int(&options[i], "max_pixels", MOST_PIXELS / videos, 0);
    }
    return options;
}

/* avformat_find_stream_info(), and how many packets it keeps for av_read_frame(). Before it reads one, it
 * asks whether to go on. In the last round it finds out that it has enough, or that there are no more.
 *
 * FFmpeg ends the search when one stream has 5 s, by the durations of its packets, or by the decode times
 * when none has a duration. With a mark, it takes units that are far below 1 ms for far too long. So the
 * timestamps count as well for every stream that has its right time base in `time_bases`. The others have
 * zero there. */
int fffmt_find_stream_info(AVFormatContext* ctx, const AVRational* time_bases, int* kept) {
    int nb_streams = (int)ctx->nb_streams;
    StreamInfoSearch search = { ctx, time_bases, NULL, nb_streams, 0 };
    search.streams = av_calloc(FFMAX(nb_streams, 1), sizeof(*search.streams));
    if (!search.streams) {
        return AVERROR(ENOMEM);
    }
    AVIOInterruptCB callback = ctx->interrupt_callback;
    int64_t max_analyze_duration = ctx->max_analyze_duration;
    for (int i = 0; i < nb_streams; i++) {
        const AVStream* stream = ctx->streams[i];
        AVRational right = time_bases[i];
        search.streams[i].has_index = avformat_index_get_entries_count(stream) > 0;
        if (av_cmp_q(stream->time_base, MARK) == 0 && right.num > 0) {
            /* 5 s as FFmpeg measures them now */
            int64_t limit = av_rescale(ENOUGH_TIME, MARK.num * (int64_t)right.den, MARK.den * (int64_t)right.num);
            ctx->max_analyze_duration = FFMAX(ctx->max_analyze_duration, limit);
        }
    }
    ctx->interrupt_callback = (AVIOInterruptCB){ next_round, &search };
    AVDictionary** options = new_decoder_options(ctx);
    struct { int width, height; }* sizes = options ? av_calloc(nb_streams, sizeof(*sizes)) : NULL;
    for (int i = 0; sizes && i < nb_streams; i++) {
        sizes[i].width = ctx->streams[i]->codecpar->width;
        sizes[i].height = ctx->streams[i]->codecpar->height;
    }
    int ret = avformat_find_stream_info(ctx, options);
    for (int i = 0; options && i < nb_streams; i++) {
        av_dict_free(&options[i]);
    }
    av_free(options);
    /* A decoder that refuses the size of the pictures makes FFmpeg forget it */
    for (int i = 0; sizes && i < nb_streams; i++) {
        AVCodecParameters* par = ctx->streams[i]->codecpar;
        if (par->width == 0 && par->height == 0) {
            par->width = sizes[i].width;
            par->height = sizes[i].height;
        }
    }
    av_free(sizes);
    ctx->interrupt_callback = callback;
    ctx->max_analyze_duration = max_analyze_duration;
    av_free(search.streams);
    *kept = FFMAX(search.rounds - 1, 0);
    return ret == AVERROR_EXIT ? 0 : ret;
}

/* The decode time of the first key frame after `timestamp` in the index of the demuxer. Returns 0
 * if there is none. */
int fffmt_get_key_frame_after(AVFormatContext* ctx, unsigned int index, int64_t timestamp,
                              int64_t* found) {
    const AVIndexEntry* entry;
    if (index >= ctx->nb_streams || timestamp == INT64_MAX) {
        return 0;
    }
    entry = avformat_index_get_entry_from_timestamp(ctx->streams[index], timestamp + 1, 0);
    if (!entry) {
        return 0;
    }
    *found = entry->timestamp;
    return 1;
}

/* How many packets of a stream the index of the demuxer has */
int fffmt_get_index_size(const AVFormatContext* ctx, unsigned int index) {
    return index < ctx->nb_streams ? avformat_index_get_entries_count(ctx->streams[index]) : 0;
}

void fffmt_set_io_callbacks(AVFormatContext* ctx,
                            int (*io_open)(AVFormatContext*, AVIOContext**, const char*, int,
                                           AVDictionary**),
                            int (*io_close2)(AVFormatContext*, AVIOContext*)) {
    ctx->io_open = io_open;
    ctx->io_close2 = io_close2;
}

/* ============================================================================
 * AVStream Accessors
 * ============================================================================ */

int ffstream_get_index(const AVStream* stream) {
    return stream->index;
}

AVCodecParameters* ffstream_get_codecpar(AVStream* stream) {
    return stream->codecpar;
}

void ffstream_get_time_base(const AVStream* stream, int* num, int* den) {
    *num = stream->time_base.num;
    *den = stream->time_base.den;
}

void ffstream_set_time_base(AVStream* stream, int num, int den) {
    stream->time_base.num = num;
    stream->time_base.den = den;
}

void ffstream_get_avg_frame_rate(const AVStream* stream, int* num, int* den) {
    *num = stream->avg_frame_rate.num;
    *den = stream->avg_frame_rate.den;
}

void ffstream_set_avg_frame_rate(AVStream* stream, int num, int den) {
    stream->avg_frame_rate = (AVRational){ num, den };
}

/* FFmpeg gives each packet of MP4 that has no duration that of one picture at its "real" frame rate. When
 * pictures come at uneven times, that is the lowest rate whose grid has all these times, down to one unit
 * of the time base. Without that rate, such packets have no duration, unless the bitstream names one. */
void ffstream_drop_uneven_frame_rate(AVStream* stream) {
    double average = av_q2d(stream->avg_frame_rate);
    int is_even = av_q2d(stream->r_frame_rate) <= 1.5 * average;
    if (stream->codecpar->codec_type == AVMEDIA_TYPE_VIDEO && !is_even) {
        stream->r_frame_rate = (AVRational){ 0, 1 };
    }
}

void ffstream_get_real_frame_rate(const AVStream* stream, int* num, int* den) {
    *num = stream->r_frame_rate.num;
    *den = stream->r_frame_rate.den;
}

// The shape of a pixel. FFmpeg refuses to write a file when the stream and its parameters differ.
void ffstream_set_sample_aspect_ratio(AVStream* stream, int num, int den) {
    stream->sample_aspect_ratio = (AVRational){ num, den };
    stream->codecpar->sample_aspect_ratio = stream->sample_aspect_ratio;
}

int ffstream_get_disposition(const AVStream* stream) {
    return stream->disposition;
}

/* The ID of the track in the file */
int ffstream_get_id(const AVStream* stream) {
    return stream->id;
}

int64_t ffstream_get_start_time(const AVStream* stream) {
    return stream->start_time;
}

int64_t ffstream_get_duration(const AVStream* stream) {
    return stream->duration;
}

/* How long after the packet with this decode time the next one comes in the index of the demuxer.
 * Returns 0 if it is not known. `end` is when the last one ends, or AV_NOPTS_VALUE.
 *
 * From the position `known` on, packets can be missing in the index, also between two of them, but not if
 * these are behind each other in the file. Nothing is missing any more when it has one from `whole` on. */
int64_t ffstream_get_time_to_next(AVStream* stream, int64_t timestamp, int64_t known, int64_t whole, int64_t end) {
    int index = av_index_search_timestamp(stream, timestamp, AVSEEK_FLAG_ANY | AVSEEK_FLAG_BACKWARD);
    const AVIndexEntry* entry = avformat_index_get_entry(stream, index);
    const AVIndexEntry* next = avformat_index_get_entry(stream, index + 1);
    if (!entry || entry->timestamp != timestamp) {
        return 0;
    }
    const AVIndexEntry* last = avformat_index_get_entry(stream, avformat_index_get_entries_count(stream) - 1);
    if (last->pos >= whole) {
        known = INT64_MAX;
    }
    if (next) {
        int is_next = FFMAX(entry->pos, next->pos) < known || next->pos == av_sat_add64(entry->pos, entry->size);
        return is_next ? av_sat_sub64(next->timestamp, timestamp) : 0;
    }
    return known == INT64_MAX && end != AV_NOPTS_VALUE ? av_sat_sub64(end, timestamp) : 0;
}

/* ============================================================================
 * AVCodecParameters Accessors
 * ============================================================================ */

int ffcodecpar_get_codec_type(const AVCodecParameters* par) {
    return par->codec_type;
}

void ffcodecpar_set_codec_type(AVCodecParameters* par, int codec_type) {
    par->codec_type = codec_type;
}

int ffcodecpar_get_codec_id(const AVCodecParameters* par) {
    return par->codec_id;
}

void ffcodecpar_set_codec_id(AVCodecParameters* par, int codec_id) {
    par->codec_id = codec_id;
}

unsigned int ffcodecpar_get_codec_tag(const AVCodecParameters* par) {
    return par->codec_tag;
}

void ffcodecpar_set_codec_tag(AVCodecParameters* par, unsigned int codec_tag) {
    par->codec_tag = codec_tag;
}

/* The frame rate that the bitstream names, 0/1 if it does not */
void ffcodecpar_get_framerate(const AVCodecParameters* par, int* num, int* den) {
    *num = par->framerate.num;
    *den = par->framerate.den;
}

int ffcodecpar_get_format(const AVCodecParameters* par) {
    return par->format;
}

void ffcodecpar_set_format(AVCodecParameters* par, int format) {
    par->format = format;
}

int ffcodecpar_get_width(const AVCodecParameters* par) {
    return par->width;
}

void ffcodecpar_set_width(AVCodecParameters* par, int width) {
    par->width = width;
}

int ffcodecpar_get_height(const AVCodecParameters* par) {
    return par->height;
}

void ffcodecpar_set_height(AVCodecParameters* par, int height) {
    par->height = height;
}

int ffcodecpar_get_sample_rate(const AVCodecParameters* par) {
    return par->sample_rate;
}

void ffcodecpar_set_sample_rate(AVCodecParameters* par, int sample_rate) {
    par->sample_rate = sample_rate;
}

int ffcodecpar_get_channels(const AVCodecParameters* par) {
    return par->ch_layout.nb_channels;
}

void ffcodecpar_set_channels(AVCodecParameters* par, int channels) {
    av_channel_layout_uninit(&par->ch_layout);
    av_channel_layout_default(&par->ch_layout, channels);
}

/* Without saying which speaker a channel is for */
void ffcodecpar_set_unnamed_channels(AVCodecParameters* par, int channels) {
    av_channel_layout_uninit(&par->ch_layout);
    par->ch_layout = (AVChannelLayout){ .order = AV_CHANNEL_ORDER_UNSPEC, .nb_channels = channels };
}

void ffcodecpar_set_frame_size(AVCodecParameters* par, int frame_size) {
    par->frame_size = frame_size;
}

int ffcodecpar_get_initial_padding(const AVCodecParameters* par) {
    return par->initial_padding;
}

void ffcodecpar_set_initial_padding(AVCodecParameters* par, int samples) {
    par->initial_padding = samples;
}

void ffcodecpar_set_bits_per_raw_sample(AVCodecParameters* par, int bits) {
    par->bits_per_raw_sample = bits;
}

const uint8_t* ffcodecpar_get_extradata(const AVCodecParameters* par) {
    return par->extradata;
}

int ffcodecpar_get_extradata_size(const AVCodecParameters* par) {
    return par->extradata_size;
}

int ffcodecpar_set_extradata(AVCodecParameters* par, const uint8_t* data, int size) {
    return ff_set_extradata(&par->extradata, &par->extradata_size, data, size);
}

int ffcodecpar_get_color_primaries(const AVCodecParameters* par) {
    return par->color_primaries;
}

void ffcodecpar_set_color_primaries(AVCodecParameters* par, int color_primaries) {
    par->color_primaries = color_primaries;
}

int ffcodecpar_get_color_trc(const AVCodecParameters* par) {
    return par->color_trc;
}

void ffcodecpar_set_color_trc(AVCodecParameters* par, int color_trc) {
    par->color_trc = color_trc;
}

int ffcodecpar_get_color_space(const AVCodecParameters* par) {
    return par->color_space;
}

void ffcodecpar_set_color_space(AVCodecParameters* par, int color_space) {
    par->color_space = color_space;
}

int ffcodecpar_get_color_range(const AVCodecParameters* par) {
    return par->color_range;
}

void ffcodecpar_set_color_range(AVCodecParameters* par, int color_range) {
    par->color_range = color_range;
}

void ffcodecpar_get_sample_aspect_ratio(const AVCodecParameters* par, int* num, int* den) {
    *num = par->sample_aspect_ratio.num;
    *den = par->sample_aspect_ratio.den;
}

// The nine numbers of the display matrix (see libavutil/display.h). Returns whether there is one.
int ffcodecpar_get_display_matrix(const AVCodecParameters* par, int32_t matrix[9]) {
    const AVPacketSideData* data = av_packet_side_data_get(
        par->coded_side_data, par->nb_coded_side_data, AV_PKT_DATA_DISPLAYMATRIX);
    if (!data || data->size != 9 * sizeof(*matrix)) return 0;
    memcpy(matrix, data->data, data->size);
    return 1;
}

int ffcodecpar_set_display_matrix(AVCodecParameters* par, const int32_t matrix[9]) {
    AVPacketSideData* data = av_packet_side_data_new(
        &par->coded_side_data, &par->nb_coded_side_data,
        AV_PKT_DATA_DISPLAYMATRIX, 9 * sizeof(*matrix), 0);
    if (!data) return AVERROR(ENOMEM);
    memcpy(data->data, matrix, data->size);
    return 0;
}

int ffcodecpar_get_profile(const AVCodecParameters* par) {
    return par->profile;
}

int ffcodecpar_get_level(const AVCodecParameters* par) {
    return par->level;
}

/* ============================================================================
 * AVIOContext Accessors
 * ============================================================================ */

/* avio_context_free() does not free the buffer, which FFmpeg may have replaced */
void fffio_free(AVIOContext** ctx) {
    if (*ctx) {
        av_freep(&(*ctx)->buffer);
    }
    avio_context_free(ctx);
}

int fffio_is_at_end(const AVIOContext* ctx) {
    return ctx->eof_reached;
}

int fffio_get_error(const AVIOContext* ctx) {
    return ctx->error;
}

void* fffio_get_opaque(AVIOContext* ctx) {
    return ctx ? ctx->opaque : NULL;
}

void fffio_set_seekable(AVIOContext* ctx, int seekable) {
    if (ctx) {
        ctx->seekable = seekable;
    }
}

/* ============================================================================
 * Hardware Decoding Support
 * ============================================================================ */

/**
 * Choose from the formats a decoder offers, which end with AV_PIX_FMT_NONE: the hardware format, or
 * the software one when that is not offered or when it has alpha, which no hardware gives.
 */
int ff_choose_format(const enum AVPixelFormat *pix_fmts, int hw_pix_fmt) {
    int hardware = AV_PIX_FMT_NONE;
    int software = AV_PIX_FMT_NONE;
    int software_has_alpha = 0;
    for (const enum AVPixelFormat *p = pix_fmts; *p != AV_PIX_FMT_NONE; p++) {
        if (*p == (enum AVPixelFormat)hw_pix_fmt) {
            hardware = *p;
        } else if (software == AV_PIX_FMT_NONE) {
            const AVPixFmtDescriptor *desc = av_pix_fmt_desc_get(*p);
            if (desc && !(desc->flags & AV_PIX_FMT_FLAG_HWACCEL)) {
                // The best software format comes first.
                software = *p;
                software_has_alpha = (desc->flags & AV_PIX_FMT_FLAG_ALPHA) != 0;
            }
        }
    }
    if (software != AV_PIX_FMT_NONE && (hardware == AV_PIX_FMT_NONE || software_has_alpha)) {
        return software;
    }
    return hardware;
}

/**
 * The get_format callback of a hardware decoder. FFmpeg calls it again without the hardware format
 * when the device does not take the stream.
 */
static enum AVPixelFormat ff_get_format_hw(AVCodecContext *ctx, const enum AVPixelFormat *pix_fmts) {
    return (enum AVPixelFormat)ff_choose_format(pix_fmts, (int)(intptr_t)ctx->opaque);
}

/**
 * Set up get_format callback for hardware decoding.
 * Must be called after setting hw_device_ctx but before avcodec_open2().
 *
 * WARNING: This function uses ctx->opaque to store the hardware pixel format, so a hardware decoder
 * cannot have ffctx_set_get_buffer too.
 */
void ffctx_set_hw_get_format(AVCodecContext* ctx, int hw_pix_fmt) {
    ctx->opaque = (void*)(intptr_t)hw_pix_fmt;
    ctx->get_format = ff_get_format_hw;
}

/**
 * Replaces avcodec_default_get_buffer2 of a software decoder. The callback finds `opaque` with
 * ffctx_get_opaque, also on the contexts of frame threads.
 */
void ffctx_set_get_buffer(AVCodecContext* ctx, int (*get_buffer)(AVCodecContext*, AVFrame*, int),
                          void* opaque) {
    ctx->opaque = opaque;
    ctx->get_buffer2 = get_buffer;
}

void* ffctx_get_opaque(const AVCodecContext* ctx) {
    return ctx->opaque;
}

/**
 * Make the luma plane of `alpha` the alpha plane of `frame`, sharing its buffer, and label the
 * frame with `format`, the YUVA variant of its own format. The caller checks that size and bit
 * depth match.
 */
int ffframe_attach_alpha(AVFrame* frame, const AVFrame* alpha, int format) {
    int slot = 0;
    while (slot < AV_NUM_DATA_POINTERS && frame->buf[slot]) {
        slot++;
    }
    const AVBufferRef* plane = av_frame_get_plane_buffer(alpha, 0);
    if (slot == AV_NUM_DATA_POINTERS || !plane) {
        return AVERROR(EINVAL);
    }
    frame->buf[slot] = av_buffer_ref(plane);
    if (!frame->buf[slot]) {
        return AVERROR(ENOMEM);
    }
    frame->data[3] = alpha->data[0];
    frame->linesize[3] = alpha->linesize[0];
    frame->format = format;
    return 0;
}

/* ============================================================================
 * AVCodecHWConfig Accessors
 * ============================================================================ */

/** The pixel format in which `codec` decodes on a device of this type, or AV_PIX_FMT_NONE. */
int ff_codec_get_hw_pix_fmt(const AVCodec* codec, int device_type) {
    if (!codec) {
        return AV_PIX_FMT_NONE;
    }

    for (int i = 0; ; i++) {
        const AVCodecHWConfig* config = avcodec_get_hw_config(codec, i);
        if (!config) {
            break;
        }

        // Check if this config matches our device type and supports hw_device_ctx method
        if ((config->methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX) &&
            config->device_type == (enum AVHWDeviceType)device_type) {
            return config->pix_fmt;
        }
    }

    return AV_PIX_FMT_NONE;
}

/* ============================================================================
 * VideoFrame.copyTo to RGBA/BGRA with a target colour space (Chrome's model).
 * Integer libyuv front end, then 256-entry decode LUT -> 3x3 (-> tone map) -> exact
 * sRGB encode. Only the copy rect is touched; output goes straight to the caller.
 * Pixels with alpha below 255 follow Chrome's premultiplied round trip (rc_alpha_run).
 * ============================================================================ */

enum { RC_CURVE_SRGB, RC_CURVE_LINEAR, RC_CURVE_G22, RC_CURVE_G28, RC_CURVE_PQ, RC_CURVE_HLG };
enum { RC_IDENTITY, RC_LUT8, RC_MATRIX, RC_PQ, RC_HLG };

// libyuv's integer matrix: n pixels of 16-bit luma and 8-bit chroma and alpha to RGBA or BGRA. yuv
// is 0, 2 or 4 for BT.601, BT.709 or BT.2020, plus 1 for full range.
typedef void (*RcMatrixRow)(const uint16_t *y16, const uint8_t *u8, const uint8_t *v8,
                            const uint8_t *a8, uint8_t *o, int n, int yuv, int bgr);

typedef struct RcState {
  int cls;
  int curve;        // RC_CURVE_* of the source, for the alpha path's computed decode
  float dec[256];   // 8-bit code -> linear (SDR) / 203-nit relative (PQ) / scene light (HLG)
  float m[9];       // SDR: src -> target. HDR: src -> bt2020
  float m2[9];      // HDR: bt2020 -> target
  float ky[3];      // HLG: luminance row of the source primaries
  float tm_k;       // HDR: x7 * 2^y7
  float thr[256];   // encode: code k+1 starts at linear thr[k]
  struct { float t; int32_t k; } enc[4097]; // bucket [i/4096, (i+1)/4096): code k, k+1 from t on
  uint8_t lut8[256];
} RcState;

// AGTM RWTMO control points for frames without HDR metadata (x, log2 gain, slope)
static const double kRcTm[8][3] = {
  {1.0, -1.0, 0.0},
  {1.2392578125, -1.0712890625, -0.439697265625},
  {1.5859375, -1.2353515625, -0.47802734375},
  {2.0390625, -1.44140625, -0.42529296875},
  {2.599609375, -1.6611328125, -0.359619140625},
  {3.267578125, -1.8798828125, -0.30126953125},
  {4.04296875, -2.09375, -0.253662109375},
  {4.92578125, -2.30078125, -0.2158203125},
};

static double rc_srgb_dec(double v) {
  return v <= 0.04045 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4);
}

static double rc_curve_dec(int curve, double v) {
  switch (curve) {
  case RC_CURVE_LINEAR: return v;
  case RC_CURVE_G22: return pow(v, 2.2);
  case RC_CURVE_G28: return pow(v, 2.8);
  case RC_CURVE_PQ: {
    const double m1 = 2610.0 / 16384, m2 = 2523.0 / 4096 * 128;
    const double c1 = 3424.0 / 4096, c2 = 2413.0 / 4096 * 32, c3 = 2392.0 / 4096 * 32;
    double p = pow(v, 1.0 / m2), n = p - c1;
    return pow((n > 0 ? n : 0) / (c2 - c3 * p), 1.0 / m1) * 10000.0 / 203.0;
  }
  case RC_CURVE_HLG:
    return v <= 0.5 ? v * v / 3 : (exp((v - 0.55991073) / 0.17883277) + 0.28466892) / 12;
  default: return rc_srgb_dec(v);
  }
}

static void rc_inv3(const double a[9], double o[9]) {
  double det = a[0] * (a[4] * a[8] - a[5] * a[7]) - a[1] * (a[3] * a[8] - a[5] * a[6]) +
               a[2] * (a[3] * a[7] - a[4] * a[6]);
  o[0] = (a[4] * a[8] - a[5] * a[7]) / det; o[1] = (a[2] * a[7] - a[1] * a[8]) / det;
  o[2] = (a[1] * a[5] - a[2] * a[4]) / det; o[3] = (a[5] * a[6] - a[3] * a[8]) / det;
  o[4] = (a[0] * a[8] - a[2] * a[6]) / det; o[5] = (a[2] * a[3] - a[0] * a[5]) / det;
  o[6] = (a[3] * a[7] - a[4] * a[6]) / det; o[7] = (a[1] * a[6] - a[0] * a[7]) / det;
  o[8] = (a[0] * a[4] - a[1] * a[3]) / det;
}

// RGB -> XYZ for D65 primaries; returns 0 when the primaries are unknown or not D65.
static int rc_npm(enum AVColorPrimaries p, double o[9]) {
  const AVColorPrimariesDesc *d = av_csp_primaries_desc_from_id(p);
  if (!d || av_cmp_q(d->wp.x, av_make_q(3127, 10000)) || av_cmp_q(d->wp.y, av_make_q(3290, 10000)))
    return 0;
  const AVCIExy *c[3] = {&d->prim.r, &d->prim.g, &d->prim.b};
  double P[9], inv[9], W[3] = {0.3127 / 0.3290, 1.0, (1 - 0.3127 - 0.3290) / 0.3290};
  for (int i = 0; i < 3; i++) {
    double x = av_q2d(c[i]->x), y = av_q2d(c[i]->y);
    P[i] = x / y; P[3 + i] = 1.0; P[6 + i] = (1 - x - y) / y;
  }
  rc_inv3(P, inv);
  for (int i = 0; i < 3; i++) {
    double s = inv[i * 3] * W[0] + inv[i * 3 + 1] * W[1] + inv[i * 3 + 2] * W[2];
    for (int r = 0; r < 3; r++) o[r * 3 + i] = P[r * 3 + i] * s;
  }
  return 1;
}

// out = inv(npm(dst)) * npm(src), as float
static void rc_gamut(enum AVColorPrimaries src, enum AVColorPrimaries dst, float out[9],
                     double ky[3]) {
  double s[9], d[9], di[9];
  rc_npm(src, s);
  rc_npm(dst, d);
  rc_inv3(d, di);
  for (int r = 0; r < 3; r++)
    for (int c = 0; c < 3; c++)
      out[r * 3 + c] = (float)(di[r * 3] * s[c] + di[r * 3 + 1] * s[3 + c] + di[r * 3 + 2] * s[6 + c]);
  if (ky) for (int c = 0; c < 3; c++) ky[c] = s[3 + c];
}

// round(sRGB_encode(l) * 255), exact: a bucket is narrower than any code, so it holds at most
// one code boundary.
static inline uint8_t rc_enc(const RcState *t, float l) {
  l = l > 0.0f ? (l < 1.0f ? l : 1.0f) : 0.0f; // also maps NaN to 0
  int i = (int)(l * 4096.0f);
  return (uint8_t)(t->enc[i].k + (l >= t->enc[i].t));
}

// Colour tags -> class (RC_IDENTITY ...). Returns the `yuv` of the RcMatrixRow for YUV sources.
static int rc_setup(RcState *t, int pri, int trc, int mat, int range, int target_p3) {
  int missing = pri == AVCOL_PRI_RESERVED0 || pri == AVCOL_PRI_UNSPECIFIED ||
                pri == AVCOL_PRI_RESERVED || trc == AVCOL_TRC_RESERVED0 ||
                trc == AVCOL_TRC_UNSPECIFIED || trc == AVCOL_TRC_RESERVED ||
                mat == AVCOL_SPC_UNSPECIFIED || mat == AVCOL_SPC_RESERVED ||
                range == AVCOL_RANGE_UNSPECIFIED;
  int curve = RC_CURVE_SRGB;
  switch (trc) {
  case AVCOL_TRC_LINEAR: curve = RC_CURVE_LINEAR; break;
  case AVCOL_TRC_GAMMA22: curve = RC_CURVE_G22; break;
  case AVCOL_TRC_GAMMA28: curve = RC_CURVE_G28; break;
  case AVCOL_TRC_SMPTE2084: curve = RC_CURVE_PQ; break;
  case AVCOL_TRC_ARIB_STD_B67: curve = RC_CURVE_HLG; break;
  case AVCOL_TRC_BT709: case AVCOL_TRC_SMPTE170M: case AVCOL_TRC_SMPTE240M:
  case AVCOL_TRC_IEC61966_2_1: case AVCOL_TRC_BT2020_10: case AVCOL_TRC_BT2020_12: break;
  default: missing = 1; // log, log-sqrt, iec61966-2-4, bt1361, smpte428: drawn as sRGB
  }
  enum AVColorPrimaries gamut = (enum AVColorPrimaries)pri, dst = target_p3 ? AVCOL_PRI_SMPTE432 : AVCOL_PRI_BT709;
  double tmp[9];
  if (gamut == AVCOL_PRI_SMPTE170M || gamut == AVCOL_PRI_SMPTE240M) gamut = AVCOL_PRI_BT709;
  if (missing || !rc_npm(gamut, tmp)) { curve = RC_CURVE_SRGB; gamut = AVCOL_PRI_BT709; }
  t->curve = curve;

  int full = range == AVCOL_RANGE_JPEG, yuv = 0;
  if (mat == AVCOL_SPC_BT709) yuv = full ? 3 : 2;
  else if (mat == AVCOL_SPC_BT470BG || mat == AVCOL_SPC_SMPTE170M) yuv = full ? 1 : 0;
  else if (mat == AVCOL_SPC_BT2020_NCL) yuv = full ? 5 : 4;

  if (curve == RC_CURVE_SRGB && gamut == dst) { t->cls = RC_IDENTITY; return yuv; }
  for (int i = 0; i < 256; i++) t->dec[i] = (float)rc_curve_dec(curve, i / 255.0);
  for (int k = 0; k < 255; k++) t->thr[k] = (float)rc_srgb_dec((k + 0.5) / 255.0);
  t->thr[255] = 2.0f;
  for (int i = 0, k = 0; i <= 4096; i++) {
    while (k < 255 && t->thr[k] <= (float)i / 4096.0f) k++;
    t->enc[i].k = k;
    t->enc[i].t = t->thr[k];
  }
  if (curve == RC_CURVE_PQ || curve == RC_CURVE_HLG) {
    double ky[3];
    t->cls = curve == RC_CURVE_PQ ? RC_PQ : RC_HLG;
    rc_gamut(gamut, AVCOL_PRI_BT2020, t->m, ky);
    rc_gamut(AVCOL_PRI_BT2020, dst, t->m2, NULL);
    for (int c = 0; c < 3; c++) t->ky[c] = (float)ky[c];
    t->tm_k = (float)(kRcTm[7][0] * exp2(kRcTm[7][1]));
  } else if (gamut == dst) {
    t->cls = RC_LUT8;
    for (int i = 0; i < 256; i++) t->lut8[i] = rc_enc(t, t->dec[i]);
  } else {
    t->cls = RC_MATRIX;
    rc_gamut(gamut, dst, t->m, NULL);
  }
  return yuv;
}

static inline float rc_tm_gain(const RcState *t, float x) {
  if (x <= 1.0f) return 0.5f;
  if (x >= (float)kRcTm[7][0]) return t->tm_k / x;
  int i = 0;
  while (x > (float)kRcTm[i + 1][0]) i++;
  float xa = (float)kRcTm[i][0], ya = (float)kRcTm[i][1], ma = (float)kRcTm[i][2];
  float xb = (float)kRcTm[i + 1][0], yb = (float)kRcTm[i + 1][1], mb = (float)kRcTm[i + 1][2];
  float h = xb - xa, s = (x - xa) / h;
  float c3 = 2 * ya + ma * h - 2 * yb + mb * h, c2 = -3 * ya + 3 * yb - 2 * ma * h - mb * h;
  return exp2f(((c3 * s + c2) * s + ma * h) * s + ya);
}

// Colour stage, in place on n pixels of 8-bit R'G'B'A (ri/bi = byte index of R and B).
// Coefficients are copied to locals: stores through uint8_t * may alias *t.
static av_always_inline void rc_color_row(const RcState *t, uint8_t *p, int n, int ri, int bi) {
  const float *dec = t->dec;
  const float a0 = t->m[0], a1 = t->m[1], a2 = t->m[2], a3 = t->m[3], a4 = t->m[4],
              a5 = t->m[5], a6 = t->m[6], a7 = t->m[7], a8 = t->m[8];
  const float b0 = t->m2[0], b1 = t->m2[1], b2 = t->m2[2], b3 = t->m2[3], b4 = t->m2[4],
              b5 = t->m2[5], b6 = t->m2[6], b7 = t->m2[7], b8 = t->m2[8];
  const float k0 = t->ky[0], k1 = t->ky[1], k2 = t->ky[2];
  const int hlg = t->cls == RC_HLG;
  if (t->cls == RC_LUT8) {
    const uint8_t *lut = t->lut8;
    for (int i = 0; i < n; i++, p += 4) {
      uint8_t r = lut[p[0]], g = lut[p[1]], b = lut[p[2]];
      p[0] = r; p[1] = g; p[2] = b;
    }
  } else if (t->cls == RC_MATRIX) {
    for (int i = 0; i < n; i++, p += 4) {
      float r = dec[p[ri]], g = dec[p[1]], b = dec[p[bi]];
      uint8_t R = rc_enc(t, a0 * r + a1 * g + a2 * b);
      uint8_t G = rc_enc(t, a3 * r + a4 * g + a5 * b);
      uint8_t B = rc_enc(t, a6 * r + a7 * g + a8 * b);
      p[ri] = R; p[1] = G; p[bi] = B;
    }
  } else { // PQ / HLG: tone map in BT.2020
    for (int i = 0; i < n; i++, p += 4) {
      float r = dec[p[ri]], g = dec[p[1]], b = dec[p[bi]];
      if (hlg) { // OOTF, gamma 1.2, Lw 1000, 1.0 = 203 nits
        float ys = k0 * r + k1 * g + k2 * b;
        float k = ys > 0.0f ? powf(ys, 0.2f) * (1000.0f / 203.0f) : 0.0f;
        r *= k; g *= k; b *= k;
      }
      float R = a0 * r + a1 * g + a2 * b, G = a3 * r + a4 * g + a5 * b, B = a6 * r + a7 * g + a8 * b;
      float x = R > G ? R : G, s = rc_tm_gain(t, x > B ? x : B);
      R *= s; G *= s; B *= s;
      uint8_t oR = rc_enc(t, b0 * R + b1 * G + b2 * B);
      uint8_t oG = rc_enc(t, b3 * R + b4 * G + b5 * B);
      uint8_t oB = rc_enc(t, b6 * R + b7 * G + b8 * B);
      p[ri] = oR; p[1] = oG; p[bi] = oB;
    }
  }
}

/* Alpha path for copies that are not an identity copy. Chrome
 * draws the frame as a premultiplied 8-bit image, then Skia's float32 raster pipeline writes
 * the unpremultiplied copy:
 *   RC_PM_RGB  RGBA/BGRA source  c' = (c * a + 127) / 255   (SkSwizzler premultiply)
 *   RC_PM_YUV  YUV with alpha    c' = (c * a + 255) >> 8    (libyuv ARGBAttenuate)
 *   RC_PM_X    RGBX/BGRX source  c' = c, with the X byte as alpha (an opaque image)
 * v = c' / 255. Premultiplied sources divide v by A = a / 255 before the colour stage and
 * multiply by A after it. Then clamp to [0, 1], divide by A (A == 0 gives 0), x255, round
 * half to even. Only pixels with alpha (or X) below 255 come here. */
enum { RC_PM_NONE, RC_PM_RGB, RC_PM_YUV, RC_PM_X };

// Per-call alpha path tables, one row per alpha value, filled on first use.
typedef struct RcAlpha {
  int pm;
  uint8_t ready[256];
  uint8_t *out; // no colour change: out[a * 256 + c] is the output byte for R, G and B
  float *lin;   // colour change, premultiplied source: lin[a * 256 + c'] = decode(v / A)
} RcAlpha;

static inline int rc_premul(int pm, int c, int a) {
  return pm == RC_PM_RGB ? (c * a + 127) / 255 : pm == RC_PM_YUV ? (c * a + 255) >> 8 : c;
}

// Skia: v * (1 / A) (0 when A == 0), clamp to [0, 1], x255, round half to even.
static inline uint8_t rc_unpremul(float v, int a) {
  v *= a ? 1.0f / ((float)a * (1.0f / 255.0f)) : 0.0f;
  return (uint8_t)lrintf((v < 1.0f ? v : 1.0f) * 255.0f);
}

static void rc_alpha_fill(const RcState *t, RcAlpha *al, int a) {
  if (al->out) {
    for (int c = 0; c < 256; c++)
      al->out[a * 256 + c] = rc_unpremul((float)rc_premul(al->pm, c, a) * (1.0f / 255.0f), a);
  } else if (al->lin) { // c' <= a
    const float s = a ? 1.0f / ((float)a * (1.0f / 255.0f)) : 0.0f;
    for (int c = 0; c <= a; c++)
      al->lin[a * 256 + c] = (float)rc_curve_dec(t->curve, (float)c * (1.0f / 255.0f) * s);
  }
  al->ready[a] = 1;
}

// The colour stage of rc_color_row on linear values (class LUT8 has none).
static av_always_inline void rc_color_lin(const RcState *t, float l[3]) {
  const float *m = t->m, *n = t->m2;
  if (t->cls == RC_LUT8) return;
  if (t->cls == RC_HLG) {
    float ys = t->ky[0] * l[0] + t->ky[1] * l[1] + t->ky[2] * l[2];
    float k = ys > 0.0f ? powf(ys, 0.2f) * (1000.0f / 203.0f) : 0.0f;
    for (int i = 0; i < 3; i++) l[i] *= k;
  }
  float R = m[0] * l[0] + m[1] * l[1] + m[2] * l[2];
  float G = m[3] * l[0] + m[4] * l[1] + m[5] * l[2];
  float B = m[6] * l[0] + m[7] * l[1] + m[8] * l[2];
  if (t->cls != RC_MATRIX) { // PQ / HLG: tone map, then BT.2020 -> target
    float x = R > G ? R : G, s = rc_tm_gain(t, x > B ? x : B);
    R *= s; G *= s; B *= s;
    l[0] = n[0] * R + n[1] * G + n[2] * B;
    l[1] = n[3] * R + n[4] * G + n[5] * B;
    l[2] = n[6] * R + n[7] * G + n[8] * B;
  } else {
    l[0] = R; l[1] = G; l[2] = B;
  }
}

// RGBX/BGRX source with a colour change: colour stage on c / 255, then the encoded value is
// divided by A.
static void rc_alpha_x(const RcState *t, uint8_t *p, int ri, int bi) {
  const int at[3] = {ri, 1, bi};
  float l[3] = {t->dec[p[ri]], t->dec[p[1]], t->dec[p[bi]]};
  rc_color_lin(t, l);
  for (int i = 0; i < 3; i++) {
    float e = l[i] > 0.0f ? (l[i] < 1.0f ? l[i] : 1.0f) : 0.0f;
    e = e <= 0.0031308f ? 12.92f * e : 1.055f * powf(e, 1.0f / 2.4f) - 0.055f;
    p[at[i]] = rc_unpremul(e, p[3]);
  }
}

// Pixels from i up to the next alpha 255 (or n) take the alpha path; returns where it stopped.
static av_always_inline int rc_alpha_run(const RcState *t, RcAlpha *al, uint8_t *o, int i, int n,
                                         int ri, int bi) {
  for (; i < n && o[4 * i + 3] != 255; i++) {
    uint8_t *p = o + 4 * i;
    const int a = p[3], pm = al->pm;
    if (!al->ready[a]) rc_alpha_fill(t, al, a);
    if (al->out) {
      const uint8_t *row = al->out + a * 256;
      p[0] = row[p[0]]; p[1] = row[p[1]]; p[2] = row[p[2]];
    } else if (al->lin) {
      // v / A, colour stage, x A. The x A, clamp and / A that follow move the value by about
      // 1e-7, so it is encoded directly (within 1 of Chrome, like the opaque path).
      const float *row = al->lin + a * 256;
      float l[3] = {row[rc_premul(pm, p[ri], a)], row[rc_premul(pm, p[1], a)],
                    row[rc_premul(pm, p[bi], a)]};
      rc_color_lin(t, l);
      p[ri] = rc_enc(t, l[0]); p[1] = rc_enc(t, l[1]); p[bi] = rc_enc(t, l[2]);
    } else {
      rc_alpha_x(t, p, ri, bi);
    }
  }
  return i;
}

// Length of the leading run of pixels whose alpha (or X) byte is 255 (16 at a time first).
static av_always_inline int rc_opaque_run(const uint8_t *p, int n) {
  static const uint8_t ab[8] = {0, 0, 0, 255, 0, 0, 0, 255};
  uint64_t m, w[8];
  int i = 0;
  memcpy(&m, ab, 8);
  for (; i + 16 <= n; i += 16) {
    uint64_t v = m;
    memcpy(w, p + 4 * i, 64);
    for (int k = 0; k < 8; k++) v &= w[k];
    if (v != m) break;
  }
  while (i < n && p[4 * i + 3] == 255) i++;
  return i;
}

#define RC_CHUNK 256
// Stage 1 for a chunk: 16-bit expanded luma + 8-bit chroma/alpha, a chroma sample for every
// (1 << hs)th pixel (libyuv YuvPixel / YuvPixel10_16 input stage).
static av_always_inline void rc_yuv_stage(const uint8_t *ys, const uint8_t *us, const uint8_t *vs,
                                          const uint8_t *as, int n, int nc, int cstep, int depth,
                                          int shift, uint16_t *y16, uint8_t *cu, uint8_t *cv,
                                          uint8_t *a8) {
  if (depth == 8) {
    for (int i = 0; i < n; i++) y16[i] = (uint16_t)(ys[i] * 0x0101);
    for (int j = 0; j < nc; j++) { cu[j] = us[j * cstep]; cv[j] = vs[j * cstep]; }
    if (as) memcpy(a8, as, (size_t)n);
    return;
  }
  const uint16_t *y2 = (const uint16_t *)ys, *u2 = (const uint16_t *)us, *v2 = (const uint16_t *)vs;
  const uint32_t mx = (1u << depth) - 1; // out-of-range samples saturate, like chroma below
  for (int i = 0; i < n; i++) {
    uint32_t v = (uint32_t)(y2[i] >> shift);
    v = v > mx ? mx : v;
    y16[i] = (uint16_t)((v << (16 - depth)) | (v >> (2 * depth - 16)));
  }
  for (int j = 0; j < nc; j++) {
    int u = (u2[j * cstep] >> shift) >> (depth - 8), v = (v2[j * cstep] >> shift) >> (depth - 8);
    cu[j] = (uint8_t)(u > 255 ? 255 : u); cv[j] = (uint8_t)(v > 255 ? 255 : v);
  }
  if (as)
    for (int i = 0; i < n; i++) {
      uint32_t a = (uint32_t)(((const uint16_t *)as)[i] >> shift);
      a8[i] = (uint8_t)((a > mx ? mx : a) >> (depth - 8));
    }
}

// Stage 2 for a chunk gives every pixel the chroma sample nearest to it, stage 3 is the matrix.
static av_always_inline void rc_yuv_row(const uint8_t *ys, const uint8_t *us, const uint8_t *vs,
                                        const uint8_t *as, uint8_t *o, int n, int xo, int hs,
                                        int cstep, int depth, int shift, RcMatrixRow matrix, int yuv,
                                        int bgr) {
  uint16_t y16[RC_CHUNK], u2[RC_CHUNK / 2 + 1], v2[RC_CHUNK / 2 + 1];
  uint8_t cu[RC_CHUNK + 1], cv[RC_CHUNK + 1], u8[RC_CHUNK], v8[RC_CHUNK], a8[RC_CHUNK];
  int bps = depth > 8 ? 2 : 1;
  if (!as) memset(a8, 255, sizeof(a8));
  for (int i = 0; i < n; i += RC_CHUNK) { // chunks start at even pixels, so chroma stays aligned
    int m = n - i < RC_CHUNK ? n - i : RC_CHUNK, c = ((i + xo) >> hs) * cstep * bps;
    int nc = ((m - 1 + xo) >> hs) + 1;
    const uint8_t *u = cu, *v = cv;
    rc_yuv_stage(ys + i * bps, us + c, vs + c, as ? as + i * bps : NULL, m, nc, cstep, depth, shift,
                 y16, cu, cv, a8);
    if (hs == 1) { // both bytes of a word: compilers make vectors of this, not of two bytes
      for (int j = 0; j < nc; j++) {
        u2[j] = (uint16_t)(cu[j] * 0x0101); v2[j] = (uint16_t)(cv[j] * 0x0101);
      }
      u = (const uint8_t *)u2 + xo; v = (const uint8_t *)v2 + xo;
    } else if (hs > 1) {
      for (int j = 0; j < m; j++) { u8[j] = cu[(j + xo) >> hs]; v8[j] = cv[(j + xo) >> hs]; }
      u = u8; v = v8;
    }
    matrix(y16, u, v, a8, o + 4 * i, m, yuv, bgr);
  }
}

static av_always_inline void rc_rgb_row(const uint8_t *s, uint8_t *o, int n,
                                        int step, int sr, int sg, int sb, int sa, int ri, int bi) {
  for (int i = 0; i < n; i++, s += step, o += 4) {
    o[ri] = s[sr]; o[1] = s[sg]; o[bi] = s[sb]; o[3] = sa >= 0 ? s[sa] : 255;
  }
}

// The G, B and R planes of decoded RGB video. More than 8 bits go to the nearest value.
static av_always_inline void rc_gbr_row(const uint8_t *g, const uint8_t *b, const uint8_t *r,
                                        uint8_t *o, int n, int depth, int ri, int bi) {
  if (depth == 8) {
    for (int i = 0; i < n; i++, o += 4) {
      o[ri] = r[i]; o[1] = g[i]; o[bi] = b[i]; o[3] = 255;
    }
    return;
  }
  const uint16_t *g2 = (const uint16_t *)g, *b2 = (const uint16_t *)b, *r2 = (const uint16_t *)r;
  const uint32_t mx = (1u << depth) - 1;
#define RC_TO_8(v) ((uint8_t)((FFMIN((v), mx) * 255 + mx / 2) / mx))
  for (int i = 0; i < n; i++, o += 4) {
    o[ri] = RC_TO_8(r2[i]); o[1] = RC_TO_8(g2[i]); o[bi] = RC_TO_8(b2[i]); o[3] = 255;
  }
#undef RC_TO_8
}

// Front end for one row: source -> 8-bit R'G'B'A in destination byte order.
static av_always_inline void rc_front_row(const AVFrame *f, const AVPixFmtDescriptor *d, int x,
                                          int y, int n, RcMatrixRow matrix, int yuv, uint8_t *o,
                                          int ri, int bi) {
  if (d->flags & AV_PIX_FMT_FLAG_PLANAR && d->flags & AV_PIX_FMT_FLAG_RGB) {
    const uint8_t *s[3];
    for (int c = 0; c < 3; c++) {
      int p = d->comp[c].plane;
      s[p] = f->data[p] + (ptrdiff_t)y * f->linesize[p] + (ptrdiff_t)x * d->comp[c].step;
    }
    int depth = d->comp[0].depth;
    if (depth == 8) rc_gbr_row(s[0], s[1], s[2], o, n, 8, ri, bi);
    else if (depth == 10) rc_gbr_row(s[0], s[1], s[2], o, n, 10, ri, bi);
    else rc_gbr_row(s[0], s[1], s[2], o, n, 12, ri, bi);
    return;
  }
  if (d->flags & AV_PIX_FMT_FLAG_RGB) {
    const uint8_t *s = f->data[0] + (ptrdiff_t)y * f->linesize[0];
    int step = d->comp[0].step, sa = d->nb_components == 4 ? d->comp[3].offset : -1;
    int sr = d->comp[0].offset, sg = d->comp[1].offset, sb = d->comp[2].offset;
    s += (ptrdiff_t)x * step;
    if (step == 4 && sa >= 0 && sr == ri && sb == bi && sg == 1 && sa == 3)
      memcpy(o, s, (size_t)n * 4);
    else if (step == 4 && sr == 2 && sg == 1 && sb == 0 && sa == 3 && ri == 0)
      rc_rgb_row(s, o, n, 4, 2, 1, 0, 3, 0, 2); // BGRA -> RGBA
    else if (step == 4 && sr == 0 && sg == 1 && sb == 2 && sa == 3 && ri == 2)
      rc_rgb_row(s, o, n, 4, 0, 1, 2, 3, 2, 0); // RGBA -> BGRA
    else
      rc_rgb_row(s, o, n, step, sr, sg, sb, sa, ri, bi);
    return;
  }
  int hs = d->log2_chroma_w, vs = d->log2_chroma_h, depth = d->comp[0].depth;
  int cstep = d->comp[1].step / (depth > 8 ? 2 : 1), cy = y >> vs, cx = x >> hs;
  const uint8_t *p[4] = {0};
  for (int c = 0; c < 4 && c < d->nb_components; c++) {
    int py = c == 1 || c == 2 ? cy : y, px = c == 1 || c == 2 ? cx * d->comp[c].step : x * d->comp[c].step;
    p[c] = f->data[d->comp[c].plane] + (ptrdiff_t)py * f->linesize[d->comp[c].plane] + px + d->comp[c].offset;
  }
  const uint8_t *a = d->nb_components == 4 ? p[3] : NULL;
  int xo = x & ((1 << hs) - 1), sh = d->comp[0].shift;
  if (depth == 8 && hs == 1 && cstep == 1) rc_yuv_row(p[0], p[1], p[2], a, o, n, xo, 1, 1, 8, 0, matrix, yuv, ri == 2);
  else if (depth == 8 && hs == 1 && cstep == 2) rc_yuv_row(p[0], p[1], p[2], a, o, n, xo, 1, 2, 8, 0, matrix, yuv, ri == 2);
  else if (depth == 8 && hs == 0 && cstep == 1) rc_yuv_row(p[0], p[1], p[2], a, o, n, 0, 0, 1, 8, 0, matrix, yuv, ri == 2);
  else if (depth == 8) rc_yuv_row(p[0], p[1], p[2], a, o, n, xo, hs, cstep, 8, 0, matrix, yuv, ri == 2);
  else if (depth == 10 && hs == 1 && cstep == 1) rc_yuv_row(p[0], p[1], p[2], a, o, n, xo, 1, 1, 10, 0, matrix, yuv, ri == 2);
  else rc_yuv_row(p[0], p[1], p[2], a, o, n, xo, hs, cstep, depth, sh, matrix, yuv, ri == 2);
}

// ri/bi are literals at both call sites so every row loop is specialised per byte order.
static av_always_inline void rc_rows(const RcState *t, const AVFrame *f, const AVPixFmtDescriptor *d,
                                     int x, int y, int w, int h, RcMatrixRow matrix, int yuv,
                                     RcAlpha *al, uint8_t *dst, ptrdiff_t dst_stride, int ri, int bi) {
  for (int r = 0; r < h; r++) {
    uint8_t *o = dst + (ptrdiff_t)r * dst_stride;
    rc_front_row(f, d, x, y + r, w, matrix, yuv, o, ri, bi);
    if (!al->pm) {
      if (t->cls != RC_IDENTITY) rc_color_row(t, o, w, ri, bi);
      continue;
    }
    // runs with alpha 255 take the colour stage as is; other pixels take the alpha path
    for (int i = 0; i < w;) {
      int j = i + rc_opaque_run(o + 4 * i, w - i);
      if (j > i && t->cls != RC_IDENTITY) rc_color_row(t, o + 4 * i, j - i, ri, bi);
      i = rc_alpha_run(t, al, o, j, w, ri, bi);
    }
  }
}

// Planar/semi-planar YUV (8..16 bit LE, 1-byte or 2-byte samples), packed 8-bit RGB, or the planes
// of decoded RGB video (gbrp, gbrp10, gbrp12): all that a VideoFrame can hold.
static int rc_readable(const AVPixFmtDescriptor *d) {
  if (d->flags & (AV_PIX_FMT_FLAG_BE | AV_PIX_FMT_FLAG_PAL | AV_PIX_FMT_FLAG_HWACCEL |
                  AV_PIX_FMT_FLAG_BITSTREAM | AV_PIX_FMT_FLAG_FLOAT | AV_PIX_FMT_FLAG_BAYER))
    return 0;
  int depth = d->comp[0].depth;
  if (d->flags & AV_PIX_FMT_FLAG_RGB && d->flags & AV_PIX_FMT_FLAG_PLANAR)
    return d->nb_components == 3 && d->comp[0].shift == 0 && (depth == 8 || depth == 10 || depth == 12);
  if (d->flags & AV_PIX_FMT_FLAG_RGB)
    return depth == 8 && d->nb_components >= 3 && d->comp[0].plane == 0 &&
           (d->comp[0].step == 3 || d->comp[0].step == 4);
  if (d->nb_components < 3 || d->comp[0].plane != 0 || d->comp[1].plane == 0) return 0;
  return depth == 8 ? d->comp[0].step == 1 : d->comp[0].step == 2;
}

int ffframe_copy_rect_to_rgb(const AVFrame *src, int x, int y, int w, int h, int pri, int trc,
                             int mat, int range, int target_p3, int dst_bgr, int same_format,
                             int src_x, RcMatrixRow matrix, uint8_t *dst, ptrdiff_t dst_stride) {
  if (!src || !dst || x < 0 || y < 0 || w <= 0 || h <= 0 || x > src->width - w ||
      y > src->height - h || dst_stride < (ptrdiff_t)w * 4)
    return AVERROR(EINVAL);
  if (pri < 0) pri = src->color_primaries;
  if (trc < 0) trc = src->color_trc;
  if (mat < 0) mat = src->colorspace;
  if (range < 0) range = src->color_range;
  const AVPixFmtDescriptor *d = av_pix_fmt_desc_get((enum AVPixelFormat)src->format);
  if (!d) return AVERROR(EINVAL);
  if (!rc_readable(d)) return AVERROR(ENOSYS);
  if (range == AVCOL_RANGE_UNSPECIFIED && (src->format == AV_PIX_FMT_YUVJ420P ||
      src->format == AV_PIX_FMT_YUVJ422P || src->format == AV_PIX_FMT_YUVJ444P))
    range = AVCOL_RANGE_JPEG;
  RcState *t = av_mallocz(sizeof(*t)); // ~37 KB: kept off the (blocking pool) thread stack
  if (!t) return AVERROR(ENOMEM);
  int ret = 0;
  int yuv = rc_setup(t, pri, trc, mat, range, target_p3);
  RcAlpha al = {0};
  // Chrome copies the bytes as they are only when the format and the colour space are both
  // unchanged. Other copies take its alpha path, except an RGBX/BGRX frame drawn to BGRA/BGRX
  // without a colour change (Skia's memcpy blit of an opaque N32 image).
  if (!same_format || t->cls != RC_IDENTITY) {
    if (src_x) al.pm = t->cls != RC_IDENTITY || !dst_bgr ? RC_PM_X : RC_PM_NONE;
    else if (d->nb_components == 4) al.pm = d->flags & AV_PIX_FMT_FLAG_RGB ? RC_PM_RGB : RC_PM_YUV;
  }
  if (al.pm && t->cls == RC_IDENTITY) {
    if (!(al.out = av_malloc(256 * 256))) ret = AVERROR(ENOMEM);
  } else if (al.pm && al.pm != RC_PM_X) {
    if (!(al.lin = av_malloc(256 * 256 * sizeof(float)))) ret = AVERROR(ENOMEM);
  }
  if (ret < 0) goto end;
  if (!dst_bgr) rc_rows(t, src, d, x, y, w, h, matrix, yuv, &al, dst, dst_stride, 0, 2);
  else rc_rows(t, src, d, x, y, w, h, matrix, yuv, &al, dst, dst_stride, 2, 0);
end:
  av_free(al.out);
  av_free(al.lin);
  av_free(t);
  return ret;
}

/* ============================================================================
 * Decoded frames whose AVPixelFormat has no WebCodecs equivalent
 * (src/webcodecs/decoded_frame.rs picks the target format)
 * ============================================================================ */

// Descriptor facts: out = {flags, nb_components, log2_chroma_w, log2_chroma_h, depth of comp 0}.
int ffpixfmt_describe(int fmt, int *out) {
  const AVPixFmtDescriptor *d = av_pix_fmt_desc_get((enum AVPixelFormat)fmt);
  if (!d || !out) return AVERROR(EINVAL);
  out[0] = (int)d->flags;
  out[1] = d->nb_components;
  out[2] = d->log2_chroma_w;
  out[3] = d->log2_chroma_h;
  out[4] = d->comp[0].depth;
  return 0;
}

// 1 when a palette frame has an entry that is not fully opaque.
int ffframe_palette_has_alpha(const AVFrame *f) {
  const AVPixFmtDescriptor *d = f ? av_pix_fmt_desc_get((enum AVPixelFormat)f->format) : NULL;
  if (!d || !(d->flags & AV_PIX_FMT_FLAG_PAL) || !f->data[1]) return 0;
  const uint32_t *pal = (const uint32_t *)f->data[1];
  for (int i = 0; i < AVPALETTE_COUNT; i++)
    if ((pal[i] >> 24) != 0xFF) return 1;
  return 0;
}

// Convert all of src into dst, which has its own format and buffers, and src's size. Gray and
// YUV samples keep their range (unspecified_full picks it when src has no range tag); YUV <-> RGB
// uses src's matrix. dst gets src's props; an RGB dst is tagged RGB matrix, full range, and a
// YUV dst made from a full-range source is tagged full range.
int ffframe_convert_decoded(const AVFrame *src, AVFrame *dst, int unspecified_full) {
  if (!src || !dst || src->width <= 0 || src->height <= 0 || dst->width != src->width ||
      dst->height != src->height)
    return AVERROR(EINVAL);
  const AVPixFmtDescriptor *dd = av_pix_fmt_desc_get((enum AVPixelFormat)dst->format);
  if (!dd || !sws_isSupportedInput((enum AVPixelFormat)src->format) ||
      !sws_isSupportedOutput((enum AVPixelFormat)dst->format))
    return AVERROR(ENOSYS);
  int f = src->format;
  int full = src->color_range == AVCOL_RANGE_JPEG ||
             (src->color_range != AVCOL_RANGE_MPEG && unspecified_full) ||
             f == AV_PIX_FMT_YUVJ420P || f == AV_PIX_FMT_YUVJ422P || f == AV_PIX_FMT_YUVJ444P ||
             f == AV_PIX_FMT_YUVJ440P || f == AV_PIX_FMT_YUVJ411P;
  int mat = src->colorspace;
  int cs = mat == AVCOL_SPC_BT709 ? SWS_CS_ITU709
         : mat == AVCOL_SPC_BT2020_NCL || mat == AVCOL_SPC_BT2020_CL ? SWS_CS_BT2020
         : mat == AVCOL_SPC_SMPTE240M ? SWS_CS_SMPTE240M
         : mat == AVCOL_SPC_FCC ? SWS_CS_FCC
         : SWS_CS_DEFAULT;
  struct SwsContext *s = sws_getContext(src->width, src->height, (enum AVPixelFormat)f, dst->width,
                                        dst->height, (enum AVPixelFormat)dst->format,
                                        SWS_BILINEAR | SWS_ACCURATE_RND | SWS_FULL_CHR_H_INT, NULL,
                                        NULL, NULL);
  if (!s) return AVERROR(ENOMEM);
  sws_setColorspaceDetails(s, sws_getCoefficients(cs), full, sws_getCoefficients(cs), full, 0,
                           1 << 16, 1 << 16);
  int ret = sws_scale(s, (const uint8_t *const *)src->data, src->linesize, 0, src->height,
                      dst->data, dst->linesize);
  sws_freeContext(s);
  if (ret < 0) return ret;
  if (ret != dst->height) return AVERROR_EXTERNAL;
  ret = av_frame_copy_props(dst, src);
  if (ret < 0) return ret;
  if (dd->flags & AV_PIX_FMT_FLAG_RGB) {
    dst->colorspace = AVCOL_SPC_RGB;
    dst->color_range = AVCOL_RANGE_JPEG;
  } else if (full) {
    dst->color_range = AVCOL_RANGE_JPEG; // yuvj formats carry full range in the format itself
  }
  return 0;
}

// ============================================================================
// Encoder Properties
// ============================================================================

const char *ffcodec_get_name(const AVCodec *codec) {
  return codec->name;
}

int ffcodec_get_capabilities(const AVCodec *codec) {
  return codec->capabilities;
}

// 1 when the codec's private options include `name`. Works without a codec context.
int ffcodec_has_option(const AVCodec *codec, const char *name) {
  return codec->priv_class &&
         av_opt_find((void *)&codec->priv_class, name, NULL, 0, AV_OPT_SEARCH_FAKE_OBJ) != NULL;
}

// 1 when the encoder takes frames in `pix_fmt`, or does not say which formats it takes.
int ffcodec_supports_pix_fmt(const AVCodec *codec, int pix_fmt) {
  const void *configs = NULL;
  int count = 0;
  if (avcodec_get_supported_config(NULL, codec, AV_CODEC_CONFIG_PIX_FORMAT, 0, &configs, &count) < 0 ||
      !configs)
    return 1;
  const enum AVPixelFormat *formats = configs;
  for (int i = 0; i < count; i++)
    if (formats[i] == pix_fmt) return 1;
  return 0;
}

// The sample rates the encoder takes, and how many there are. None when it takes any, or does not
// say which.
int ffcodec_get_sample_rates(const AVCodec *codec, const int **rates) {
  const void *configs = NULL;
  int count = 0;
  if (avcodec_get_supported_config(NULL, codec, AV_CODEC_CONFIG_SAMPLE_RATE, 0, &configs, &count) < 0 ||
      !configs)
    return 0;
  *rates = configs;
  return count;
}

// Add a region of interest that covers the whole frame, with the given quantizer offset.
int ffframe_add_full_roi(AVFrame *frame, int offset_num, int offset_den) {
  AVFrameSideData *data = av_frame_new_side_data(frame, AV_FRAME_DATA_REGIONS_OF_INTEREST,
                                                 sizeof(AVRegionOfInterest));
  if (!data) return AVERROR(ENOMEM);
  AVRegionOfInterest *roi = (AVRegionOfInterest *)data->data;
  *roi = (AVRegionOfInterest){
      .self_size = sizeof(*roi),
      .bottom = frame->height,
      .right = frame->width,
      .qoffset = {offset_num, offset_den},
  };
  return 0;
}

// Set the crop fields to a rect of the frame, for av_frame_apply_cropping().
void ffframe_set_crop(AVFrame *frame, int x, int y, int width, int height) {
  frame->crop_left = x;
  frame->crop_top = y;
  frame->crop_right = frame->width - x - width;
  frame->crop_bottom = frame->height - y - height;
}

// The functions of libjxl's thread pool (jxl/thread_parallel_runner.h) that FFmpeg's libjxl decoder
// uses, for the pool in src/codec/jxl_threads.rs. They are hidden: on Linux, functions that Rust
// exports for C can be replaced by those of the same name in another library of the process, and an
// addon that loads the system's libvips brings libjxl's own ones along.
#if defined(__GNUC__) && !defined(_WIN32)
#define HIDDEN __attribute__((visibility("hidden")))
#else
#define HIDDEN
#endif

typedef int (*JxlInit)(void *opaque, size_t threads);
typedef void (*JxlFunction)(void *opaque, uint32_t task, size_t thread);

int webcodecs_jxl_threads_run(void *pool, void *opaque, JxlInit init, JxlFunction function,
                              uint32_t start, uint32_t end);
void *webcodecs_jxl_threads_create(size_t threads);
void webcodecs_jxl_threads_destroy(void *pool);

HIDDEN int JxlThreadParallelRunner(void *pool, void *opaque, JxlInit init, JxlFunction function,
                                   uint32_t start, uint32_t end) {
  return webcodecs_jxl_threads_run(pool, opaque, init, function, start, end);
}

// The memory manager is only for the few bytes of the pool itself, which come from Rust.
HIDDEN void *JxlThreadParallelRunnerCreate(const void *memory_manager, size_t threads) {
  (void)memory_manager;
  return webcodecs_jxl_threads_create(threads);
}

HIDDEN void JxlThreadParallelRunnerDestroy(void *pool) {
  webcodecs_jxl_threads_destroy(pool);
}

// ============================================================================
// FFmpeg Logging Trampoline (formats va_list in C to avoid Rust FFI va_list UB)
// ============================================================================

typedef void (*FfLogCallback)(int level, const char *msg, size_t len);

static FfLogCallback ff_log_cb = NULL;

static FfLogCallback ff_load_log_callback(void) {
#if defined(__GNUC__) || defined(__clang__)
  return __atomic_load_n(&ff_log_cb, __ATOMIC_ACQUIRE);
#else
  return ff_log_cb;
#endif
}

static void ff_store_log_callback(FfLogCallback cb) {
#if defined(__GNUC__) || defined(__clang__)
  __atomic_store_n(&ff_log_cb, cb, __ATOMIC_RELEASE);
#else
  ff_log_cb = cb;
#endif
}

static void ff_av_log_trampoline(void *ptr, int level, const char *fmt, va_list vl) {
  FfLogCallback cb = ff_load_log_callback();
  if (!cb || level > av_log_get_level()) {
    return;
  }
  char line_buf[1024];
  int print_prefix = 1;
  int len = av_log_format_line2(ptr, level, fmt, vl, line_buf, (int)sizeof(line_buf), &print_prefix);
  if (len <= 0) {
    return;
  }
  size_t out_len = (size_t)len < sizeof(line_buf) - 1 ? (size_t)len : sizeof(line_buf) - 1;
  cb(level, line_buf, out_len);
}

void ff_set_log_callback(FfLogCallback cb) {
  if (cb) {
    ff_store_log_callback(cb);
    av_log_set_callback(ff_av_log_trampoline);
  } else {
    av_log_set_callback(av_log_default_callback);
    ff_store_log_callback(NULL);
  }
}
