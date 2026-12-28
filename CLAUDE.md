# @napi-rs/webcodecs - Project Context

The W3C WebCodecs API for Node.js: a native addon in Rust (napi-rs) with a statically linked FFmpeg. Behaviour follows the specification and, where that leaves room or Chrome differs, Chrome.

- **For users**: [README.md](README.md) (API, examples, supported codecs and options, limits), [CHANGELOG.md](CHANGELOG.md) and [docs/upgrading-from-1.5.md](docs/upgrading-from-1.5.md). Do not repeat their contents here; keep them right when behaviour changes. What users notice goes into the changelog, under the version that is not published yet (or "Unreleased"), compared with the last published version, not with an earlier commit. `__test__/readme.spec.ts` runs every TypeScript example of the README.
- **FFmpeg build**: [tools/build-ffmpeg/README.md](tools/build-ffmpeg/README.md) (tool, patches, how to make a release and move the pins).
- **Web Platform Tests**: [`__test__/wpt/README.md`](__test__/wpt/README.md) (results and known differences).
- **Licences**: [LICENSES.md](LICENSES.md). The source is MIT; the published binaries contain GPL code, so their complete source is published with them ([SOURCE_DISTRIBUTION.md](SOURCE_DISTRIBUTION.md)). See "Licences" below for what a change of dependencies needs.

## Architecture

Three layers. Each knows only the ones below it.

```
src/
├── ffi/                  # FFmpeg bindings, written by hand (no bindgen). accessors.c reads struct fields
├── codec/                # Safe wrappers and sessions, without knowledge of JS
│   ├── context.rs        # CodecContext; frame.rs, packet.rs, scaler.rs, resampler.rs: RAII wrappers
│   ├── picture_buffer.rs # The memory of pictures: used again, or given back to the system
│   ├── encoder/          # Video encoding: an EncoderPlan goes into an EncoderSession
│   │   ├── backend.rs        # The FFmpeg encoders and what each can really do (asked at run time)
│   │   ├── settings.rs       # A resolved configuration
│   │   ├── options.rs        # Settings to AVOptions, one pure function per encoder; options/hardware.rs
│   │   ├── open_encoder.rs   # One open FFmpeg encoder
│   │   ├── session.rs        # Frames in, packets out; opens, replaces and falls back between encoders
│   │   ├── timeline.rs       # Timestamps of the application and of the encoder
│   │   ├── picture.rs        # Size, format and sample range that the encoder takes
│   │   └── level.rs, x264_rate.rs
│   ├── audio/            # Audio encoding and decoding sessions; refusal.rs names the option at fault
│   ├── muxer.rs, demuxer.rs, decode_order.rs, io_buffer.rs, avio_context.rs   # Containers
│   ├── picture_times.rs  # Whether pictures come at an even rate, by their timestamps
│   ├── mp4_boxes.rs      # What FFmpeg does not tell of an MP4 file: whether it is an image, when its tracks end
│   ├── hwdevice.rs, hwframes.rs, media_foundation.rs                          # Hardware
│   ├── jpeg.rs           # Blink's JPEG decoder on Chrome's libjpeg-turbo (vendor/)
│   └── jxl_threads.rs    # The thread pool that FFmpeg's libjxl decoder gets, in place of libjxl's own
├── webcodecs/            # The classes that JS sees
│   ├── webidl.rs         # Conversion of every argument and dictionary, as WebIDL defines it
│   ├── buffer_source.rs  # Reads and writes ArrayBuffers and views safely
│   ├── error.rs, event_target.rs
│   ├── intrinsics.rs     # Values of the engine that are looked up at the load, and freed with the env
│   ├── js_ref.rs         # JsRef, the owner of a reference to a JS value
│   ├── external_memory.rs # What V8 knows of native memory; report it for every object that keeps much.
│   │                     # Codecs count with an estimate (CodecWork::memory()) and have a limit of their own
│   ├── codec_core.rs     # What the four codec classes share, see "Threads"
│   ├── codec_object.rs, codec_queue.rs, env_workers.rs
│   ├── callbacks.rs, async_scope.rs   # The callbacks of codecs and demuxers, and the async context they run in
│   ├── wake.rs           # What wakes the JS thread, and gives the event loop its turn
│   ├── closure.rs        # JS functions of closures
│   ├── video_encoder/, video_decoder.rs + video_decoder/, audio_encoder.rs, audio_decoder.rs
│   ├── video_frame.rs + video_frame/, audio_data.rs, encoded_video_chunk.rs, encoded_audio_chunk.rs
│   ├── bitstream/        # Codec strings, avcC/hvcC/av1C, parameter sets, NAL units, key frames
│   ├── decoded_frame.rs  # Which WebCodecs format a decoded AVFrame becomes
│   ├── image_decoder/    # ImageDecoder, one file per topic and format
│   ├── icc.rs, orientation.rs, apng.rs, webp.rs, gif_decoder.rs, bmp_decoder.rs, avif.rs, avif_rgb.rs, jxl.rs, animation.rs
│   │                     # Image containers as Chrome reads and draws them
│   ├── muxer_base.rs, muxer_config.rs, muxer_track.rs, muxer_extradata.rs, container_codec.rs
│   ├── demuxer_base.rs   # {mp4,webm,mkv}_{muxer,demuxer}.rs only name their containers
│   ├── demuxer_object.rs # The JS side of a demuxer: callbacks, pending outputs, tasks
│   ├── hardware.rs, hw_fallback.rs   # Detection and failures
│   └── module_load.rs    # What runs when the package is loaded into an env; class_shape.js: what napi-rs cannot give the classes
└── lib.rs                # Logging setup, exports, rules checked by unit tests

crates/pixel-simd/        # Pixel loops with SIMD paths
tools/build-ffmpeg/       # Builds the FFmpeg archives: patches/, tests/, src/, sources.json (every upstream revision)
tools/asan.sh, miri.sh    # The tests with AddressSanitizer and Miri
tools/source-archive/     # Collects the source of an FFmpeg release and of a version of the package
vendor/libjpeg-turbo/     # Chrome's version. The skill sync-chrome-vendor moves it and the ported rules
__test__/                 # ava specs; helpers/, fixtures/, integration/, wpt/ (upstream/ is unmodified)
```

`index.js` and `index.d.ts` are generated by the build and committed. `standard.d.ts` and `dts-header.d.ts` are written by hand.

## Commands

```bash
pnpm build             # Release build. Downloads the pinned FFmpeg archive unless FFMPEG_DIR is set
pnpm build:debug
pnpm test              # ava, about 4000 tests in 5 minutes on 4 cores
cargo test --lib       # Rust unit tests
pnpm typecheck
pnpm lint              # oxlint
pnpm format            # oxfmt and rustfmt
cargo clippy --all-targets
pnpm bench
```

A quick release build for tests: `CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 pnpm build`.

Memory errors are looked for in two ways, both in CI:

- `tools/asan.sh unit`, `tools/asan.sh build` and `tools/asan.sh test`: AddressSanitizer on the Rust unit tests and on all of ava, on Linux x64. The addon that it builds is only good for `tools/asan.sh test`. Node.js itself is not instrumented, so `tools/asan-node-api.c` checks every env and reference that goes to Node-API. It also collects garbage while every second env ends. FFmpeg's pools would hide that somebody reads an old frame, so there each decoded frame is copied out of them (`ffframe_leave_pool()`). Leaks are looked for in the unit tests and in the child processes that get `leakCheckingEnv()`.
- `tools/miri.sh`: Miri on `crates/pixel-simd`, with the scalar and the x86 paths. The unsafe code of the main crate calls FFmpeg or Node-API, which Miri cannot run.

Known failures (`test.failing`) are listed in the output of ava: differences from the specification or Chrome that are deliberate or cannot be fixed here. A few depend on the FFmpeg archive.

## FFmpeg

Static linking only. `build.rs` takes, in this order: `FFMPEG_DIR`, `ffmpeg-<target>/` in the repository, the pinned release archive (tag and SHA-256 of all 9 targets and of the source archive are in `build.rs`). A download that fails stops the build; only with `FFMPEG_SKIP_DOWNLOAD=1` it looks for another FFmpeg with pkg-config and in common paths.

- **Patches**: `tools/build-ffmpeg/patches/{ffmpeg,x265}`. They add private options to the encoder wrappers (temporal layers, a quantizer per frame, live rate changes) and fix hangs and crashes on broken files.
- **The code has to work with archives with and without the patches.** So capabilities are asked at run time (`codec/encoder/backend.rs`, `av_opt_find()`), never assumed. Tests ask `__test__/helpers/ffmpeg-archive.ts` what to expect, so that a feature that goes missing fails a test.
- The pinned archives (`ffmpeg-n9.0.2-webcodecs3`) have all of them. Those of `ffmpeg-n9.0.2-webcodecs2` have the patches of FFmpeg up to 0020 and those of x265 up to 0003. Without x265 0004, an HEVC encoder that gets no thread waits for ever while FFmpeg holds a lock that most other encoders and the decoders of Opus and JPEG XL need as well. Archives up to `ffmpeg-n9.0.2-brotli111` have no patches, decode AV1 with libaom instead of dav1d, and have slow (unoptimized) libjxl, zlib, libogg and libvorbis on Linux and macOS. Hangs on truncated JPEG XL and on self-referencing HEVC are kept away from FFmpeg in Rust; a few MP4 and Matroska files that are made to be slow or to take much memory are only fixed in FFmpeg.

| Target             | AV1 encoder | HEVC, H.264, VP8/9, audio, JPEG XL |
| ------------------ | ----------- | ---------------------------------- |
| Windows x64 (MSVC) | rav1e       | as everywhere                      |
| the 8 others       | libaom      | x265, x264, libvpx, ...            |

## Licences

- The notices of the Rust crates are made from `Cargo.lock` when the packages are prepared (`tools/rust-notices.mjs`). It fails for a crate without a license file.
- A library that is new, updated or linked in another way needs its license and the notices in its file headers in `licenses/` (with `manifest.json`) and in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), and its revision in `tools/build-ffmpeg/sources.json`.
- Code that is ported from another project keeps the notice of that project at the top of the file.
- The job `Release` in CI uploads the source archive of the version first, and stops if it cannot be downloaded without credentials.

## Rules for the code

### Values from JS

- Every argument and every dictionary goes through `webidl.rs`: `FromDictionary` for dictionaries, `Instance` for objects of our classes. Members are read once, in the order of WebIDL (alphabetical). `__test__/webidl-conversions.spec.ts` compares with Chrome.
- JS code runs in getters, `valueOf()`, in `webidl::check_new()` (`Symbol.hasInstance`), and **whenever a promise is made or settled** (`then`, `constructor`). Hold no lock there, look up buffers after the last getter, and start work that others wait for before the promise is made. `__test__/reentrancy.spec.ts` calls every method from inside every other.
- `worker.terminate()` can interrupt that code. A method that then returns an `Err` without a pending exception makes V8 forget it, and an endless loop in the worker never ends. So methods that make a promise go through `webidl::promise()` or `no_promise_when_env_ends()`, constructors that make a threadsafe function or call JS through `error::construct()`, and `error::error_value()` makes the errors (`error::unless_env_ends()` tells more). `Function::call()` of napi-rs takes the exception away, `apply()` leaves it.
- Buffers of JS are only touched through `buffer_source.rs`: inputs are copied at once, outputs are written before control returns to JS. New ones are made by `NewUint8Array`, `uint8_array_of()` and `new_array_buffer()`, in memory of V8. Nothing calls `napi_create_arraybuffer()`, which ends the process when V8 gets no memory. JS can move a buffer to another thread, which would then have memory that Node.js frees with our env.
- Every `#[napi]` function has `catch_unwind` (a unit test in `lib.rs` checks it), because a panic that leaves one ends the process. Every constructor calls `webidl::check_new()`, or throws `illegal_constructor()`.
- **A thread can have several envs, and an object can outlive the one that made it.** Every load of the `.node` file into a thread makes an env, and the classes of one load take the objects of another (they have the same type tags). So state per env is a map with the env as key, that a cleanup hook clears, and nothing keeps an env to use it after that. Values of the engine that are needed later go into `intrinsics.rs`. Every `napi_ref` has to be deleted once, because Node.js does not do it at the end of an env. So it belongs to a `JsRef`, to a `FunctionRef` of napi-rs or to `intrinsics.rs`, and to the env of the object that keeps it, not of the caller. The package can also be there as two files, each with `static`s of its own, so an object keeps a function pointer to the file that has something to do for it later (`ExternalMemory`, `CloseObservers`, `Wake`). `__test__/constructors.spec.ts` loads the package twice, and a copy of the file.
- **No `#[napi(async_iterator)]`**: the functions of its iterators have a raw pointer to the object, which nothing keeps alive. `class_shape.js` makes the iterators of the demuxers.
- Native objects have type tags with the version of the package: `build.ts` copies it from `package.json` into `Cargo.toml`.

### Untrusted data

Chunks, descriptions and files are hostile. Parsers in `bitstream/` and the image readers return `None` or an error, never read past the end, and refuse sizes and counts before they allocate. Sizes that go to FFmpeg as `int` are checked by `data_size()` in `codec/packet.rs`. After an FFmpeg call on a muxer or demuxer failed, its context is only freed (state `failed`).

`Frame::new_video()` holds what an earlier picture left in the memory. Write every sample (`__test__/picture-memory.spec.ts`).

### Errors

`DOMException`s with the names of the specification, `TypeError`s for wrong arguments, both made in `error.rs`. The text names the option at fault and what it may be. A configuration that is valid but not supported is `NotSupportedError` through the error callback, after the outputs of earlier work. Too few threads or too little memory for a codec is an `OperationError` there (`not_opened()`), because the next attempt can succeed.

## Threads

Each codec object runs FFmpeg on a worker thread of its own. The four classes share `codec_core.rs`; each adds its checks and a `CodecWork`, which owns the FFmpeg state and lives on the worker.

```
JS thread: Codec                                Worker thread: Worker<W: CodecWork>
  configure / encode / decode / flush
    -> CodecQueue: commands ------------------>   takes one command after the other
  one callback per wakeup
    <- CodecQueue: outputs, errors, flush results, in one order
```

- **The JS thread never waits for FFmpeg**, except in `close()` (at most 1 s), in the `seek()` of a demuxer (as long as the input goes on, at most 1 s for one read) and when the env ends (at most 5 s for all workers, so that no driver works on while the process exits). A thread that is left alone after that does no harm. The limits are in `env_workers.rs`.
- **`state` belongs to the JS thread.** `configure()` sets it to `configured` also for a config that turns out to be unsupported. An error closes the codec right before its callback runs.
- **`reset()`, `close()`, an error and the end of the env start a new generation** of the queue. Everything of an older one is dropped, including the `NotSupportedError` of a pending `configure()`. The new worker starts while the old one ends its last call, but a third one waits for that (`CodecQueue::enter()`), so a codec that is reset often does not have many FFmpeg states. An encoder that would stay in software because every hardware slot is taken waits for all before it (`CodecWork::is_exclusive()`). Nobody waits for a call longer than 1 s after its reset.
- **Outputs arrive while a `flush()` is pending**; it settles after the outputs before it. An exception in an output callback is an uncaught exception.
- **Backpressure**: the worker waits while 32 MiB or more in at least 4 outputs have not reached JS.
- **The queue size does not change during a dequeue event**, whatever the worker does meanwhile.
- **Lifetime**: callbacks are weak refs that a WeakMap entry of the codec keeps alive, so a callback that refers to its codec does not leak it. While `CodecQueue::is_busy()`, the codec and the event loop are kept alive; an idle codec keeps neither. `Drop` runs in the garbage collector and does not join the worker.
- **Threads wake JS with `Wake`** (`wake.rs`), not with a `ThreadsafeFunction` of napi-rs: at the end of an env, Node.js 24 leaks one that is still there, Node.js 22 frees it while another thread may be releasing it, and calls that are still queued leak. All of an env share one, because each keeps the `AsyncLocalStorage` stores that were set when it was made, and because Node.js runs up to 1000 calls of one before timers and I/O get their turn. Here they do after 10 ms, and codecs with outputs that wait take turns.
- **Callbacks run in the async context of the constructor** (`async_scope.rs`), held by an `AsyncResource` that only the WeakMap entry refers to. So what they throw is reported there too (`run_in()`), for `domain`s and the handlers of `uncaughtException`.
- **`worker.terminate()` lets every Node-API call fail from then on**, also in the middle of a constructor. So whatever has to be freed gets an owner with `Drop` before the next call (`Callbacks`). `Env::create_function_from_closure()` of napi-rs leaks then, so use `closure::function()`.
- **Node.js can free an env too early**, when V8 collects garbage while the env ends. `keep_env_for_late_finalizers()` in `module_load.rs` prevents it.

`VideoFrame.copyTo()` writes every byte on the JS thread before it returns, like Chrome. Conversions of 512K pixels or more are split over up to 4 scoped threads, for which it waits.

`ImageDecoder` and the demuxers do their work in tasks of napi-rs' tokio runtime. Inside such a task use `tokio::spawn` and `tokio::task::spawn_blocking`; the functions of napi-rs with these names panic when the env ends. Every read and every decode of an `ImageDecoder` needs a `Core` (`image_decoder/cores.rs`): there are as many for frames, and for reads, as the machine has. Hold none while waiting for JS or for data, and wait for one of those for frames only to decode: headers, frames that are kept and errors do not (`find_frame()` in `decode.rs`).

The modules `ffi`, `codec` and `webcodecs` are private, so rustc finds unused code. Methods of the exported classes that JS does not see are `pub(crate)`.

## Encoders: what is not obvious

- **Capabilities, not names**: `EncoderCapabilities::probe()` decides what is possible with the linked FFmpeg. A configuration that no encoder can honour is refused; nothing is ignored silently.
- **Rates follow the timestamps** of the frames (`timeline.rs`), not `framerate`. x264 cannot do that itself, so `x264_rate.rs` sets the rate of every frame. A change is spread over frames, because x264 spoils a frame that wants far more than its buffer holds.
- **Latency modes**: `realtime` has no lookahead, no B-frames and no periodic key frames. `quality` spends more time; only HEVC looks ahead and reorders.
- **x265 has one frame thread.** More of them save about 10 % of the time on 4 cores, but make the first pictures of a clip 1 to 2 dB worse, and x265 can then wait for ever at the end of an encode.
- **x264 with several threads is not deterministic** when it keeps a rate. Tests that compare bytes use pictures below 128 rows, or quantizers.
- **RGB frames in the size of the encoder** are converted to 8-bit 4:2:0 by `crates/pixel-simd/src/yuv420` (called from `picture.rs`), chroma from the mean of 2x2 pixels as in libyuv. swscale does the other sizes and formats.
- **Narrow HEVC**: pictures up to 32 samples wide use coding tree units of 16 and stay below level 5, where x265 crashes with them. A width of 16 needs the x265 patch.
- **One description per stream**: an encoder that is opened again for another pace or bitrate keeps the level and the frame rate of the first one (`declared` in `session.rs`). x265 has to know the real rates, so its new parameter sets are dropped (`continue_stream()`). A stream also stays with the encoder that it started with: hardware goes on without a slot if it lost its own during a `flush()`, and software does not change to hardware when a slot gets free or the settings begin to fit it (`hardware_out` in `session.rs`).
- **Fallback**: an encoder that fails before its first packet is replaced by the next candidate, and its frames are encoded again (`session.rs`).
- **FLAC and ALAC** have 24 or 16 bits per sample. The format of the first audio decides, so the encoder may be opened again before it (`fit_depth()` in `codec/audio/encoder.rs`).
- **Media Foundation**: FFmpeg gives its count of the platform back twice when the machine has no encoder for a codec, which stops the encoders on other threads. `codec/media_foundation.rs` takes one more before.
- **Hardware**: frames live in system memory and are uploaded. `no-preference` uses hardware on macOS only. NVENC/NVDEC on Linux and Media Foundation/D3D11 on Windows have been tested manually on NVIDIA RTX hardware; CI runs Linux and Windows without GPUs and the other backends (VAAPI, QSV, AMF) are only tested with substitutes.

## Decoders: what is not obvious

- The first chunk after `configure()` or `flush()` has to be one that decoding can start from; `video_decoder/key_chunk.rs` looks into the bitstream like Chrome.
- The first key chunk decides for the whole stream whether NAL units have start codes or lengths (`bitstream::stream_framing()`), because a length of 256 to 511 looks like a start code.
- A chunk is one access unit. H.264 without announced reordering is held back as far as the level allows, unless `optimizeForLatency` is set.
- FFmpeg refuses a picture when it cannot read some of the ITU-T T.35 metadata in it (HDR10+, captions). WebCodecs shows none of it, so `without_t35_metadata()` in `bitstream/av1.rs` and `without_long_hdr10_plus()` in `bitstream/hevc.rs` make padding of it before.
- The threads of a decoder are set when it is opened, for 1080p as long as no size is known. Each frame thread more is one more frame that FFmpeg holds back, so `session.rs` waits for those that are more than the size of the pictures needs (`limit_delay()`). For more threads it opens the decoder again, but only at a key frame, after the old one gave all its frames, and where no parameter set gets lost (`follow_picture_size()`, `follow_sps()`). If that fails, the old one goes on.
- Colours: a complete `colorSpace` in the config, else the stream, else BT.709 limited range.
- VP8/VP9 alpha is a second stream (`alphaSideData`), decoded when its picture comes out.
- Images: ported rules name the Chrome or library file that they follow. libjxl's own thread pool ends the process when it gets no thread, so build.rs does not link it, and FFmpeg gets the one in `codec/jxl_threads.rs`, by way of hidden functions in `accessors.c`: on Linux, a function that Rust exports under a name of libjxl can be replaced by that of another library in the process. A JPEG with damage in one of its scans can be read twice (`decode()` in `jpeg_blink.c`): Blink draws it once for each scan after the damage, and only the last pass shows. Frames are decoded on demand; at most 64 MiB of them are kept. An ICC profile only names the colours of a frame (`icc.rs`), by the rules of skcms and Skia; Chrome also converts pixels where no name fits.

## Containers: what is not obvious

- Chunks go in with their timestamps in microseconds, in decode order. `decode_order.rs` makes up the decode times and refuses what the file cannot hold, before it changes anything. Where the description does not say how far pictures are reordered, at the start or in the middle of a track, up to 16 chunks wait to show it.
- The time scale of MP4 video is 1/90000 without a framerate, microseconds with `framerate: 0`, else a multiple of the rate above 100000.
- FFmpeg's MP4 demuxer shows a track that starts before zero early, unless the picture that is on screen at zero starts there. So the first 8 chunks of such a video wait for each other (`push_picture()` in `decode_order.rs`). It is also early with signed composition offsets when the decode times start only 1 ms too soon, so such a file does without them (`Layout::Mp4`).
- FFmpeg's MP4 demuxer leaves out the last two composition offsets when it moves decode times before the presentation. So a demuxer only gives the decode time of its chunks to a muxer when the key frame leaves room for the reordering that the description allows (`leaves_room()` in `demuxer_base.rs`). Else the muxer makes them up.
- FFmpeg's MP4 demuxer seeks by decode times, less an offset that it does not tell. `Source::seek_mp4()` in `demuxer_base.rs` looks at the key frame that it found and at the index, and tries other times when that one is shown after the target or the next one could be right too. The index of a file with a global fragment index (`sidx`) is loaded in parts, so there the same time can lead elsewhere later, and a first read right after a load can have a wrong time: seek again when `index_size()` changed.
- Rotation, flip and aspect ratio come from the `decoderConfig` of the first chunk (`Display` in `muxer_track.rs`) and go into the display matrix and the sample aspect ratio. Demuxers leave out what a `VideoFrame` cannot be shown with. The ratio of a container is about the size that the container gives, before the cropping of the bitstream.
- Encoder delay of audio: files start at a negative time, as an edit list (MP4) or `CodecDelay` (Matroska). FFmpeg does not move the timestamps for a delay in a tag of iTunes, so the demuxer does (`late` in `StreamInfo`).
- States: muxer `configuring -> muxing -> finalized -> closed`, demuxer `unloaded -> ready -> demuxing -> ended -> closed`. `failed` is reached from any state in which FFmpeg is called, keeps the first error, and only `close()` leaves it.
- FFmpeg marks H.264 pictures of intra slices as key frames, whatever the file says, guesses a duration from the bit rate, and gives a packet that the file ends in as if it were whole. `DemuxerContext::open()` and `read_packet()`, and `is_key_frame()` in `demuxer_base.rs` correct these. `seek()` goes back one key frame after the other while it finds pictures that are none, until it has read 256 MiB. Then it takes the first one.
- `duration` is when the last chunk ends, from zero, for a track and for the file. FFmpeg's values have another meaning for each kind of MP4 file, and leave out the reordering of the last pictures and the edits of fragments. So `Movie::end_of_track()` in `codec/mp4_boxes.rs` computes it from the boxes: the end of the last samples (of the table in the header, or of the last fragments), then the edit list. It uses nothing that FFmpeg found out by reading packets, and only the start and the end of long tables. Where it finds no answer (a compressed header, damage), FFmpeg's values from the header count, and it never makes a `load()` fail. What is not known is left out: the tracks of Matroska, and fragments from a pipe. `Rereadable` in `io_buffer.rs` keeps the start of a pipe, so that its header can be read twice.
- FFmpeg makes up the duration of a packet without one from a frame rate, and does not tell. `ffstream_set_rate_of_one_unit()` lets it be one unit in Matroska, so that those of the file are known, and stay. For codecs whose bitstream names a rate as well, `ffstream_mark_time_base()` does it, and FFmpeg's time bases are wrong except in a seek. FFmpeg then cannot tell when it has seen 5 s of a video, so `next_round()` in `ffi/accessors.c` does, by the timestamps, and ends the search after 1000 packets of a video, because FFmpeg's work grows with their square. For the others, `find_even_durations()` in `codec/demuxer.rs` decides once, from the timestamps of the packets that FFmpeg read to open the file, whether the pictures come at an even rate (`codec/picture_times.rs`). Else they have none. So a chunk always has the same duration. More is only read of a file, never of a pipe, which may pause there (`fffmt_find_stream_info()` counts what FFmpeg has). `restore_duration()` takes the durations of VP8 and VP9 in MP4 from the index, because FFmpeg drops them, but only when no fragment that is not read yet can lie between two entries (`LateFragments` in `mp4_boxes.rs`).
- Demuxers only accept their own container (`Mp4Demuxer` refuses AVIF and HEIF) and never open URLs or other files (`container-security.spec.ts`).

## Logging

`WEBCODECS_LOG=<target>=<level>,...` or a level, with the targets `ffmpeg` and `webcodecs`, to stderr, set up in `src/lib.rs`. FFmpeg's messages go through `ffmpeg_log_callback()`; its level follows the filter.

## Known limitations

1. Temporal layers for H.264 and AV1, quantizer mode for AV1, quantizers together with alpha for VP9 and HEVC, and rate changes without a key frame for VP9 and AV1 need the patches, which the pinned archives have. Spatial layers are refused.
2. Windows x64 encodes AV1 with rav1e: 13 frames of delay, no layers, no quantizers.
3. HEVC alpha is software only (x265), 4:2:0 with 8 or 10 bits.
4. HEVC screen content coding is refused.
5. H.264 pictures that are lost to damage are only logged; HEVC ones are an error in software decoding.
6. `AudioEncoder` converts input that differs from its config; the specification makes it an error.
7. An `ImageDecoder` whose `ReadableStream` neither goes on nor ends is only freed by `close()`: its pending `read()` keeps it.
8. Nothing can be transferred or cloned to another thread with `postMessage()`.