# Changelog

Changes that users of `@napi-rs/webcodecs` can notice. For version 1.5.0 and older see the [releases on GitHub](https://github.com/Brooooooklyn/webcodecs-node/releases).

## 2.0.0

Most of the code behind the API is new. The classes and methods are the same, but in many places where 1.5.0 did something else, they now do what the WebCodecs specification says and what Chrome does. Most programs run unchanged.

The short version:

- **If you open files that other people give you, update soon.** In 1.5.0 a small crafted file could make the package read other media files on your machine, hang the process or take gigabytes of memory. See [Security and memory safety](#security-and-memory-safety).
- **WebM and MKV files with audio that 1.5.0 wrote are broken.** The audio has the wrong times, 48 times too long at 48 kHz and 44 times at 44.1 kHz. New files are right. The old ones have to be made again.
- **Before you update**, read [Breaking changes](#breaking-changes). These are the ones that you are most likely to meet:
  - An exception in an `output` callback ends the process, unless you handle it.
  - A `flush()` no longer makes the next frame a key frame, and `realtime` mode no longer makes every tenth frame one.
  - The default bitrate is 2 Mbit/s for 1280x720, not 5.
  - Audio from a demuxer can start before 0, and frames of phone videos can have width and height swapped.
  - Some configurations that 1.5.0 accepted are refused.
- **Codec strings mean what they say.** 10-bit, 12-bit, 4:2:2 and 4:4:4 video is really encoded. 1.5.0 wrote 8-bit 4:2:0 for these strings.
- **Speed changed in both directions.** In `realtime` mode VP8 takes a tenth of the CPU time, and AV1 at 640x360 takes milliseconds for a frame instead of two seconds. In the default mode, `quality`, VP9 takes about 3 times the CPU time of 1.5.0, and H.264 up to 1.5 times. See [Performance](#performance).

[Upgrading from 1.5](docs/upgrading-from-1.5.md) has more detail on what can break, and says what to use instead.

Contents: [Breaking changes](#breaking-changes) · [Specification and Chrome compatibility](#specification-and-chrome-compatibility) · [Performance](#performance) · [Added](#added) · [Fixed](#fixed) · [Security and memory safety](#security-and-memory-safety) · [Packages and licenses](#packages-and-licenses)

### Breaking changes

#### Configurations that are refused

`isConfigSupported()` answers `supported: false`, and `configure()` reports a `NotSupportedError`. 1.5.0 accepted most of these, and then did something else or failed later.

- **H.264 and H.265**: sizes above the level in the codec string, odd widths and heights, and H.265 below 16 pixels.
- **AV1** below 16x16 pixels on Windows x64.
- **`scalabilityMode`**: spatial layers (`L2T1`, `S2T2`, ...) for every codec, all layers for H.265, and all layers for AV1 on Windows x64.
- **`bitrateMode: 'quantizer'`**: VP8, and AV1 on Windows x64.
- **`alpha: 'keep'`**: H.264, AV1, VP9 profiles 1 to 3, H.265 in other profiles than Main and Main 10, and H.265 with `prefer-hardware`.
- **Codec strings** that are malformed. `VideoEncoder` also refuses those that contradict themselves (VP9 profile 0 with 10 bits) or name a profile that the encoders do not have (H.264 Extended, H.265 Main Still Picture).
- **`AudioEncoder`**: other kinds of AAC than AAC-LC, such as HE-AAC (`mp4a.40.5`), constant bitrate for AAC, FLAC and ALAC, and sample rates, channel counts and bitrates that a codec does not have, for example MP3 with 6 channels.
- **`AudioDecoder`**: `mp4a.40.3`, and `mp4a.40.34` (use `mp3`).
- **Audio** in both directions with more than 32 channels, or a sample rate outside 3000 to 768000 Hz. PCM worked with these in 1.5.0.
- **`VideoDecoder`**: a `description` for H.264 or H.265 that cannot be read.

#### Arguments, errors and events

- An exception in an `output` callback is an uncaught exception, which ends the process unless you handle `uncaughtException`. `flush()` resolves. In 1.5.0 `flush()` rejected with it, and the process went on. So catch errors inside the callback.
- A codec with work, and a demuxer that is running, keep the process alive until your code has all results. 1.5.0 could end without them, with exit code 0.
- Wrong arguments are `TypeError`s, as WebIDL defines them: unknown enum values, `NaN`, numbers that do not fit, a `description` that is no buffer, options for a codec out of range. 1.5.0 threw plain `Error`s for some and accepted others. `null` counts as 0 where a number is wanted. An index beyond the data is a `RangeError`, and the muxers throw a plain `Error` for a track that they cannot write. Most messages are new, many in the words of Chrome.
- Methods that return a promise reject for wrong arguments. In 1.5.0 `isConfigSupported()`, `ImageDecoder.decode()`, `ImageDecoder.isTypeSupported()`, and `load()`, `loadBuffer()` and `demuxAsync()` of the demuxers could throw.
- An unsupported `configure()` reports its error after the outputs of earlier work. Until then `state` is `'configured'`, and `reset()` cancels the error. 1.5.0 closed the codec at once and dropped the earlier work.
- Errors while encoding video are always `OperationError`s. Some were `EncodingError`s, for example when a frame could not be scaled.
- Objects of another version of the package are refused with a `TypeError`. 1.5.0 does not check: a frame of this version that is given to 1.5.0 can crash the process. So update every copy of the package in your project at once. `npm ls @napi-rs/webcodecs` lists them.
- The `transfer` option detaches the buffers in its list. 1.5.0 ignored it for `AudioData` and chunks, and threw for `VideoFrame`.
- Classes that are called without `new` throw a `TypeError`.
- A callback that runs the event loop itself, as the package `deasync` does, gets no results of other codecs and demuxers meanwhile.
- The log goes to stderr, not stdout. An empty `WEBCODECS_LOG` means no log, and one that is not valid is reported and ignored. It ended the process.

#### Video

- `flush()` does not start a new stream: the next frame is no key frame, and `metadata.decoderConfig` comes only when it changed. If you cut segments at a `flush()`, encode the first frame of each with `{ keyFrame: true }`. These still start with a key frame: H.265 in `quality` mode, AV1 on Windows x64, and hardware encoders other than NVENC. On macOS hardware is the default for H.264 and H.265.
- `latencyMode: 'realtime'` has no periodic key frames. Every tenth frame was one. H.264 and VP9 can still make one where the scene changes, and H.265 when the frames come at another rate than `framerate` says.
- The default bitrate is 2 Mbit/s for 1280x720 at 30 fps, scaled by size and frame rate. It was 5 Mbit/s for every size.
- The default `bitrateMode` is `'variable'`, as the specification says. It was `'constant'`.
- Codec strings for 10 and 12 bits, 4:2:2 and 4:4:4 give such streams. 1.5.0 wrote 8-bit 4:2:0, except for H.265 Main 10 with `alpha: 'keep'`. Decoded frames are then `I420P10` and so on, and not every player takes these streams.
- H.264 has the profile that the string names, so `avc1.42...` gives a Baseline stream. 1.5.0 wrote High profile for every string. The software encoder also takes the level of the string, or a higher one if the bitrate or frame rate needs it.
- H.264 streams that do not say how far they reorder their pictures lose no frames any more, but come out later, also when the pictures are in order: up to 16 frames are held back for small pictures. In 1.5.0 it was 6 on 4 cores, and fewer on smaller machines. With `optimizeForLatency: true` each frame comes at once, and frames can get lost if the stream does reorder.
- `alphaSideData` is the encoded alpha picture alone, without the 8 bytes that Matroska puts before it. The muxers take both forms.
- A first chunk that is marked `'key'` and is none, or lacks its parameter sets, makes `decode()` throw a `DataError`.
- A chunk with two H.264 or H.265 pictures, and an H.265 picture that is too damaged to be decoded at all, are `EncodingError`s. 1.5.0 left such pictures out without a word. Smaller damage still gives a frame with errors in it.
- A YUV `VideoFrame` without a `colorSpace`, and a stream that does not name its colours, are BT.709 with limited range. 1.5.0 converted them to RGB as BT.601.
- RGB input is converted with BT.709, as in Chrome, and the stream says so where the codec can. 1.5.0 used BT.601 and did not say so.
- `visibleRect` of a frame is respected: only that part is encoded. 1.5.0 encoded the whole frame.
- Overlapping planes in a `layout` are a `TypeError`.

#### Audio

- The options for Opus and FLAC have an effect, so encoded audio changes if you set them. 1.5.0 ignored them.
- FLAC and ALAC keep 24 bits per sample of `s32` and `f32` input, in larger files. Give them `s16` for 16 bits.
- Opus is decoded to `f32`, not `f32-planar`.
- A PCM encoder gives one chunk for each `AudioData`, not chunks of 1024 samples.
- MP3 has a variable bitrate, unless `bitrateMode` is `'constant'`.
- `metadata.decoderConfig` comes once after each `configure()`, not after every `flush()`.

#### Images

- Frames have the `rotation` and `flip` that JPEG, PNG and AVIF files ask for, so `displayWidth` and `displayHeight` can be swapped.
- `tracks` is empty until `tracks.ready` resolves, and after `close()`. In 1.5.0 the track was there at once.
- An animated AVIF has two tracks, the still picture and the animation, and `selectedIndex` is 1 unless `preferAnimation` is `false`. It had one track.
- `preferAnimation: false` keeps all frames of a GIF or a JPEG XL. 1.5.0 gave only the first.
- `decode()` rejects when no track is selected. 1.5.0 decoded all the same. Selecting another track rejects the calls that are pending.
- For a type that is not supported, `tracks.ready` rejects with a `NotSupportedError`. It resolved, and only `decode()` rejected.
- When a stream fails, `completed` rejects with a `NotReadableError` that has the error of the stream as its `cause`. 1.5.0 rejected with the error itself.
- `close()` cancels a stream that has not ended, and everything that is pending rejects with an `AbortError`.
- A JPEG of more than 4096x4096 pixels fails to decode when its file is so small that at least 15/16 of the picture must be missing. For 16000x16000 pixels in 4:2:0, that is below 47 KB. 1.5.0 and Chrome give the picture, mostly gray.

#### Demuxers and muxers

- `load()` opens local files by name only. `file://` URLs and strings such as `concat:` no longer work. Use `loadBuffer()` for data that you downloaded.
- `Mp4Demuxer` opens MP4, M4A and MOV only, and `WebMDemuxer` and `MkvDemuxer` WebM and MKV only. In 1.5.0 each of them read every format that FFmpeg knows, such as WAV, MP3, Ogg and MPEG-TS, and also AVIF, GIF and PNG. `ImageDecoder` is for the pictures.
- The video config of a demuxer has the `rotation`, the `flip` and the display aspect ratio of the file, and the frames decoded with it carry them. An upright phone video then has `displayWidth` and `displayHeight` swapped, and you have to draw it with its `rotation`. Leave these members out of the decoder's config to get what 1.5.0 gave.
- The muxers write into the file how many samples the audio encoder put at the start, so audio and video are in sync. When you read such a file, its audio starts before 0: at -21333 µs for AAC and -6500 µs for Opus at 48 kHz. Files of 1.5.0 started at 0.
- `codec` has the registered names of audio codecs: `ac-3`, `ulaw`, `alaw` and `pcm-s16`, which `AudioDecoder` takes, and `ec-3`, which it cannot decode. 1.5.0 said `ac3`, `none` and `pcms16le`. H.265 in MP4 has the name of its sample entry, `hvc1` or `hev1`.
- After an error in the middle of reading or writing a file the demuxer or muxer is `'failed'`, and `demux()`, `seek()` and the methods that write repeat that error until `close()`. After a `load()` that failed you can call it again, and a refused chunk does no harm.
- `duration` of a demuxer is `null`, and missing in a track, where the file does not tell it. Otherwise it is the time from zero to the end of the last video or audio for MP4, and what the header says for WebM and MKV.
- `duration` of a video chunk from WebM or MKV is `null` when the file does not tell it and the pictures come at uneven times, as in recordings of browsers. 1.5.0 made one up, mostly 1 ms.
- `seek()` throws when one read of the input takes longer than a second.
- Muxers want chunks in the order in which an encoder gives them out, and throw for a chunk whose time goes back further than that order allows. 1.5.0 changed its time.
- When the size or the codec settings change in the middle of an H.264 or H.265 track, `Mp4Muxer` writes both descriptions, for H.265 only with `sampleEntry: 'hev1'` in the track config. H.265 without that, MKV and fragmented MP4 cannot hold a second one, so there the chunk throws. 1.5.0 wrote files whose second part could not be decoded.
- The rotation, flip and display aspect ratio of a track are those of its first chunk. A later chunk with others throws. 1.5.0 ignored them.
- A `description` that is wrong, or missing where the chunks do not have the same data in them (as H.264 and H.265 with start codes do), is an error that names the track. 1.5.0 wrote H.264 and H.265 files that no player could read.
- With `streaming`, `read()` returns nothing until every track has a chunk, or for 10 seconds of media, or until `flush()`. 1.5.0 wrote the header with the first chunk if the track configs had their `description`.
- `Mp4Muxer` refuses pauses that are too long for the time scale of the track, 6.6 hours without a `framerate`. 1.5.0 took up to about 38 hours, and wrote wrong times after longer ones.
- `new Mp4Muxer({ streaming })` without `fragmented: true` throws. Set both.
- `finalize()` without any chunk throws for WebM, MKV and fragmented MP4 when a track needs a `description` and has none, for example Opus or H.264.

#### Hardware acceleration

- `prefer-hardware` tries the encoders and decoders of the platform on Linux and Windows too. 1.5.0 always ended in software there. NVENC and NVDEC on Linux and Media Foundation and Direct3D 11 on Windows have been tested manually on NVIDIA RTX hardware, while CI runs Linux and Windows without GPUs and the other backends (VAAPI, Quick Sync and AMF) have only been tested with substitutes, so `no-preference` stays software outside macOS.

#### Exports, types and platforms

- `ImageDecodeResult` is no longer an export, the only one that was removed. `ImageDecoder.decode()` resolves with a plain object `{ image, complete }`, and TypeScript has an interface of that name.
- The transfer characteristic `'srgb'` is gone, and so is `VideoTransferCharacteristics.Srgb`. Its name in the specification is `'iec61966-2-1'`; `'srgb'` throws a `TypeError`.
- The `state` of demuxers and muxers has the new value `'failed'`, and the type `DemuxerState` or `MuxerState` instead of `string`.
- `codedWidth` and `codedHeight` in the video config of a demuxer are optional. They are missing when the size is not known, which includes MPEG-4 Part 2 and H.263 in MP4. `VideoDecoder` does not support these.
- `trackType` of a demuxer's track and `alpha` of `VideoFrameInit` are unions of their values instead of `string`. Another `alpha` throws a `TypeError`.
- `sampleRate` and `numberOfChannels` are required in `AudioDecoderConfigOutput`, the config that an `AudioEncoder` gives out.
- In projects that use TypeScript's `dom` library, the types of `@napi-rs/webcodecs/polyfill` need TypeScript 5.8 or newer, and the `colorSpace` in decoder configs has the type of that library.
- macOS on x64 has to be 10.15 or newer. It was 10.13. The versions of Node.js and the other platforms are the same.

### Specification and Chrome compatibility

The published 1.5.0 and this version, on the same 312 tests from 14 files of the [Web Platform Tests](https://github.com/web-platform-tests/wpt/tree/146d8da75992b51c71af28aedcd679e6bb26761c/webcodecs) for WebCodecs, unmodified:

| Tests of                      | 1.5.0   | Now     | All     |
| ----------------------------- | ------- | ------- | ------- |
| `VideoFrame`                  | 129     | 149     | 153     |
| `VideoEncoder`                | 15      | 18      | 18      |
| `VideoDecoder`                | 34      | 35      | 37      |
| `AudioData`                   | 18      | 22      | 22      |
| `AudioEncoder`                | 11      | 16      | 28      |
| `AudioDecoder`                | 32      | 35      | 35      |
| Encoded chunks and `transfer` | 6       | 19      | 19      |
| **All**                       | **245** | **294** | **312** |

The 18 that fail are known: `AudioEncoder` converts audio that differs from its config instead of refusing it (12 tests), 12-bit formats with alpha are missing (3), the short codec string `vp9` is accepted (2), and a frame keeps the coded size that it was given (1).

These files have 540 more tests that need a browser's canvas and do not run. Most of the other files of the suite, among them those for `ImageDecoder`, need a browser too or are not used here. The [status of the tests](__test__/wpt/README.md) says more.

Beside what is listed as breaking:

- **Arguments** are converted as WebIDL defines it, compared with results recorded in Chrome: each member is read once, in alphabetical order.
- **`isConfigSupported()`** returns the config with the defaults that the specification gives to what you left out, and says yes only to what `configure()` can open. The exception is `AudioDecoder`: a `description` that is missing or wrong is only found by `configure()`.
- **`flush()`** rejects with the same error object that the `error` callback gets.
- **Queues**: `encodeQueueSize` and `decodeQueueSize` do not change during a `dequeue` event.
- **Colours**: H.264, H.265 and AV1 streams say what their colours are, VP9 streams only their matrix and range, and VP8 has no place for it, so pass on `metadata.decoderConfig`. Decoded frames name every colour space that WebCodecs knows, Display P3 for example.
- **VP9 superframes** with spatial layers, as WebRTC sends them, give one frame, not one for each layer.
- **`AudioData`** drops the low bits when it converts integers to fewer bits, as the tests require. 1.5.0 rounded.
- **Channels**: mono becomes stereo and back at the same level, as in the Web Audio specification. Mono was 3 dB too quiet, and stereo in a mono encoder 3 dB too loud for Opus, AAC, Vorbis, AC-3 and `pcm-f32`.
- **Images** follow Chrome's rules for colours, ICC profiles, orientation, limits and damaged files, except that a giant JPEG without its data is refused. A picture without colour information is sRGB. JPEG XL animations have their times, durations and repetitions. Another difference: pixels are never converted, so a picture whose profile has no name in WebCodecs, such as Adobe RGB, has `null` in its `colorSpace`.
- **Objects**: `tracks`, `selectedTrack`, `completed` and `ready` of an `ImageDecoder` are the same object each time. All classes have a `Symbol.toStringTag`, getters on wrong objects throw `Illegal invocation`, and static methods can be replaced by mocks.
- **Events**: `addEventListener()` takes an object with `handleEvent()` or `null` as the listener, and honours `signal`. `dispatchEvent()` takes `Event` objects.

### Performance

The published 1.5.0 against this version, built as for a release. Same input for both, on Linux x64 with 4 cores (Xeon, 2.3 GHz) and Node.js 22.24, medians of five alternating runs. The numbers are milliseconds for one picture, CPU time first and then the time that passes.

| Task                                                 | 1.5.0       | Now       |
| ---------------------------------------------------- | ----------- | --------- |
| Encode VP8, 1080p, `realtime`                        | 163 / 163   | 15 / 14   |
| Encode VP8, 1080p, `quality`                         | 164 / 165   | 61 / 60   |
| Encode VP9, 1080p, `realtime`                        | 34 / 34     | 37 / 13   |
| Encode VP9, 1080p, `quality`                         | 32 / 32     | 104 / 45  |
| Encode H.264 High, 1080p, `realtime`                 | 18 / 9      | 18 / 8    |
| Encode H.264 High, 1080p, `quality`                  | 19 / 9      | 25 / 11   |
| Encode H.265, 1080p, `realtime`                      | 59 / 18     | 56 / 19   |
| Encode AV1, 640x360, `realtime` (one run, 12 frames) | 2190 / 2190 | 6 / 6     |
| Encode H.264 Baseline from RGBA, 1080p, `realtime`   | 25 / 16     | 18 / 8    |
| Decode AV1, 1080p                                    | 15 / 9      | 7 / 3     |
| Decode H.264, H.265, VP8 and VP9, 1080p              |             | as before |
| `copyTo()` of an I420 frame to RGBA, 1080p           | 2.5 / 0.8   | 1.2 / 0.4 |
| Decode a JPEG XL, 1080p                              | 3100 / 1905 | 56 / 30   |
| Decode an AVIF, 1080p                                | 65 / 48     | 16 / 15   |
| Decode a PNG, 1080p                                  | 74 / 74     | 51 / 51   |
| First picture of a GIF with 100 frames, 640x360      | 218 / 218   | 12 / 12   |

Encoding Vorbis takes 60 % less CPU time, and reading an MP4 file half the time.

Both versions were asked for the same bitrate, but the settings behind the modes changed, so they do not write the same pictures. In `realtime` mode 1.5.0 wrote more than it was asked for with every codec but VP8, most with VP9: 1.7 times at 1080p and 2.4 times at 640x360. The AV1 pictures of 1.5.0 in this mode were better than those of this version, because it spent about 2 seconds on each at 640x360. AV1 on Windows x64 has another encoder, which was not measured.

**What got slower:**

- `latencyMode: 'quality'`, the default, spends more on better pictures: about 3 times the CPU time for VP9, and 1.3 to 1.5 times for H.264 in Main and High profile. `'realtime'` costs about what 1.5.0 did, or much less.
- Small videos in H.264, H.265, VP8 and VP9 take 1.2 to 1.4 times as long to decode at 640x360, with the same CPU time. The decoder uses fewer threads for them, so that frames come out sooner.
- Encoding Opus takes 24 % more CPU time, MP3 10 %, AAC 8 %, and FLAC 32 % with `f32` input, of which it now keeps 24 bits. No more time passes than before.
- Decoding Opus takes about 45 % more CPU time, and AAC with 6 channels up to 18 % more. Stereo AAC takes about 30 % less. Decoding FLAC takes a little longer.
- `VideoFrame.copyTo()` between RGBA and BGRA takes up to 1.2 times as long, about 0.1 ms more for 1080p, and `AudioData.copyTo()` with a conversion 1.2 to 1.4 times.
- `Mp4Muxer` needs 8 to 10 ms for a file of 10 MB instead of 6.

**Delay**, as the number of frames that go in before the first one comes out:

| At 640x360 on 4 cores         | 1.5.0 | Now |
| ----------------------------- | ----- | --- |
| Encode H.265, `realtime`      | 9     | 1   |
| Encode VP9, both modes        | 25    | 1   |
| Encode AV1, `realtime`        | 26    | 1   |
| Encode AV1, `quality`         | 35    | 1   |
| Decode H.264 without B-frames | 7     | 2   |
| Decode H.264 with B-frames    | 7     | 4   |
| Decode H.265 with B-frames    | 7     | 4   |
| Decode VP8 and VP9            | 5     | 2   |

- H.264 and VP8 encoders had no delay in 1.5.0 either. H.265 in `quality` mode still needs 12 frames, and AV1 on Windows x64 needs 14.
- 1080p videos decode with the same delay as before, except AV1, which comes one to three frames later from 720p on.
- With `optimizeForLatency: true` a frame of an H.264 video without B-frames comes right after its own chunk, and AV1 has no delay. H.264 was two frames late.
- H.264 that does not say how far it reorders comes later than before, see [Video](#video) under "Breaking changes".

**Memory and responsiveness:**

- Outputs come while a `flush()` is pending. With 60 frames of 1080p H.264 in the queue the first chunk came after 572 ms, and comes after 87 ms now.
- Decoding 1080p video needs less memory: the process peaked at 214 MB for H.264 and 596 MB for AV1, and now at 133 and 127 MB.
- The garbage collector knows how much memory frames, `AudioData`, chunks and codecs keep. 500 frames of 1080p that nobody closed took 0.8 to 1.5 GB, and now stay below 400 MB, if the program lets the event loop run in between. In a loop that never does, they still take 1.5 GB, so close your frames.
- Animated images are decoded one frame at a time, when you ask for them, and at most 64 MB of frames are kept.
- All `ImageDecoder`s of a process together decode as many pictures at the same time as the machine has cores, at least two. In 1.5.0 every `decode()` started at once, with a thread and the memory for its pixels.
- A codec waits while 32 MB or more in at least 4 outputs have not reached your code.
- Timers and I/O get their turn after 10 ms of callbacks. 1.5.0 ran up to 1000 of them first, and all those of a `flush()`, however many.

### Added

- **Video encoding** in 10 and 12 bits, 4:2:2 and 4:4:4: H.264 High 10, High 4:2:2 and High 4:4:4, H.265 Main 10 and range extensions, VP9 profiles 1 to 3, AV1 High and Professional.
- **Temporal layers** (`L1T2`, `L1T3`) for H.264, VP8, VP9 and AV1: the upper layers can be dropped. 1.5.0 only labelled the chunks. Not for AV1 on Windows x64.
- **A quantizer per frame** for H.264, H.265, AV1 and VP9. 1.5.0 ignored it for the first three, and gave the one of a VP9 frame to a picture 24 frames earlier. Not for AV1 on Windows x64.
- **Alpha**: VP8 can be encoded with `alpha: 'keep'`, VP8 and VP9 chunks from an encoder or a WebM or MKV demuxer of this package decode to frames with alpha, and `MkvMuxer` has the option `alpha`. A chunk that you make yourself with `new EncodedVideoChunk()` has no alpha.
- **`contentHint`**: `'text'` and `'detail'` make the software encoders of VP8, VP9 and AV1 use their settings for screen content, except for AV1 on Windows x64.
- **New bitrates and frame rates** on a running software encoder take effect without a key frame for H.264, VP9, AV1 and VP8 with `bitrateMode: 'constant'`. Not for AV1 on Windows x64.
- **Any buffer** for `new VideoFrame()` and `VideoFrame.copyTo()`: `ArrayBuffer`, `SharedArrayBuffer`, `DataView` and all typed arrays. Only `Uint8Array` worked.
- **Audio**: encoding and decoding of `pcm-u8`, `pcm-s24`, `pcm-s32`, `ulaw` and `alaw`, `mp4a.67` for AAC, and Opus at every sample rate from 3000 Hz and with frames from 2.5 to 120 ms.
- **Colours, rotation and shape of the pixels** are kept from file to file: demuxers give `colorSpace`, `rotation`, `flip`, `displayAspectWidth` and `displayAspectHeight` in the video config, and muxers write them into the file. For what this changes in your program see [Demuxers and muxers](#demuxers-and-muxers).
- **Output callbacks of a demuxer** may return a promise. The demuxer waits while 64 of them are pending, and one that rejects ends demuxing with an `Error` that has its message.
- **Live files**: MP4 with `streaming` has a fragment about every second, not only at key frames, and `flush()` of a muxer lets `read()` have everything.
- **`ImageDecoder.tracks`** can be indexed and iterated.
- **`WEBCODECS_LOG`** with `ffmpeg=debug` and `ffmpeg=trace` shows the finer messages of FFmpeg.
- **Types**: `contentHint`, `flac`, `format` and `signal` of Opus, `rotation`, `flip` and `transfer` of frames from buffers, and the interfaces of WebCodecs as globals in the polyfill. Decoder configs of this package fit the types of the `dom` library.

### Fixed

#### Muxers

- Audio in WebM and MKV has the right times. 1.5.0 wrote numbers of samples where the file has milliseconds.
- The `description` that comes with the first chunk is enough for every container. 1.5.0 needed it in the track config: without one, fragmented MP4 files with H.264 or H.265 could not be played, and these failed: Opus in fragmented MP4, Vorbis in WebM, and H.264, H.265, FLAC, ALAC and Vorbis in MKV.
- FLAC can be written into fragmented MP4, which failed in 1.5.0.
- WebM and MKV can be streamed without `live: true`. In 1.5.0 `finalize()` failed then, and a second one crashed the process.
- B-frames keep their times in every container, and so does an MP4 video that starts before zero. 1.5.0 moved its pictures against the audio.
- `pcm-f32` in MKV is labelled as what it is. It was called 16-bit, and played as noise.
- MP4 files name H.265 `hvc1`, as Apple's players need it, also when the `description` only comes with the first chunk. 1.5.0 wrote `hev1` then. H.265 with `format: 'annexb'` or with alpha is still `hev1`.
- Timestamps in MP4 without a `framerate` are at most 6 µs off. It was 33 µs. `framerate: 0` keeps every microsecond, as before.
- The muxers take every codec name that `VideoEncoder` takes, for example `h264` and `hevc`.
- The arrays of `finalize()` and `read()` can be transferred to another thread.

#### Demuxers

- `Mp4Demuxer.seek()` finds the last key frame at or before the time, except in some fragmented files with a global index (`sidx`), where it can start at an earlier one. 1.5.0 was one off in many files, for example with the exact time of a key frame, and in fragmented files the first chunk after a seek could have the timestamp of another one.
- Fragmented MP4 with B-frames keeps its timestamps. 1.5.0 could move the pictures against the audio, by 67 ms in a file with 30 fps.
- MP4 tracks that change their size or parameters in the middle decode completely.
- HDR10+ or other extra data in a WebM or MKV file that cannot be read no longer costs chunks. 1.5.0 left out that chunk and the rest of its cluster without an error.
- A read of the input that fails in the middle of a file is reported. 1.5.0 took it for the end of the file.
- Codec strings of AV1, VP9 and H.265 name the real profile, level and bit depth.
- Getters such as `state`, and `close()`, do not wait for slow input any more. They stopped the event loop until the read was over.
- Calls of `next()` that are made together get their chunks in order.
- The errors of `load()` name the file, and say in words when it is missing or has another format. Damaged files still give an FFmpeg error number.

#### Video

- `configure()` on a running encoder or decoder does not lose frames any more.
- H.265 pictures 34 to 48 pixels wide crashed the process, and pictures 16 or 32 pixels wide had very bad frames in between.
- H.264 chunks of the software encoder come in the order of their timestamps, also after a second `configure()`. On macOS the hardware encoder reorders them in `quality` mode, except for Baseline.
- The bitrate of the software encoders does not depend on `framerate` any more, because they follow the timestamps. Without a `framerate`, 1.5.0 used 0.4 times the bitrate of H.264 at 10 fps and twice as much at 60.
- A stream decides once whether its NAL units have start codes or lengths. 1.5.0 guessed for each chunk, and could give wrong pictures without an error.
- An AV1 chunk with several temporal units gives the frames of all of them. 1.5.0 gave only the last one.
- H.265 and AV1 streams with HDR10+ metadata or captions that FFmpeg cannot read are decoded.
- H.264 and H.265 with NAL lengths of 1 or 2 bytes are decoded.
- When a stream without B-frames is damaged, all frames before the damage come out before the error. 1.5.0 lost the last ones of H.264.
- AV1 on Windows x64 makes the key frames that you ask for with `keyFrame: true`, and `bitrateMode: 'constant'` differs from `'variable'`. Neither had an effect.
- On macOS a `VideoDecoder` with `prefer-hardware` goes on in software when the hardware fails, instead of reporting an error, and 10-bit video from the hardware has the right `format`. It was called `I420`, and `copyTo()` failed.

#### Audio

- Opus keeps to its `bitrate`. 1.5.0 wrote up to 1.5 times as much.
- Opus keeps the order of 5 and 7 channels, and AAC that of 7. Opus takes 3 and 4 channels, and ALAC 3, 7 and 8.
- The chunks of the Vorbis encoder have the right times. Those for a second of audio ended after 71 ms.
- The timestamps of decoded Opus and Vorbis fit together. In 1.5.0 there was a gap after the first output of Opus, and Vorbis came about 10 ms too early after it.
- FLAC does not end with an empty chunk, which `AudioDecoder` refused.
- Audio that needs another sample rate keeps its end. 1.5.0 lost the last 16 samples or more.

#### Images

- AVIF pictures that are made of tiles are decoded completely, with their alpha. 1.5.0 gave the first tile.
- A `desiredWidth` and `desiredHeight` below 1/8 of the size of a JPEG, for thumbnails for example, give it at 1/8. In 1.5.0 `decode()` failed.
- A still JPEG XL is no longer called animated.
- A JPEG XL is decoded with the threads that the system allows. When there was none for it, the process ended.
- A damaged JPEG with many scans is drawn at most five times, not once for each scan. One of 4000x4000 pixels and 90 scans takes 0.6 seconds instead of 5.
- `colorSpaceConversion: 'none'` keeps the matrix and range of YUV pictures, so that converting them to RGB gives the right colours.

#### Lifetime

- Codecs and demuxers whose callbacks refer to them are collected. They stayed in memory for ever, even after `close()`.
- The threads of a codec that failed end at once. In 1.5.0 they stayed until the garbage collector freed the object, 120 threads for 20 decoders.
- `configure()`, `reset()`, the getters and garbage collection do not wait for FFmpeg any more. `close()` waits for a second at most.
- A `dequeue` listener with `once`, and an `ImageDecoder` whose stream gives no more data, do not keep the process alive.
- Callbacks see the `AsyncLocalStorage` stores of the place where the codec was made, on every version of Node.js.
- A codec that gets no thread or too little memory reports an `OperationError`, or its `configure()` throws. 1.5.0 reported an `EncodingError`, ended the process when the first thread did not start, and waited for ever in the case of H.265.
- `worker.terminate()` ends workers that are busy in a call of this package, except in a `seek()` that still reads slow input.

### Security and memory safety

- **Files cannot open other files.** In 1.5.0 a small text file with a playlist, given to a demuxer or to `ImageDecoder`, could open other media files on the machine and give out their contents.
- **Many small files that are broken or lie about their contents no longer hang the process or take gigabytes.** Examples from 1.5.0: a PNG of 67 bytes took 2 GB, a damaged JPEG of 6 KB 2 GB and more than a minute, a WebM file of 1 KB kept `load()` busy for more than 40 seconds, and an H.265 stream of a few hundred bytes or a cut JPEG XL never let the decoder finish. A picture still takes what the size in its header needs, except a JPEG whose data is far too short for it. With 16000x16000 pixels, a WebP of 36 bytes takes 2 GB, and the last of 24 frames in an animated WebP of 1 KB almost a minute. Limit the time and memory for files that you do not trust.
- **Chunks of 2 GiB and more are refused.** 1.5.0 cut the size to 32 bits, and could write behind the memory that it had allocated.
- **The functions of a demuxer's iterator keep the demuxer alive.** In 1.5.0 a program that kept only `next`, as in `const { next } = demuxer[Symbol.asyncIterator]()`, crashed after a garbage collection. `for await` was not affected.
- **Objects of another version of the package** are refused. A copy of 1.5.0 in the same project still reads their memory with the wrong layout and can crash, so update every copy.
- **Internal errors** are exceptions. A Rust panic in a method without a promise ended the process.
- **Muxers, and demuxers with `loadBuffer()`,** no longer leak memory each time one is made.
- FFmpeg is patched against several files that hang or crash it. The patches are in [`tools/build-ffmpeg/patches`](tools/build-ffmpeg/patches).

### Packages and licenses

- From this version on, the complete source of the binaries is published with every version: an archive of this project with its Rust crates, and one of FFmpeg with all codec libraries, patches and build scripts. Versions up to 1.5.0 have none. See [SOURCE_DISTRIBUTION.md](SOURCE_DISTRIBUTION.md).
- The license texts and notices in the packages are complete. The licenses did not change: the source of this project is MIT, and the native packages contain GPL code and are under the GPL 3.0 or later as a whole. See [LICENSES.md](LICENSES.md).
- The package for Linux armv7 loads in every build of Node.js if `libstdc++` is installed. That of 1.5.0 only loaded where Node.js itself brought `libstdc++` along.