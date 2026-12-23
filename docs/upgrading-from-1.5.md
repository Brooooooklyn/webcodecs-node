# Upgrading from 1.5

This version does what the WebCodecs specification and Chrome do in many places where 1.5 did something else. Most programs run unchanged. This page lists what can make a difference, the changes that are most likely to matter first.

- [Configurations that are refused now](#configurations-that-are-refused-now)
- [Video encoding](#video-encoding)
- [Video decoding](#video-decoding)
- [VideoFrame](#videoframe)
- [Audio](#audio)
- [Images](#images)
- [Demuxers](#demuxers)
- [Muxers](#muxers)
- [Hardware acceleration](#hardware-acceleration)
- [Errors, events and lifetime](#errors-events-and-lifetime)

## Configurations that are refused now

`isConfigSupported()` answers `supported: false`, and `configure()` reports `NotSupportedError`, for what the encoder cannot do. 1.5 accepted these and did something else, or failed later.

| Configuration                                                              | Use instead                                                                                       |
| -------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| H.264 or H.265 with a size above the level, e.g. `avc1.42001E` at 1080p    | A higher level, e.g. `avc1.420028` or `avc1.640028`                                               |
| Odd width or height for H.264 and H.265                                    | Even sizes                                                                                        |
| `scalabilityMode` with spatial layers (`L2T1`, `S2T2`, ...)                | `L1T2` or `L1T3`. 1.5 only labelled the chunks; now the layers are real                           |
| `L1T2` and `L1T3` for H.264 and AV1, without the patched FFmpeg            | VP8 or VP9, or a build with the archives of [tools/build-ffmpeg](../tools/build-ffmpeg/README.md) |
| `bitrateMode: 'quantizer'` for VP8, and for AV1 without the patched FFmpeg | VP9, H.264 or H.265                                                                               |
| `alpha: 'keep'` for H.264 and AV1                                          | VP8, VP9 or H.265                                                                                 |
| Audio: HE-AAC encoding (`mp4a.40.5`, `mp4a.40.29`)                         | `mp4a.40.2`. 1.5 made AAC-LC and called it HE-AAC                                                 |
| Audio: `bitrateMode: 'constant'` for AAC, FLAC and ALAC                    | `'variable'`. It was ignored                                                                      |
| Malformed or impossible codec strings, e.g. with reserved values           |                                                                                                   |
| `new Mp4Muxer({ streaming })` without `fragmented: true`                   | Set both. The constructor throws                                                                  |

## Video encoding

- **Default bitrate**: 2 Mbit/s for 1280x720 at 30 fps, scaled by size and frame rate, at least 10 kbit/s. It was 5 Mbit/s for every size.
- **Default mode**: `bitrateMode` is `'variable'`. `'constant'` is a real constant bitrate now.
- **Key frames**: `latencyMode: 'realtime'` no longer makes every tenth frame a key frame. Ask for the ones you need with `encode(frame, { keyFrame: true })`.
- **`metadata.decoderConfig`** comes with the first key frame, and again when a new config changes it.
- **`configure()` on a running encoder** encodes the frames before it first. 1.5 dropped some. Changing only the bitrate or frame rate causes no key frame for H.264, and with the patched FFmpeg also not for most other codecs.
- **Delay**: with `latencyMode: 'realtime'` each chunk comes right after its frame. AV1 no longer keeps 35 frames, and VP9 no longer looks ahead in either mode.
- **Rate**: the software encoders follow the timestamps of the frames, not the configured `framerate`. Low bitrates for H.265 are met, with a lower quality; 1.5 stopped at a certain quality and went over the rate.
- **`visibleRect`** of a frame is respected: only that part is encoded.
- **Colours**: the colour space of the input is written into the stream. RGBA input is converted with BT.709 and tagged so.
- **`alphaSideData`** is the plain encoded alpha picture, as in Chrome, without the 8 bytes that Matroska puts before it. The muxers take both.
- The per-frame `quantizer` has an effect for H.264 and H.265 now.

## Video decoding

- **More frames**: `configure()` on a running decoder outputs all earlier frames first, and streams that reorder their pictures without saying so lose none. H.264 streams of that kind come out later; with `optimizeForLatency` they come at once, and may lose frames.
- **Less delay**: small videos are one frame late instead of four to six.
- **Alpha**: VP8 and VP9 chunks with `alphaSideData` give `I420A` frames (or `I422A`, `I444A`, `I420AP10`, ...).
- **Colours**: a stream that says nothing about its colours is BT.709, limited range, as in Chrome.
- **Key frames**: a first chunk marked `'key'` that is no key frame throws `DataError`.
- **VP9 superframes**: a chunk gives one frame, the last visible one.

## VideoFrame

- A YUV frame made without `colorSpace` is BT.709, limited range. It had no colour space, and was converted to RGB as BT.601.
- `transfer` is respected everywhere: the buffers in the list are detached.
- Overlapping planes in a `layout`, sizes and offsets out of range, and wrong types of arguments are `TypeError`s.

## Audio

- The codec options for Opus, AAC and FLAC have an effect. They were ignored, so your chunks may change if you set them.
- Opus takes every input sample rate; 44.1 kHz used to fail.
- Chunks follow each other without gaps from the first input after `configure()` or `flush()`, and nothing is lost at the end. A gap between two inputs does not make a gap between chunks.
- `metadata.decoderConfig` comes once after each `configure()`, no longer after every `flush()`.
- After `AudioDecoder.flush()`, the first output has the timestamp of the next chunk.
- Opus is decoded to `f32`, not `f32-planar`.
- Mono input for a stereo encoder is no longer 3 dB too quiet, and stereo input for a mono encoder is the mean of both.
- New: encoding of PCM, µ-law, A-law, Vorbis, ALAC and AC-3, decoding of the remaining PCM formats.

## Images

- `close()` cancels a `ReadableStream` that has not ended. `decode()`, `completed` and `tracks.ready` that are pending then reject with `AbortError`.
- A decoder that fails on its data cancels the stream too.

## Demuxers

- `load()` takes file names only. URLs and FFmpeg protocol strings such as `http://` or `concat:` do not work any more, for your security. Download the data and use `loadBuffer()`.
- Each demuxer reads its own container only: `Mp4Demuxer` refuses a WebM file. `WebMDemuxer` and `MkvDemuxer` both read WebM and MKV.
- Audio starts at a negative timestamp when the file says that the start is not to be heard (6.5 ms for Opus, 21.3 ms for AAC, 23 ms for MP3, at 48 kHz). Muxers write this, so audio and video stay together.
- `codec` in the configs is a full codec string (`avc1.64001f`), and video configs have a `colorSpace`.
- An error in the middle of a file is reported as an error, not as the end.
- `demux()` keeps the process alive until it ends, and an output callback may return a promise to slow it down.

## Muxers

- Chunks have to come in the order in which an encoder gives them out. A chunk whose time goes back further than its stream allows throws; 1.5 changed its time.
- The header is written when every track has its first chunk or a `description`, so `read()` returns nothing before that. A missing or wrong `description` is an error that names the track.
- A streaming muxer does not wait longer than 10 seconds of media for a track that has nothing.
- `finalize()` without any chunk throws for WebM, MKV and fragmented MP4.
- Fragmented MP4 output has a fragment about every second, not only at key frames.
- B-frames have the right times in WebM and MKV.

## Hardware acceleration

- `hardwareAcceleration: 'prefer-hardware'` tries every encoder of the platform and falls back to software. On Linux and Windows 1.5 always ended in software.
- `'no-preference'` uses hardware on macOS only.
- `getHardwareAccelerators()` lists `amf` as well, and `dxva2` is never the preferred one.
- `resetHardwareFallbackState()` also looks for devices that were missing before.

## Errors, events and lifetime

- Encoding errors are `OperationError`s, as in Chrome. Error messages contain FFmpeg's text only once.
- After `configure()` with an unsupported config, `state` is `'configured'` until the error callback runs. `reset()` cancels that error.
- Outputs arrive while a `flush()` is pending. In 1.5 all of them came when it ended, so a long `flush()` needed the memory for all frames.
- An exception in your output callback is an uncaught exception, and `flush()` resolves. In 1.5 `flush()` rejected with it.
- A codec that is not referenced any more is collected, also without `close()`. One that still has work finishes it first.
- `isConfigSupported()`, `ImageDecoder.decode()` and `ImageDecoder.isTypeSupported()` reject for every wrong argument; some made them throw.