# Upgrading from 1.5

Version 2.0 does what the WebCodecs specification and Chrome do in many places where 1.5 did something else. Most programs run unchanged. This page lists what can make a difference, the changes that are most likely to matter first. The [changelog](../CHANGELOG.md) also has what is new, fixed and faster.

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
- [Types and platforms](#types-and-platforms)

## Configurations that are refused now

`isConfigSupported()` answers `supported: false`, and `configure()` reports `NotSupportedError`, for what the codec cannot do. 1.5 accepted most of these and did something else, or failed later.

| Configuration                                                                                                                                                                       | Use instead                                                                   |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------- |
| H.264 or H.265 with a size above the level, e.g. `avc1.42001E` at 1080p                                                                                                             | A higher level, e.g. `avc1.420028` or `avc1.640028`                           |
| Odd width or height for H.264 and H.265                                                                                                                                             | Even sizes                                                                    |
| `scalabilityMode` with spatial layers (`L2T1`, `S2T2`, ...)                                                                                                                         | `L1T2` or `L1T3`. 1.5 only labelled the chunks; now the layers are real       |
| `L1T2` and `L1T3` for H.265, and for AV1 on Windows x64                                                                                                                             | VP8, VP9 or H.264                                                             |
| `bitrateMode: 'quantizer'` for VP8, and for AV1 on Windows x64                                                                                                                      | VP9, H.264 or H.265                                                           |
| `alpha: 'keep'` for H.264, AV1, VP9 profiles 1 to 3, H.265 in other profiles than Main and Main 10, and H.265 with `prefer-hardware`                                                | VP8, VP9 profile 0, or H.265 Main or Main 10 in software                      |
| H.265 smaller than 16 pixels                                                                                                                                                        | H.264, VP8, VP9 or AV1                                                        |
| AV1 smaller than 16x16 pixels on Windows x64                                                                                                                                        | VP8, VP9 or H.264                                                             |
| Audio: encoding of HE-AAC (`mp4a.40.5`, `mp4a.40.29`), and of `mp4a.40.1`, `mp4a.40.3` and `mp4a.40.34`                                                                             | `mp4a.40.2`, or `mp3` for `mp4a.40.34`. 1.5 made AAC-LC of all of them        |
| Audio: `bitrateMode: 'constant'` for AAC, FLAC and ALAC                                                                                                                             | `'variable'`. It was ignored                                                  |
| Audio: rates, channels and bitrates that the codec does not have, e.g. MP3 with 6 channels                                                                                          | Those that the error names                                                    |
| Audio decoding: `mp4a.40.34`, `mp4a.40.3`                                                                                                                                           | `mp3` for `mp4a.40.34`                                                        |
| Audio: more than 32 channels, sample rates outside 3000 to 768000 Hz. PCM worked with them in 1.5                                                                                   | Several streams, or another rate                                              |
| Malformed codec strings. For encoding also those that contradict themselves, e.g. VP9 profile 0 with 10 bits, or name a profile that the encoder does not have, e.g. H.264 Extended | A string for what you want to have, e.g. `vp09.02.10.10` for VP9 with 10 bits |
| Video decoding: a `description` for H.264 or H.265 that cannot be read                                                                                                              | The `avcC` or `hvcC` record of the stream                                     |
| `new Mp4Muxer({ streaming })` without `fragmented: true`                                                                                                                            | Set both. The constructor throws                                              |

## Video encoding

- **`flush()`** no longer makes the next frame a key frame, except for H.265 in quality mode, AV1 on Windows x64, and hardware encoders other than NVENC, among them the one that macOS uses by default for H.264 and H.265. If you cut segments at a `flush()`, encode the first frame of each with `{ keyFrame: true }`.
- **H.264 profile**: `avc1.42...` gives a Baseline stream, as it says. 1.5 wrote High profile for every string. `avc1.64...` compresses better, by about 0.3 to 0.7 dB at the same rate.
- **Bit depth and chroma**: codec strings for 10 and 12 bits, 4:2:2 and 4:4:4 give such streams, e.g. `hvc1.2.4.L93.B0` or `av01.0.04M.10`, and decoding them gives frames in `I420P10` and so on. 1.5 wrote 8-bit 4:2:0 for each of them, except for H.265 Main 10 with `alpha: 'keep'`.
- **Default bitrate**: 2 Mbit/s for 1280x720 at 30 fps, scaled by size and frame rate, at least 10 kbit/s. It was 5 Mbit/s for every size.
- **Default mode**: `bitrateMode` is `'variable'`; in 1.5 it was `'constant'`. `'constant'` keeps closer to the rate from moment to moment, now also for VP8, VP9 and AV1, where both were the same.
- **Key frames**: `latencyMode: 'realtime'` no longer makes every tenth frame a key frame. Ask for the ones you need with `encode(frame, { keyFrame: true })`. H.264 and VP9 can still make one where the scene changes. In quality mode VP9 has one after 250 frames at the latest, not 128. H.265 adds one when the frames come at another rate than `framerate` says.
- **`metadata.decoderConfig`** comes with the first key frame, and again when a new config changes it. For H.264 and H.265 from the software encoders, the level in the `description` is the one of the codec string, or a higher one if the stream needs it at its start. 1.5 wrote the lowest one that fits an H.264 stream, whatever the string said.
- **`configure()` on a running encoder** encodes the frames before it first. 1.5 dropped some. Changing only the bitrate or frame rate causes no key frame, except for H.265, for VP8 with a variable bitrate, for AV1 on Windows x64 and for most hardware encoders.
- **`latencyMode: 'quality'`**, the default, spends more time than `'realtime'` on better pictures. Compared with 1.5 that is about 3 times the CPU time for VP9 and 1.3 to 1.5 times for H.264 in Main and High profile; VP8 takes less. `'realtime'` costs about what 1.5 did, or much less.
- **Delay**: with `latencyMode: 'realtime'` each chunk comes right after its frame. The first chunk of AV1 no longer waits for 26 frames (`'realtime'`) or 35 (`'quality'`), but each still comes 13 frames late on Windows x64, and VP9 no longer looks ahead in either mode.
- **Rate**: the software encoders follow the timestamps of the frames, not the configured `framerate`. Low bitrates for H.265 are met, with a lower quality; 1.5 stopped at a certain quality and went over the rate.
- **`visibleRect`** of a frame is respected: only that part is encoded. 1.5 encoded the whole frame.
- **Colours**: the colour space of the input is written into the stream, as far as the codec can say it: VP8 streams say nothing, and VP9 streams only the matrix and the range. `metadata.decoderConfig.colorSpace` always has all of it. RGBA input is converted with BT.709 and tagged so, as in Chrome. 1.5 used BT.601 and did not say so.
- **`alphaSideData`** is the plain encoded alpha picture, as in Chrome, without the 8 bytes that Matroska puts before it. The muxers take both.
- The per-frame `quantizer` has an effect for H.264, H.265 and AV1 now. For VP9, 1.5 gave it to a picture 24 frames earlier.
- `isConfigSupported()` returns the config with the defaults of `alpha`, `bitrateMode`, `hardwareAcceleration` and `latencyMode` where you left them out. `bitrate` and `framerate` stay missing.

## Video decoding

- **More frames**: `configure()` on a running decoder outputs all earlier frames first, and streams that reorder their pictures without saying so lose none. So every H.264 stream that does not say how far it reorders comes out later, also when its pictures are in order: up to 16 frames are held back for small pictures, where 1.5 held back 6 on 4 cores, and fewer on smaller machines. With `optimizeForLatency` the frames come at once, and may get lost if the stream does reorder.
- **Less delay**: small videos are one frame late, and two or three with B-frames, on every machine. In 1.5 it was four to six frames on 4 cores. AV1 is one to three frames late from 720p on, where 1.5 had no delay; `optimizeForLatency` turns that off.
- **Alpha**: VP8 and VP9 chunks with alpha that come from an encoder or a WebM or MKV demuxer of this package give `I420A` frames (or `I422A`, `I444A`, `I420AP10`, ...). A chunk that you make yourself with `new EncodedVideoChunk()` has no alpha.
- **Colours**: a stream that says nothing about its colours is BT.709, limited range, as in Chrome.
- **Key frames**: a first chunk marked `'key'` that is no key frame throws `DataError`.
- **Parameter sets**: H.264 and H.265 need theirs in the `description` or in the first key chunk. Without them `decode()` throws `DataError`; 1.5 gave no frames, or an error at the end.
- **One picture per chunk**: two H.264 or H.265 pictures in a chunk are an `EncodingError`. 1.5 lost the second one. An AV1 chunk may have several temporal units and gives the frames of all.
- **Damage**: H.265 pictures that cannot be decoded at all, and H.265 streams that give no frame, end in an `EncodingError`. 1.5 left these frames out without a word. Smaller damage still gives a frame with errors in it.
- **VP9 superframes**: a chunk gives one frame, the last visible one.
- **Start codes or lengths**: the first key chunk of an H.264 or H.265 stream decides for all chunks up to the next `configure()`. 1.5 looked at each chunk and misread some.

## VideoFrame

- A YUV frame made without `colorSpace` is BT.709, limited range. It had no colour space, and was converted to RGB as BT.601.
- `transfer` is respected everywhere: the buffers in the list are detached.
- `'srgb'` is no `transfer` of a colour space any more, as in the specification and in Chrome: it throws a `TypeError`. Its name is `'iec61966-2-1'`.
- Overlapping planes in a `layout`, sizes and offsets out of range, and wrong types of arguments are `TypeError`s.

## Audio

- The codec options for Opus and FLAC have an effect. They were ignored, so your chunks may change if you set them. Values out of range are `TypeError`s.
- Opus takes every input sample rate; 44.1 kHz used to fail.
- Chunks follow each other without gaps from the first input after `configure()` or `flush()`, and nothing is lost at the end. A gap between two inputs does not make a gap between chunks.
- `metadata.decoderConfig` comes once after each `configure()`, no longer after every `flush()`.
- Opus is decoded to `f32`, not `f32-planar`.
- Mono input for a stereo encoder is no longer 3 dB too quiet, and stereo input for a mono encoder is the mean of both. It was 3 dB louder in Opus, AAC, Vorbis, AC-3 and `pcm-f32`.
- Sample rates outside 3000 to 768000 Hz are refused.
- MP3 has a variable bitrate by default, and can need much less than `bitrate`. Set `bitrateMode: 'constant'` for the constant rate of 1.5.
- The last chunk of Opus and MP3 has the duration of a full packet, and FLAC does not end with an empty chunk.
- Opus that is decoded again from its first chunk after a `flush()` loses its encoder delay each time, so that every pass gives the same samples.
- FLAC and ALAC keep 24 bits per sample of `s32` and `f32` input. They had 16 for every input. To get smaller files with 16 bits, give them `s16` data.
- A PCM encoder gives one chunk for each `AudioData`. 1.5 cut the data into chunks of 1024 samples.
- New: encoding and decoding of `pcm-u8`, `pcm-s24`, `pcm-s32`, `ulaw` and `alaw`.

## Images

- Frames are decoded when you ask for them, not all at once. `frameCount` is there when `tracks.ready` resolves, before any `decode()`, and `reset()` keeps it. A damaged frame fails its own `decode()`, not the track.
- All decoders of a process together decode as many pictures at the same time as the machine has cores, at least two. In 1.5 every `decode()` started at once, with a thread and the memory for its pixels.
- `ImageDecodeResult` is a plain object, and no longer an export of the package.
- AVIF grids give the whole picture, not only the first tile, and the frames of AVIFs have the `colorSpace` that Chrome gives them.
- JPEG XL animations have timestamps, durations and a repetition count.
- Frames have the `rotation` and `flip` that JPEG, PNG and AVIF files ask for, so `displayWidth` and `displayHeight` can be swapped. A `VideoEncoder` takes only frames that are all turned the same way.
- AVIF files whose properties for turning and cropping are malformed are refused, as in Chrome.
- `decode()` rejects with `InvalidStateError` when no track is selected, and selecting another track rejects the calls that are pending with `AbortError`.
- `tracks` is empty until `tracks.ready` resolves, and again after `close()`. An animated AVIF has two tracks, and `selectedIndex` is 1 for its animation, unless `preferAnimation` is `false`.
- `preferAnimation: false` keeps all frames of a GIF or a JPEG XL. It only chooses between the tracks of an AVIF.
- Images without colour information are labelled sRGB, and others by what they say, also with an ICC profile. The pixels are not converted. `colorSpaceConversion: 'none'` keeps the matrix and range of YUV frames.
- A JPEG never gets smaller than 1/8 of its size, however small `desiredWidth` and `desiredHeight` are.
- A JPEG of more than 16 million pixels fails to decode when its file is so small that at least 15/16 of the picture must be missing. 1.5 gave a picture that was mostly gray, and could take gigabytes for it.
- `completed` rejects with `NotReadableError` when the stream fails; the error of the stream is its `cause`. For a type that is not supported, `tracks.ready` and `decode()` reject with `NotSupportedError` at once, and a stream is not read.
- `reset()` on a closed decoder does nothing.
- Small files that declare gigantic pictures fail at once, with the limits of Chrome.
- `close()` cancels a `ReadableStream` that has not ended. `decode()`, `completed` and `tracks.ready` that are pending then reject with `AbortError`.
- A decoder that fails on its data cancels the stream too.
- `type` is in lower case.

## Demuxers

- `load()` takes file names only. `file://` URLs and FFmpeg protocol strings such as `concat:` do not work any more, for your security. For data from the network, which `load()` never took, download it and use `loadBuffer()`.
- Each demuxer reads its own container only: `Mp4Demuxer` reads MP4, M4A and MOV, and refuses a WebM or WAV file. `WebMDemuxer` and `MkvDemuxer` both read WebM and MKV.
- Audio starts at a negative timestamp when the file says that the start is not to be heard (6.5 ms for Opus, 21.3 ms for AAC, 23 ms for MP3, at 48 kHz). 1.5 did the same, in whole milliseconds for WebM and MKV. But its muxers did not write this, and now they do, so audio and video stay together. Video that was cut without encoding starts at one as well, as in 1.5: decode the chunks before 0, but do not show their frames.
- `codec` in the configs is a full codec string (`avc1.64001f`), and video configs have a `colorSpace` when the file or stream names one. In MP4 it has the name of the sample entry, `hvc1` or `hev1`. WebM and MKV have none, so H.265 is `hev1` there.
- When a read of the input fails in the middle of a file, for example because a network drive is gone, that is an error, not the end of the file.
- After an error in the middle of a file `state` is `'failed'`, and `demux()`, `seek()` and the iterator report the same error until you call `close()`. After a `load()` that failed you can call it again. `seek()`, `demux()` and the track selection throw `TypeError` for arguments of a wrong type or range, for example `demux(-1)`. `load()`, `loadBuffer()` and `demuxAsync()` reject with it.
- `demux()` keeps the process alive until it ends, and an output callback may return a promise to slow it down. When that promise rejects, demuxing ends and the error callback gets the error. 1.5 did not look at the promise, so it was an unhandled rejection.
- `Mp4Demuxer` refuses AVIF and HEIF pictures. Use `ImageDecoder` for AVIF.
- `seek()` starts at the last key frame that is shown at or before the time, also in MP4. 1.5 could go one too far back, for example with the exact `timestamp` of a key frame in a file that was cut without encoding, and one too far ahead in H.265 files with open GOPs, as FFmpeg makes them. Only fragmented files that were cut without encoding and have a global index (`sidx`) can still start at an earlier key frame than needed. In H.264 with intra refresh it goes back to a picture that decoding can start from, however far that is. Often it is the first one of the file.
- `seek()` throws when a read of the input takes longer than a second. In a file without an index it reads up to the target, as in 1.5, and your program waits for that time.
- Video configs have `rotation`, `flip`, `displayAspectWidth` and `displayAspectHeight` when the file has them, so the frames of an upright phone video have `displayWidth` and `displayHeight` swapped. Draw them with their `rotation`, or leave these members out of the decoder's config for the result of 1.5.
- `codedWidth` and `codedHeight` are optional in the types, and missing when the size of a track is not known, which includes MPEG-4 Part 2 and H.263 in MP4. 1.5 gave the size there, or 0. `VideoDecoder` does not support these codecs.
- AAC of Apple's encoders, whose delay is in a tag of iTunes instead of an edit list, starts at a negative timestamp too, and lasts that much shorter.
- The `duration` of video chunks from WebM and MKV is `null` when the file has no durations and its first pictures come at uneven times, as in recordings of browsers, or start too long after the audio, 5 s in a file that comes through a pipe. It was 1 ms for most of them, and for H.264 and H.265 often that of a frame rate that the bitstream names, but at which the pictures do not come. Chunks of VP8 and VP9 from MP4 have the durations of the file, not one average for all. Only the last one of a fragment still has that average, or `null`, when a global index (`sidx`) lists the fragments, or when they come through a pipe.
- PCM tracks have names that `AudioDecoder` takes, for example `pcm-s16` where 1.5 said `pcms16le`. Big-endian and 64-bit samples are not supported and keep names such as `pcms16be`. AC-3 is `ac-3`, not `ac3`. G.711 tracks are named `ulaw` and `alaw`, and E-AC-3 is `ec-3`; their codec was `none`.
- `duration` is `null`, and missing in the `tracks`, when the file does not say it, as in a live recording, or a fragmented MP4 that comes through a pipe. It was a guess that could be far off. The tracks of WebM and MKV never have one; some had that of the whole file.
- `duration` of an MP4 is when the last video or audio ends, counted from zero, and so is that of each track. For WebM and MKV it is what the header says. In 1.5 the time before the first chunk was missing in many MP4 files and counted twice in fragmented ones, which also had the delay of the audio encoder in it. An edit list that cuts a track counts too.
- H.264 pictures that decoding cannot start from are `'delta'` chunks, also when they refer to no other picture, as x264 makes them where a scene changes.
- A file that ends in the middle of a chunk gives the chunks before it, not that part.
- The errors of `load()` name the file and say what is wrong with it: `Failed to open './video.mp4': ...`, `The input is not an MP4 file`.
- A demuxer that is not referenced any more is collected, also without `close()`.

## Muxers

- **Audio in WebM and MKV files** has the right times. 1.5 wrote it as many times too long as the sample rate has kHz, 48 times at 48 kHz. Such files have to be made again.
- Chunks have to come in the order in which an encoder gives them out. A chunk whose time goes back further than its stream allows throws; 1.5 changed its time.
- The header is written when every track has its first chunk, so `read()` returns nothing before that. For a track that has a `description` but no chunk it waits for 10 seconds of media, or until `flush()`. A `description` that is wrong, or missing where the chunks do not have the same data in them, is an error that names the track.
- Tracks that the file cannot hold, for example MP3 at 8 kHz in MP4, are refused by `addAudioTrack()` or `addVideoTrack()`, and so is a chunk whose time the file cannot hold. In MP4 that is one that comes too long after the one before it: 6.6 hours without a `framerate`, about 5 hours with 30, and 35 minutes with `framerate: 0`. The muxer stays usable.
- H.264 and H.265 whose size or codec settings change in the middle of a track, for example after `configure()` with another size, throw in MKV and fragmented MP4, which cannot hold a second `description`. 1.5 wrote files whose second part could not be decoded. Start a new file, or use `Mp4Muxer` without `fragmented`, for H.265 with `sampleEntry: 'hev1'` in `addVideoTrack()`.
- After an error in the middle of writing `state` is `'failed'`, and the methods that write report the same error until you call `close()`.
- A streaming muxer does not wait longer than 10 seconds of media for a track that has nothing.
- `finalize()` without any chunk throws for WebM, MKV and fragmented MP4 when a track needs a `description` and has none, for example Opus or H.264.
- The arrays of `finalize()` and `read()` can be sent to another thread: `postMessage(file, [file.buffer])`. 1.5 refused that, and a file that went there in another way was freed with the thread that made it.
- Fragmented MP4 with `streaming` has a fragment about every second, not only at key frames, and no index (`mfra`) at the end.
- B-frames have the right times in WebM and MKV.
- Opus starts earlier by the delay that its `description` names: chunks that you number from 0 are read back from -6500 µs.
- `flush()` of a streaming muxer ends the current fragment, so `read()` then has everything.
- H.265 in MP4 has the sample entry `hvc1`, which Apple's players need, also when the `description` only comes with the first chunk. 1.5 wrote `hev1` then. Chunks with `format: 'annexb'` or with alpha still give `hev1`.
- A chunk without `duration` lasts as long as the shorter of the two before it, so a pause does not count twice. So the duration of a WebM or MKV file is right when its chunks have none. 1.5 counted 33 ms for the last one.
- An MP4 video that starts before 0 stays in sync with the audio, also when its chunks have no `duration`. If the frame rate is uneven, give each chunk its real `duration`: the muxer has to know how long the picture at 0 is shown.
- The rotation, flip and display aspect ratio of the first `decoderConfig` are written into the file, so players turn it or stretch it. They were lost. A later chunk with others throws.
- `MkvMuxer` takes `ulaw` and `alaw`.
- MP4 video tracks without a `framerate` count in 1/90000 s, not 1/15360 s, so timestamps are at most 6 µs off. `framerate: 0` keeps every microsecond, as before.

## Hardware acceleration

- `hardwareAcceleration: 'prefer-hardware'` tries every encoder or decoder of the platform and falls back to software. Only an encoder on macOS that opened and then fails is an error. On Linux and Windows 1.5 always ended in software.
- `'no-preference'` uses hardware only for encoding on macOS. `VideoDecoder` then works in software everywhere.
- With an FFmpeg of your own that has VAAPI, `getPreferredHardwareAccelerator()` prefers `cuda` to `vaapi` on Linux.
- `getHardwareAccelerators()` lists `amf` as well, and `dxva2` is never the preferred one.
- `resetHardwareFallbackState()` also looks for devices that were missing before.

## Errors, events and lifetime

- Wrong arguments are `TypeError`s: unknown enum values, `NaN`, numbers that do not fit, callbacks that are no functions. 1.5 threw plain `Error`s for some and accepted others. `null` counts as 0 where a number is wanted, an index beyond the data is a `RangeError`, and the muxers throw a plain `Error` for a track that they cannot write.
- Errors while encoding video are always `OperationError`s, as in Chrome; some were `EncodingError`s, for example when a frame could not be scaled. Error messages contain FFmpeg's text only once, and many of those about wrong arguments have the words of Chrome.
- After `configure()` with an unsupported config, `state` is `'configured'` until the error callback runs. `reset()` cancels that error.
- Outputs arrive while a `flush()` is pending. In 1.5 all of them came when it ended, so a long `flush()` needed the memory for all frames.
- `flush()` rejects with the same error object that the `error` callback gets.
- A codec pauses while 32 MB or more in at least 4 outputs wait for your code, so it does not fill the memory when you are slow.
- Timers, I/O and other codecs get their turn between the callbacks of a busy codec or demuxer. 1.5 let them wait while up to 1000 callbacks ran, or all those of a `flush()`.
- A callback that runs the event loop itself, as the package `deasync` does, gets no results of other codecs and demuxers meanwhile.
- Callbacks see the `AsyncLocalStorage` stores that were set when the codec or demuxer was made, in every version of Node.js. In 1.5 there were none from Node.js 24 on, and a store that referred to the codec was never collected.
- **An exception in your output callback** is an uncaught exception, which ends the process unless you handle `uncaughtException`, and `flush()` resolves. In 1.5 `flush()` rejected with it, and the process went on. Catch errors inside the callback.
- A codec that is not referenced any more is collected, also without `close()`. One that still has work finishes it first.
- **A codec with work keeps the process alive** until your code has got all results. In 1.5 a program could end without its last outputs, with exit code 0. `process.exit()` still ends at once.
- `close()` waits for the FFmpeg call in progress for at most a second.
- Classes that are called without `new` throw `TypeError`.
- Objects of another version of the package in the same process are refused. 1.5 does not check: an object of this version that is given to 1.5 can crash the process. Update every copy of the package in your project at once; `npm ls @napi-rs/webcodecs` lists them.
- `addEventListener()` honours `signal` and takes objects with `handleEvent()`; its types allow a boolean as the third argument. Other values than functions, objects, `null` and `undefined` are `TypeError`s.
- `dispatchEvent()` takes `Event` objects, and returns `false` when a listener called `preventDefault()`.
- Getters and methods that are called on an object of another class throw `TypeError`.
- `Object.prototype.toString.call(frame)` gives `[object VideoFrame]`, and so on for all classes.
- The garbage collector knows how much memory frames, `AudioData`, chunks, codecs, muxers, demuxers and image decoders keep. It frees the ones that nobody closed sooner.
- Encoding needs less memory. On Linux with glibc, up to 64 MB of the memory of closed frames stays for the next ones, and the rest goes back to the system.
- The log goes to stderr instead of stdout. A `WEBCODECS_LOG` that does not parse is reported and ignored; it ended the process. An empty one is no log; it logged errors. `ffmpeg=debug` and `ffmpeg=trace` show the finer messages of FFmpeg, which never came.
- Methods that return a promise reject for every wrong argument. In 1.5 `isConfigSupported()`, `ImageDecoder.decode()`, `ImageDecoder.isTypeSupported()`, and `load()`, `loadBuffer()` and `demuxAsync()` of the demuxers could throw.

## Types and platforms

- macOS on x64 has to be 10.15 or newer. It was 10.13.
- The types of `@napi-rs/webcodecs/polyfill` need TypeScript 5.8 or newer when a project also uses the `dom` library.
- In a TypeScript project with the `dom` library, the `colorSpace` of the decoder configs that demuxers and encoders give out has the types of that library. The configs fit the globals and other packages now, but a comparison with `'pq'`, `'hlg'` or `'bt2020'`, which `dom` lacks, has to compare strings: `String(config.colorSpace?.transfer) === 'pq'`.
- `state` of demuxers and muxers is a `DemuxerState` or `MuxerState`, not a `string`, and both have the new value `'failed'`. `trackType` of a demuxer's track and `alpha` of `VideoFrameInit` are unions of their values too.
- `codedWidth` and `codedHeight` in the video config of a demuxer are optional.
- `sampleRate` and `numberOfChannels` are required in `AudioDecoderConfigOutput`, so the config of an `AudioEncoder` fits `AudioDecoder.configure()`.
- `ImageDecodeResult` is an interface, and `'srgb'` is not in `VideoTransferCharacteristics`.