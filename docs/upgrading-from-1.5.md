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

| Configuration                                                           | Use instead                                                             |
| ----------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| H.264 or H.265 with a size above the level, e.g. `avc1.42001E` at 1080p | A higher level, e.g. `avc1.420028` or `avc1.640028`                     |
| Odd width or height for H.264 and H.265                                 | Even sizes                                                              |
| `scalabilityMode` with spatial layers (`L2T1`, `S2T2`, ...)             | `L1T2` or `L1T3`. 1.5 only labelled the chunks; now the layers are real |
| `L1T2` and `L1T3` for AV1 on Windows x64                                | VP8, VP9 or H.264                                                       |
| `bitrateMode: 'quantizer'` for VP8, and for AV1 on Windows x64          | VP9, H.264 or H.265                                                     |
| `alpha: 'keep'` for H.264 and AV1                                       | VP8, VP9 or H.265                                                       |
| Audio: HE-AAC encoding (`mp4a.40.5`, `mp4a.40.29`)                      | `mp4a.40.2`. 1.5 made AAC-LC and called it HE-AAC                       |
| Audio: `bitrateMode: 'constant'` for AAC, FLAC and ALAC                 | `'variable'`. It was ignored                                            |
| Malformed or impossible codec strings, e.g. with reserved values        |                                                                         |
| `new Mp4Muxer({ streaming })` without `fragmented: true`                | Set both. The constructor throws                                        |

## Video encoding

- **`flush()`** no longer makes the next frame a key frame. If you cut segments at a `flush()`, encode the first frame of each with `{ keyFrame: true }`.
- **H.264 profile**: `avc1.42...` gives a Baseline stream, as it says. 1.5 wrote High profile for every string. `avc1.64...` compresses better, by about 0.3 to 0.7 dB at the same rate.
- **Default bitrate**: 2 Mbit/s for 1280x720 at 30 fps, scaled by size and frame rate, at least 10 kbit/s. It was 5 Mbit/s for every size.
- **Default mode**: `bitrateMode` is `'variable'`. `'constant'` is a real constant bitrate now.
- **Key frames**: `latencyMode: 'realtime'` no longer makes every tenth frame a key frame. Ask for the ones you need with `encode(frame, { keyFrame: true })`. In quality mode VP9 has one after 250 frames at the latest, not 128. H.265 adds one when the frames come at another rate than `framerate` says.
- **`metadata.decoderConfig`** comes with the first key frame, and again when a new config changes it. The level in the `description` is the one that the stream needs at its start.
- **`configure()` on a running encoder** encodes the frames before it first. 1.5 dropped some. Changing only the bitrate or frame rate causes no key frame, except for H.265, for VP8 with a variable bitrate and for AV1 on Windows x64.
- **`latencyMode: 'quality'`**, the default, spends more time than `'realtime'` on better pictures. Compared with 1.5 that is 2.5 to 3.5 times the CPU time for VP9 and about 1.5 times for H.264 in Main and High profile; VP8 takes less. `'realtime'` is at least as fast as 1.5 was.
- **Delay**: with `latencyMode: 'realtime'` each chunk comes right after its frame. AV1 no longer keeps 35 frames, and VP9 no longer looks ahead in either mode.
- **Rate**: the software encoders follow the timestamps of the frames, not the configured `framerate`. Low bitrates for H.265 are met, with a lower quality; 1.5 stopped at a certain quality and went over the rate.
- **`visibleRect`** of a frame is respected: only that part is encoded.
- **Colours**: the colour space of the input is written into the stream. RGBA input is converted with BT.709 and tagged so, and its chroma is the mean of 2x2 pixels, as in Chrome.
- **`alphaSideData`** is the plain encoded alpha picture, as in Chrome, without the 8 bytes that Matroska puts before it. The muxers take both.
- The per-frame `quantizer` has an effect for H.264 and H.265 now.
- `isConfigSupported()` returns the config with the defaults of the members that you left out.

## Video decoding

- **More frames**: `configure()` on a running decoder outputs all earlier frames first, and streams that reorder their pictures without saying so lose none. H.264 streams of that kind come out later; with `optimizeForLatency` they come at once, and may lose frames.
- **Less delay**: small videos are one frame late instead of four to six.
- **Alpha**: VP8 and VP9 chunks with `alphaSideData` give `I420A` frames (or `I422A`, `I444A`, `I420AP10`, ...).
- **Colours**: a stream that says nothing about its colours is BT.709, limited range, as in Chrome.
- **Key frames**: a first chunk marked `'key'` that is no key frame throws `DataError`.
- **Parameter sets**: H.264 and H.265 need theirs in the `description` or in the first key chunk. Without them `decode()` throws `DataError`; 1.5 gave no frames, or an error at the end.
- **One picture per chunk**: two H.264 or H.265 pictures in a chunk are an `EncodingError`. 1.5 lost the second one. An AV1 chunk may have several temporal units and gives the frames of all.
- **Damage**: H.265 pictures that cannot be decoded, and streams that give no frame at all, end in an `EncodingError`. 1.5 left the frames out without a word.
- **VP9 superframes**: a chunk gives one frame, the last visible one.
- **Start codes or lengths**: the first key chunk of an H.264 or H.265 stream decides for all chunks up to the next `configure()`. 1.5 looked at each chunk and misread some.

## VideoFrame

- A YUV frame made without `colorSpace` is BT.709, limited range. It had no colour space, and was converted to RGB as BT.601.
- `transfer` is respected everywhere: the buffers in the list are detached.
- `'srgb'` is no `transfer` of a colour space any more, as in the specification and in Chrome: it throws a `TypeError`. Its name is `'iec61966-2-1'`.
- Overlapping planes in a `layout`, sizes and offsets out of range, and wrong types of arguments are `TypeError`s.

## Audio

- The codec options for Opus, AAC and FLAC have an effect. They were ignored, so your chunks may change if you set them.
- Opus takes every input sample rate; 44.1 kHz used to fail.
- Chunks follow each other without gaps from the first input after `configure()` or `flush()`, and nothing is lost at the end. A gap between two inputs does not make a gap between chunks.
- `metadata.decoderConfig` comes once after each `configure()`, no longer after every `flush()`.
- After `AudioDecoder.flush()`, the first output has the timestamp of the next chunk.
- Opus is decoded to `f32`, not `f32-planar`.
- Mono input for a stereo encoder is no longer 3 dB too quiet, and stereo input for a mono encoder is the mean of both.
- Sample rates outside 3000 to 768000 Hz are refused.
- MP3 has a variable bitrate by default, and can need much less than `bitrate`. Set `bitrateMode: 'constant'` for the constant rate of 1.5.
- The last chunk of Opus and MP3 has the duration of a full packet, and FLAC does not end with an empty chunk.
- Opus that is decoded again from its first chunk after a `flush()` loses its encoder delay each time, so that every pass gives the same samples.
- FLAC keeps 24 bits per sample of `s32` and `f32` input. It had 16 for every input. To get smaller files with 16 bits, give it `s16` data.
- New: encoding of PCM, µ-law, A-law, Vorbis, ALAC and AC-3, decoding of the remaining PCM formats.

## Images

- Frames are decoded when you ask for them, not all at once. `frameCount` is there when `tracks.ready` resolves, before any `decode()`, and `reset()` keeps it. A damaged frame fails its own `decode()`, not the track.
- All decoders of a process together decode as many pictures at the same time as the machine has cores, at least two. In 1.5 every `decode()` started at once, with a thread and the memory for its pixels.
- `ImageDecodeResult` is a plain object, and no longer an export of the package.
- AVIF grids give the whole picture, not only the first tile, and the frames of AVIFs have the `colorSpace` that Chrome gives them.
- JPEG XL animations have timestamps, durations and a repetition count.
- Frames have the `rotation` and `flip` that JPEG, PNG and AVIF files ask for, so `displayWidth` and `displayHeight` can be swapped. A `VideoEncoder` takes only frames that are all turned the same way.
- AVIF files whose properties for turning and cropping are malformed are refused, as in Chrome.
- `tracks` is empty until `tracks.ready` resolves, and again after `close()`. An animated AVIF has two tracks, and `selectedIndex` is 1 for its animation.
- `preferAnimation: false` keeps all frames of a GIF or a JPEG XL. It only chooses between the tracks of an AVIF.
- Images without colour information are labelled sRGB, and others by what they say, also with an ICC profile. The pixels are not converted. `colorSpaceConversion: 'none'` keeps the matrix and range of YUV frames.
- A JPEG never gets smaller than 1/8 of its size, however small `desiredWidth` and `desiredHeight` are.
- `completed` rejects when the stream fails. For a type that is not supported, `tracks.ready` and `decode()` reject with `NotSupportedError` at once, and a stream is not read.
- `reset()` on a closed decoder does nothing.
- Small files that declare gigantic pictures fail at once, with the limits of Chrome.
- `close()` cancels a `ReadableStream` that has not ended. `decode()`, `completed` and `tracks.ready` that are pending then reject with `AbortError`.
- A decoder that fails on its data cancels the stream too.
- `type` is in lower case.

## Demuxers

- `load()` takes file names only. URLs and FFmpeg protocol strings such as `http://`, `file://` or `concat:` do not work any more, for your security. Download the data and use `loadBuffer()`.
- Each demuxer reads its own container only: `Mp4Demuxer` refuses a WebM file. `WebMDemuxer` and `MkvDemuxer` both read WebM and MKV.
- Audio starts at a negative timestamp when the file says that the start is not to be heard (6.5 ms for Opus, 21.3 ms for AAC, 23 ms for MP3, at 48 kHz). Muxers write this, so audio and video stay together. Video that was cut without encoding starts at one as well, as in 1.5: decode the chunks before 0, but do not show their frames.
- `codec` in the configs is a full codec string (`avc1.64001f`), and video configs have a `colorSpace` when the file or stream names one. In MP4 it has the name of the sample entry, `hvc1` or `hev1`. WebM and MKV have none, so H.265 is `hev1` there.
- An error in the middle of a file is reported as an error, not as the end.
- After an error `state` is `'failed'`, and every method reports the same error until you call `close()`. `loadBuffer()`, `seek()`, `demux()` and the track selection throw `TypeError` for arguments of a wrong type or range, for example `demux(-1)`.
- `demux()` keeps the process alive until it ends, and an output callback may return a promise to slow it down. When that promise rejects, demuxing ends with the error; 1.5 went on.
- `Mp4Demuxer` refuses AVIF and HEIF pictures. Use `ImageDecoder` for AVIF.
- `seek()` starts at the last key frame that is shown at or before the time, also in MP4. 1.5 could go one too far back, for example with the exact `timestamp` of a key frame in a file that was cut without encoding, and one too far ahead in H.265 files with open GOPs, as FFmpeg makes them. Only fragmented files that were cut without encoding and have a global index (`sidx`) can still start at an earlier key frame than needed. In H.264 with intra refresh it goes back to a picture that decoding can start from, however far that is. Often it is the first one of the file.
- `seek()` throws when a read of the input takes longer than a second. In a file without an index it reads up to the target, as in 1.5, and your program waits for that time.
- Video configs have `rotation`, `flip`, `displayAspectWidth` and `displayAspectHeight` when the file has them, so the frames of an upright phone video have `displayWidth` and `displayHeight` swapped. Draw them with their `rotation`, or leave these members out of the decoder's config for the result of 1.5.
- `codedWidth` and `codedHeight` are missing when the size of a track is not known, and optional in the types. They were 0.
- AAC of Apple's encoders, whose delay is in a tag of iTunes instead of an edit list, starts at a negative timestamp too, and lasts that much shorter.
- The `duration` of video chunks from WebM and MKV is `null` when the file has no durations and its first pictures come at uneven times, as in recordings of browsers, or start too long after the audio, 5 s in a file that comes through a pipe. It was 1 ms for most of them, and for H.264 and H.265 often that of a frame rate that the bitstream names, but at which the pictures do not come. Chunks of VP8 and VP9 from MP4 have the durations of the file, not one average for all. Only the last one of a fragment still has that average, or `null`, when a global index (`sidx`) lists the fragments, or when they come through a pipe.
- G.711 tracks are named `ulaw` and `alaw`; their codec was `none`. AC-3 is `ac-3` and E-AC-3 is `ec-3`, not `ac3` and `eac3`.
- `duration` is `null`, and missing in the `tracks`, when the file does not say it, as in a live recording, or a fragmented MP4 that comes through a pipe. It was a guess that could be far off. The tracks of WebM and MKV never have one; some had that of the whole file.
- `duration` is when the last video or audio ends, counted from zero, and so is that of each track of an MP4. In 1.5 the time before the first chunk was missing in many MP4 files and counted twice in fragmented ones, which also had the delay of the audio encoder in it. An edit list that cuts a track counts too.
- H.264 pictures that decoding cannot start from are `'delta'` chunks, also when they refer to no other picture, as x264 makes them where a scene changes.
- A file that ends in the middle of a chunk gives the chunks before it, not that part.
- The errors of `load()` name the file and say what is wrong with it: `Failed to open './video.mp4': ...`, `The input is not an MP4 file`.
- A demuxer that is not referenced any more is collected, also without `close()`.

## Muxers

- Chunks have to come in the order in which an encoder gives them out. A chunk whose time goes back further than its stream allows throws; 1.5 changed its time.
- The header is written when every track has its first chunk or a `description`, so `read()` returns nothing before that. A missing or wrong `description` is an error that names the track.
- Tracks that the file cannot hold, for example MP3 at 8 kHz in MP4, are refused by `addAudioTrack()` or `addVideoTrack()`, and so is a chunk whose time the file cannot hold. The muxer stays usable.
- After an error in the middle of writing `state` is `'failed'`, and every method reports the same error until you call `close()`.
- A streaming muxer does not wait longer than 10 seconds of media for a track that has nothing.
- `finalize()` without any chunk throws for WebM, MKV and fragmented MP4.
- The arrays of `finalize()` and `read()` can be sent to another thread: `postMessage(file, [file.buffer])`. 1.5 refused that, and a file that went there in another way was freed with the thread that made it.
- Fragmented MP4 output has a fragment about every second, not only at key frames.
- B-frames have the right times in WebM and MKV.
- Opus starts earlier by the delay that its `description` names: chunks that you number from 0 are read back from -6500 µs.
- `flush()` of a streaming muxer ends the current fragment, so `read()` then has everything.
- H.265 in MP4 has the sample entry `hvc1`, which Apple's players need, instead of `hev1`. Fragmented files have no index (`mfra`) at the end.
- A chunk without `duration` lasts as long as the shorter of the two before it, so a pause does not count twice. The duration of a WebM or MKV file includes its last chunk now.
- An MP4 video that starts before 0 stays in sync with the audio, also when its chunks have no `duration`. If the frame rate is uneven, give each chunk its real `duration`: the muxer has to know how long the picture at 0 is shown.
- The rotation, flip and display aspect ratio of the first `decoderConfig` are written into the file, so players turn it or stretch it. They were lost. A later chunk with others throws.
- `MkvMuxer` takes `ulaw` and `alaw`.
- MP4 video tracks without a `framerate` count in 1/90000 s, not 1/15360 s, so timestamps are at most 6 µs off. `framerate: 0` keeps every microsecond.

## Hardware acceleration

- `hardwareAcceleration: 'prefer-hardware'` tries every encoder of the platform and falls back to software. On Linux and Windows 1.5 always ended in software.
- `'no-preference'` uses hardware on macOS only.
- `getPreferredHardwareAccelerator()` prefers `cuda` to `vaapi` on Linux.
- `getHardwareAccelerators()` lists `amf` as well, and `dxva2` is never the preferred one.
- `resetHardwareFallbackState()` also looks for devices that were missing before.

## Errors, events and lifetime

- Wrong arguments are `TypeError`s: unknown enum values, `null`, `NaN`, numbers out of range, callbacks that are no functions. 1.5 threw plain `Error`s for some and accepted others.
- Encoding errors are `OperationError`s, as in Chrome. Error messages contain FFmpeg's text only once.
- After `configure()` with an unsupported config, `state` is `'configured'` until the error callback runs. `reset()` cancels that error.
- Outputs arrive while a `flush()` is pending. In 1.5 all of them came when it ended, so a long `flush()` needed the memory for all frames.
- `flush()` rejects with the same error object that the `error` callback gets.
- A codec pauses while 32 MB or more in at least 4 outputs wait for your code, so it does not fill the memory when you are slow.
- Timers, I/O and other codecs get their turn between the callbacks of a busy codec or demuxer. 1.5 let them wait while up to 1000 callbacks ran.
- A callback that runs the event loop itself, as the package `deasync` does, gets no results of other codecs and demuxers meanwhile.
- Callbacks see the `AsyncLocalStorage` stores that were set when the codec or demuxer was made, in every version of Node.js. In 1.5 there were none from Node.js 24 on, and a store that referred to the codec was never collected.
- An exception in your output callback is an uncaught exception, and `flush()` resolves. In 1.5 `flush()` rejected with it.
- A codec that is not referenced any more is collected, also without `close()`. One that still has work finishes it first.
- **A codec with work keeps the process alive** until your code has got all results. In 1.5 a program could end without its last outputs, with exit code 0. `process.exit()` still ends at once.
- `close()` waits for the FFmpeg call in progress for at most a second.
- Classes that are called without `new` throw `TypeError`.
- Objects of another version of the package in the same process are refused. In 1.5 that was undefined behaviour.
- The types of `@napi-rs/webcodecs/polyfill` need TypeScript 5.8 or newer when a project also uses the `dom` library.
- In a TypeScript project with the `dom` library, the `colorSpace` of the decoder configs that demuxers and encoders give out has the types of that library. The configs fit the globals and other packages now, but a comparison with `'pq'`, `'hlg'` or `'bt2020'`, which `dom` lacks, has to compare strings: `String(config.colorSpace?.transfer) === 'pq'`.
- `addEventListener()` takes a boolean as its third argument, honours `signal` and takes objects with `handleEvent()`. Other values than functions, objects, `null` and `undefined` are `TypeError`s.
- `dispatchEvent()` takes `Event` objects, and returns `false` when a listener called `preventDefault()`.
- Getters and methods that are called on an object of another class throw `TypeError`.
- `Object.prototype.toString.call(frame)` gives `[object VideoFrame]`, and so on for all classes.
- The garbage collector knows how much memory frames, `AudioData`, chunks, codecs, muxers, demuxers and image decoders keep. It frees the ones that nobody closed sooner.
- Encoding needs less memory. On Linux with glibc, the memory of closed frames goes back to the system.
- The log goes to stderr instead of stdout. A `WEBCODECS_LOG` that does not parse is reported and ignored; it ended the process. An empty one is no log; it logged errors. `ffmpeg=debug` and `ffmpeg=trace` show the finer messages of FFmpeg, which never came.
- `isConfigSupported()`, `ImageDecoder.decode()` and `ImageDecoder.isTypeSupported()` reject for every wrong argument; some made them throw.