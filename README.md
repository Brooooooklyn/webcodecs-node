# @napi-rs/webcodecs

[![CI](https://github.com/Brooooooklyn/webcodecs-node/actions/workflows/CI.yml/badge.svg)](https://github.com/Brooooooklyn/webcodecs-node/actions/workflows/CI.yml)

WebCodecs API implementation for Node.js using FFmpeg, built with [NAPI-RS](https://napi.rs).

## Features

- **W3C WebCodecs API compliant** - Full implementation of the WebCodecs specification with native `DOMException` errors
- **Video encoding/decoding** - H.264, H.265 (with Alpha), VP8, VP9 (with Alpha), AV1
- **Encoding Alpha channel** - VP9 and HEVC alpha encoding/decoding with transparency support (See [canvas-to-video.js](example/canvas-to-video.js) example and [video.html](example/video.html))
- **Audio encoding/decoding** - AAC, Opus, MP3, FLAC, Vorbis, PCM variants
- **Container muxing/demuxing** - MP4, WebM, MKV containers with seeking support
- **Image decoding** - JPEG, PNG, WebP, GIF, BMP, AVIF, JPEG XL
- **Canvas integration** - Create VideoFrames from `@napi-rs/canvas` for graphics and text rendering
- **Hardware acceleration** - Encoding and decoding with VideoToolbox (macOS), NVENC/NVDEC (NVIDIA), AMF (AMD), Media Foundation and Direct3D 11 (Windows), with automatic fallback to software. See [Hardware Acceleration](#hardware-acceleration)
- **Cross-platform** - macOS, Windows, Linux (glibc/musl, x64/arm64/armv7)
- **Structured logging** - FFmpeg logs redirected to Rust `tracing` crate for easy integration

## Installation

```bash
bun add @napi-rs/webcodecs
# or
pnpm add @napi-rs/webcodecs
# or
yarn add @napi-rs/webcodecs
```

### Optional: Canvas Integration

For creating VideoFrames from canvas content, install `@napi-rs/canvas`:

```bash
npm install @napi-rs/canvas
```

## Quick Start

### Video Encoding

```typescript
import { VideoEncoder, VideoFrame } from '@napi-rs/webcodecs'

const encoder = new VideoEncoder({
  output: (chunk, metadata) => {
    console.log(`Encoded ${chunk.type} chunk: ${chunk.byteLength} bytes`)
  },
  error: (e) => console.error(e),
})

encoder.configure({
  codec: 'avc1.420028', // H.264 Baseline, level 4.0
  width: 1920,
  height: 1080,
  bitrate: 5_000_000,
  hardwareAcceleration: 'prefer-hardware', // Use GPU when available
  latencyMode: 'realtime', // Optimize for low latency
})

// Create and encode frames
const frameData = new Uint8Array(1920 * 1080 * 4) // RGBA
const frame = new VideoFrame(frameData, {
  format: 'RGBA',
  codedWidth: 1920,
  codedHeight: 1080,
  timestamp: 0,
})

encoder.encode(frame)
frame.close()

// Force a keyframe for seeking/streaming
const frame2 = new VideoFrame(frameData, {
  format: 'RGBA',
  codedWidth: 1920,
  codedHeight: 1080,
  timestamp: 33333, // 30fps
})
encoder.encode(frame2, { keyFrame: true }) // Force I-frame
frame2.close()

await encoder.flush()
encoder.close()
```

### Video Decoding

```typescript
import { VideoDecoder, EncodedVideoChunk } from '@napi-rs/webcodecs'

const decoder = new VideoDecoder({
  output: (frame) => {
    console.log(`Decoded frame: ${frame.codedWidth}x${frame.codedHeight}`)
    frame.close()
  },
  error: (e) => console.error(e),
})

decoder.configure({
  codec: 'avc1.42001E',
  codedWidth: 1920,
  codedHeight: 1080,
})

// Decode chunks
const chunk = new EncodedVideoChunk({
  type: 'key',
  timestamp: 0,
  data: encodedData,
})

decoder.decode(chunk)
await decoder.flush()
decoder.close()
```

### Audio Encoding

```typescript
import { AudioEncoder, AudioData } from '@napi-rs/webcodecs'

const encoder = new AudioEncoder({
  output: (chunk, metadata) => {
    console.log(`Encoded audio: ${chunk.byteLength} bytes`)
  },
  error: (e) => console.error(e),
})

encoder.configure({
  codec: 'opus',
  sampleRate: 48000,
  numberOfChannels: 2,
  bitrate: 128000,
})

const audioData = new AudioData({
  format: 'f32-planar',
  sampleRate: 48000,
  numberOfFrames: 1024,
  numberOfChannels: 2,
  timestamp: 0,
  data: new Float32Array(1024 * 2),
})

encoder.encode(audioData)
audioData.close()

await encoder.flush()
encoder.close()
```

### Image Decoding

```typescript
import { ImageDecoder } from '@napi-rs/webcodecs'
import { readFileSync } from 'fs'

const imageData = readFileSync('image.png')
const decoder = new ImageDecoder({
  data: imageData,
  type: 'image/png',
})

const result = await decoder.decode()
console.log(`Image: ${result.image.codedWidth}x${result.image.codedHeight}`)
result.image.close()
decoder.close()
```

When `data` is a `ReadableStream`, `ImageDecoder` accumulates every chunk so it
can re-probe the growing input. This buffer currently has no fixed limit, so
applications should bound or reject unexpectedly large streams before passing
them to the decoder.

### Container Demuxing

Read encoded video/audio from MP4, WebM, or MKV containers:

```typescript
import { Mp4Demuxer, VideoDecoder, AudioDecoder } from '@napi-rs/webcodecs'

// Create decoder instances
const videoDecoder = new VideoDecoder({
  output: (frame) => {
    console.log(`Decoded frame: ${frame.timestamp}`)
    frame.close()
  },
  error: (e) => console.error(e),
})

const audioDecoder = new AudioDecoder({
  output: (data) => {
    console.log(`Decoded audio: ${data.timestamp}`)
    data.close()
  },
  error: (e) => console.error(e),
})

// Create demuxer with callbacks
const demuxer = new Mp4Demuxer({
  videoOutput: (chunk) => videoDecoder.decode(chunk),
  audioOutput: (chunk) => audioDecoder.decode(chunk),
  error: (e) => console.error(e),
})

// Load from file or buffer
await demuxer.load('./video.mp4')
// or: await demuxer.loadBuffer(uint8Array)

// Configure decoders with extracted configs
videoDecoder.configure(demuxer.videoDecoderConfig)
audioDecoder.configure(demuxer.audioDecoderConfig)

// Get track info
console.log(demuxer.tracks) // Array of track info
console.log(demuxer.duration) // Duration in microseconds

// Demux all packets (calls callbacks)
demuxer.demux()

// Or demux in batches
demuxer.demux(100) // Demux up to 100 packets

// Seek to timestamp (microseconds)
demuxer.seek(5_000_000) // Seek to 5 seconds

demuxer.close()
```

### Container Muxing

Write encoded video/audio to MP4, WebM, or MKV containers:

```typescript
import { Mp4Muxer, VideoEncoder, AudioEncoder } from '@napi-rs/webcodecs'
import { writeFileSync } from 'fs'

// Create muxer
const muxer = new Mp4Muxer({ fastStart: true })

// Track description will be set from encoder metadata
let videoDescription: Uint8Array | undefined

// Create encoder that feeds into muxer
const videoEncoder = new VideoEncoder({
  output: (chunk, metadata) => {
    // Capture codec description from first keyframe
    if (metadata?.decoderConfig?.description) {
      videoDescription = metadata.decoderConfig.description
    }
    muxer.addVideoChunk(chunk, metadata)
  },
  error: (e) => console.error(e),
})

videoEncoder.configure({
  codec: 'avc1.42001E',
  width: 1920,
  height: 1080,
  bitrate: 5_000_000,
})

// Add tracks before adding chunks
muxer.addVideoTrack({
  codec: 'avc1.42001E',
  width: 1920,
  height: 1080,
})

// Encode frames...
// videoEncoder.encode(frame)

await videoEncoder.flush()

// Finalize and write output
const mp4Data = muxer.finalize()
writeFileSync('output.mp4', mp4Data)
muxer.close()
```

#### Streaming Muxer Mode

For live streaming or large files, use streaming mode:

```typescript
import { Mp4Muxer } from '@napi-rs/webcodecs'

const muxer = new Mp4Muxer({
  fragmented: true, // Required for MP4 streaming
  // Maximum bytes returned by each read(); this is not a memory limit.
  streaming: { bufferCapacity: 256 * 1024 },
})

muxer.addVideoTrack({ codec: 'avc1.42001E', width: 1920, height: 1080 })

// Add chunks as they arrive
muxer.addVideoChunk(chunk, metadata)

// Read available data incrementally
const data = muxer.read()
if (data) {
  stream.write(data)
}

// Check when finished
if (muxer.isFinished) {
  stream.end()
}
```

Streaming writes are queued in a growable native buffer so `addVideoChunk()`
and `addAudioChunk()` never wait for JavaScript to call `read()`. Applications
must drain `read()` regularly; an indefinitely stalled consumer can retain the
entire muxed output in memory. `bufferCapacity` controls only the maximum size
of each returned read chunk.

### VideoFrame from Canvas

Create VideoFrames from `@napi-rs/canvas` for graphics, text rendering, or image compositing:

```typescript
import { VideoFrame } from '@napi-rs/webcodecs'
import { createCanvas } from '@napi-rs/canvas'

const canvas = createCanvas(1920, 1080)
const ctx = canvas.getContext('2d')

// Draw graphics
ctx.fillStyle = '#FF0000'
ctx.fillRect(0, 0, 1920, 1080)
ctx.fillStyle = '#FFFFFF'
ctx.font = '48px sans-serif'
ctx.fillText('Hello WebCodecs!', 100, 100)

// Create VideoFrame from canvas (timestamp required per W3C spec)
const frame = new VideoFrame(canvas, {
  timestamp: 0,
  duration: 33333, // optional: frame duration in microseconds
})

console.log(frame.format) // 'RGBA'
console.log(frame.codedWidth, frame.codedHeight) // 1920, 1080

// Use with VideoEncoder (see Video Encoding section)
frame.close()
```

**Note:** Canvas pixel data is copied as RGBA format with sRGB color space.

### Native float canvas interop

Native canvas providers can retain RGBA16Float images with
`createVideoFrameFromRGBA16Float(data, init)`. `data` contains tightly packed
RGBA half-float bit patterns in a `Uint16Array`, with four
components per coded pixel. The native frame copies the input once; clones share
immutable storage, and closing one frame leaves its clones usable. Supply the
image color space in `init.colorSpace`; the default is full-range sRGB.

These frames have `format === null`. Public `allocationSize()` throws and
`copyTo()` rejects with `NotSupportedError`, including requests for an explicit
eight-bit format. `copyVideoFrameRGBA16Float(frame)` gives native image consumers
an independent copy of the half-float bits without changing that public contract.
It returns the whole coded image (`codedWidth * codedHeight * 4` values) and
ignores `visibleRect`.
These functions are module exports rather than additions to `VideoFrame.prototype`.
Native GPU consumers can use `registerVideoFrameCloseObserver(frame, callback)`
to expire their retained textures synchronously when that frame is explicitly
closed. Clones have independent observers. Collecting a frame wrapper releases
its observers while independently retained GPU images remain usable.

The FFmpeg encoder cannot consume this opaque image resource. `encode()` queues
the input normally, then reports a native `OperationError`, rejects pending
`flush()` calls with the same error, and closes the encoder without output.
This interop does not implement WebGPU external-texture import or cross-worker
frame transport.

## Supported Codecs

### Video

| Codec | Codec String            | Encoding | Encoding Alpha | Decoding | Decoding Alpha |
| ----- | ----------------------- | -------- | -------------- | -------- | -------------- |
| H.264 | `avc1.*`                | ✅       | 🙅🏻‍♀️             | ✅       | 🙅🏻‍♀️             |
| H.265 | `hev1.*`, `hvc1.*`      | ✅       | ✅¹            | ✅       | ✅             |
| VP8   | `vp8`                   | ✅       | 🙅🏻‍♀️             | ✅       | 🙅🏻‍♀️             |
| VP9   | `vp09.*`, `vp9`         | ✅       | ✅             | ✅       | ✅             |
| AV1   | `av01.*`, `av01`, `av1` | ✅       | 🙅🏻‍♀️             | ✅       | 🙅🏻‍♀️             |

**Note:** Short form codec strings (`vp9`, `av01`, `av1`) are accepted for compatibility with browser implementations.

¹ **HEVC Alpha Encoding Limitations:**

- Requires software encoder (libx265) - `hardwareAcceleration: 'prefer-hardware'` is not supported together with it
- Hardware encoders are not used for alpha
- Only YUVA420P (8-bit) and YUVA420P10 (10-bit Main 10 profile) pixel formats supported

**Legend:**

- ✅ Feature supported
- 🙅🏻‍♀️ Feature not supported by codec format
- ❓ Feature supported by codec format but not yet implemented

### Audio

| Codec  | Codec String | Encoding | Decoding |
| ------ | ------------ | -------- | -------- |
| AAC    | `mp4a.40.2`  | ✅       | ✅       |
| Opus   | `opus`       | ✅       | ✅       |
| MP3    | `mp3`        | ✅       | ✅       |
| FLAC   | `flac`       | ✅       | ✅       |
| Vorbis | `vorbis`     | ❌       | ✅       |
| PCM    | `pcm-*`      | ❌       | ✅       |

### Image

| Format  | MIME Type    | Decoding |
| ------- | ------------ | -------- |
| JPEG    | `image/jpeg` | ✅       |
| PNG     | `image/png`  | ✅       |
| WebP    | `image/webp` | ✅       |
| GIF     | `image/gif`  | ✅       |
| BMP     | `image/bmp`  | ✅       |
| AVIF    | `image/avif` | ✅       |
| JPEG XL | `image/jxl`  | ✅       |

### Containers

| Container | Video Codecs                | Audio Codecs                 | Demuxer       | Muxer       |
| --------- | --------------------------- | ---------------------------- | ------------- | ----------- |
| MP4       | H.264, H.265, AV1           | AAC, Opus, MP3, FLAC         | `Mp4Demuxer`  | `Mp4Muxer`  |
| WebM      | VP8, VP9, AV1               | Opus, Vorbis                 | `WebMDemuxer` | `WebMMuxer` |
| MKV       | H.264, H.265, VP8, VP9, AV1 | AAC, Opus, Vorbis, FLAC, MP3 | `MkvDemuxer`  | `MkvMuxer`  |

## Platform Support

Pre-built binaries are available for:

| Platform                 | Architecture |
| ------------------------ | ------------ |
| macOS                    | x64, arm64   |
| Windows                  | x64, arm64   |
| Linux (glibc)            | x64, arm64   |
| Linux (musl)             | x64, arm64   |
| Linux (glibc, gnueabihf) | armv7        |

On Windows x64, AV1 is encoded by rav1e, on all other platforms by libaom. With rav1e:

- Each chunk comes 13 frames late, even with `latencyMode: 'realtime'`.
- The first frame after a `flush()` is a key frame.
- `scalabilityMode` with temporal layers and `bitrateMode: 'quantizer'` are not supported, and neither are pictures smaller than 16x16.

## W3C Web Platform Tests Compliance

This implementation is validated against the [W3C Web Platform Tests](https://github.com/web-platform-tests/wpt) for WebCodecs.

### Ported Tests Status

| Status      | Count | Percentage |
| ----------- | ----- | ---------- |
| **Passing** | 573   | 99.1%      |
| **Skipped** | 5     | 0.9%       |
| **Failing** | 0     | 0%         |

**Skipped tests** are due to platform-specific features or edge cases.

### Tests Not Ported (Browser-Only)

19 WPT test files require browser APIs unavailable in Node.js:

| Category               | Tests | APIs Required                          |
| ---------------------- | ----- | -------------------------------------- |
| Serialization/Transfer | 5     | MessageChannel, structured clone       |
| WebGL/Canvas           | 5     | WebGL textures, ImageBitmap, Canvas 2D |
| Cross-Origin Isolation | 8     | COOP/COEP headers                      |
| WebIDL                 | 1     | IDL interface validation               |

See [`__test__/wpt/README.md`](./__test__/wpt/README.md) for detailed test status.

## Hardware Acceleration

`hardwareAcceleration` is a hint: a configuration that the hardware does not take is handled in software, so `isConfigSupported()` gives the same answer with and without a GPU.

| `hardwareAcceleration`    | VideoEncoder                                                  | VideoDecoder          |
| ------------------------- | ------------------------------------------------------------- | --------------------- |
| `prefer-hardware`         | Every hardware encoder of the platform in turn, then software | The same for decoders |
| `no-preference` (default) | macOS: hardware, then software. Everywhere else: software     | Software              |
| `prefer-software`         | Software                                                      | Software              |

The hardware encoders and decoders of Linux and Windows are written against FFmpeg's sources and tested with substitutes, but nobody has validated them on real GPUs for this package yet. That is why they are only used on request.

| Platform | Encoders, in the order they are tried                                           | Decoders, in the order they are tried |
| -------- | ------------------------------------------------------------------------------- | ------------------------------------- |
| macOS    | VideoToolbox (H.264, HEVC)                                                      | VideoToolbox                          |
| Linux    | NVENC (H.264, HEVC, AV1), VAAPI¹, Quick Sync¹                                   | NVDEC, VAAPI¹                         |
| Windows  | NVENC (H.264, HEVC, AV1), AMF (H.264, HEVC, AV1), Quick Sync¹, Media Foundation | Direct3D 11, NVDEC                    |

¹ Only in builds against an FFmpeg that has it. The FFmpeg of the published packages has neither VAAPI nor Quick Sync; on Windows arm64 it has Media Foundation and Direct3D 11 only, and on Linux armv7 none of these.

- **What goes to a hardware encoder**: 8-bit 4:2:0 video without alpha, without temporal layers (`scalabilityMode` `L1T2`, `L1T3`) and without `bitrateMode: 'quantizer'`. Everything else is encoded in software.
- **When hardware fails**: an encoder or decoder that does not open, or fails before its first output, is replaced by the next one, and the frames or chunks it got are processed again. The exception is an encoder on macOS that opened with `prefer-hardware` and then fails: that is an error, as in Chrome. An encoder that fails three times in a row is left alone for a minute; `resetHardwareFallbackState()` ends that early, and also looks again for devices that were missing.
- **Copies**: a `VideoFrame` lives in system memory. Encoding on hardware copies it to the device, NV12 and I420 without a conversion first where the encoder takes them, and a frame decoded on hardware is copied back. Nothing stays on the GPU between a decoder and an encoder.
- **Rate changes**: when `configure()` only changes the bitrate, NVENC and Quick Sync go on with the new one, NVENC with a key frame. The other hardware encoders are flushed and opened again.

`getHardwareAccelerators()` and `getAvailableHardwareAccelerators()` report the devices that open on this machine, and `getPreferredHardwareAccelerator()` the first of them that `prefer-hardware` would use. Whether a device takes a certain codec or size only shows when an encoder or decoder is opened on it.

### Configuration

```typescript
encoder.configure({
  codec: 'avc1.420028',
  width: 1920,
  height: 1080,
  // Hardware acceleration preference
  hardwareAcceleration: 'prefer-hardware', // 'no-preference' | 'prefer-hardware' | 'prefer-software'
  // Latency mode affects encoder tuning
  latencyMode: 'realtime', // 'quality' | 'realtime'
  // Alpha channel preservation (VP9 and HEVC only)
  alpha: 'discard', // 'keep' | 'discard' (default: 'discard')
})
```

- `latencyMode: 'realtime'` - Enables low-latency encoder options (fast presets, no lookahead, every packet right after its frame)
- `latencyMode: 'quality'` - Enables quality-focused options (slower presets, lookahead)
- `alpha: 'keep'` - Preserves alpha channel (VP9 and HEVC only), always in software. For HEVC, `hardwareAcceleration` must not be `'prefer-hardware'`

### Alpha Channel Encoding

Encode video with transparency using VP9 or HEVC:

```typescript
import { VideoEncoder, VideoFrame } from '@napi-rs/webcodecs'

const encoder = new VideoEncoder({
  output: (chunk, metadata) => {
    console.log(`Alpha chunk: ${chunk.byteLength} bytes`)
  },
  error: (e) => console.error(e),
})

// VP9 alpha - always encoded in software
encoder.configure({
  codec: 'vp09.00.10.08',
  width: 1920,
  height: 1080,
  alpha: 'keep',
})

// HEVC alpha - requires software encoder
encoder.configure({
  codec: 'hev1.1.6.L120.B0',
  width: 1920,
  height: 1080,
  alpha: 'keep',
  hardwareAcceleration: 'prefer-software', // 'prefer-hardware' is not supported with HEVC alpha
})

// Create frame with alpha channel (I420A format)
const width = 1920
const height = 1080
const frameData = new Uint8Array(width * height * 1.5 + width * height) // Y + U + V + A
const frame = new VideoFrame(frameData, {
  format: 'I420A',
  codedWidth: width,
  codedHeight: height,
  timestamp: 0,
})

encoder.encode(frame)
frame.close()
```

## Limitations

### Scalable Video Coding (SVC)

All scalability modes (L1Tx, L2Tx, L3Tx, S2Tx, S3Tx, and variants) are accepted and populate `metadata.svc.temporalLayerId` when temporal layers >= 2.

The W3C WebCodecs spec only defines `temporalLayerId` in `SvcOutputMetadata` - there is no `spatialLayerId` field in the spec. See [W3C WebCodecs §6.7](https://w3c.github.io/webcodecs/#encoded-video-chunk-metadata).

Note: This implementation computes temporal layer IDs algorithmically from frame index per W3C spec. FFmpeg is not configured for actual SVC encoding, so base layer frames are not independently decodable.

### Error Handling

Synchronous errors (e.g., calling `encode()` on a closed encoder) throw native `DOMException` instances that pass `instanceof DOMException` checks per W3C spec:

```typescript
try {
  encoder.encode(frame) // on closed encoder
} catch (e) {
  console.log(e instanceof DOMException) // true
  console.log(e.name) // "InvalidStateError"
}
```

Asynchronous error callbacks receive standard `Error` objects with the DOMException name in the message:

```typescript
const encoder = new VideoEncoder({
  output: (chunk) => {},
  error: (e) => {
    console.log(e.message) // "EncodingError: ..."
  },
})
```

### VideoFrame Format Conversion

`VideoFrame.copyTo()` and `VideoFrame.allocationSize()` support format conversion per W3C WebCodecs spec:

```typescript
const frame = new VideoFrame(i420Data, {
  format: 'I420',
  codedWidth: 1920,
  codedHeight: 1080,
  timestamp: 0,
})

// Get allocation size for RGBA output
const rgbaSize = frame.allocationSize({ format: 'RGBA' })

// Copy with format conversion (I420 → RGBA)
const rgbaBuffer = new Uint8Array(rgbaSize)
const layout = await frame.copyTo(rgbaBuffer, { format: 'RGBA' })

frame.close()
```

**Supported conversions:**

| Source Format                | Target Format          | Status               |
| ---------------------------- | ---------------------- | -------------------- |
| I420, I422, I444, NV12, NV21 | RGBA, RGBX, BGRA, BGRX | ✅                   |
| RGBA, RGBX, BGRA, BGRX       | RGBA, RGBX, BGRA, BGRX | ✅                   |
| RGBA, RGBX, BGRA, BGRX       | I420, I422, I444, NV12 | ❌ NotSupportedError |

Per WPT `videoFrame-copyTo-rgb.any.js`, RGB-to-YUV conversion throws `NotSupportedError`.

Like Chrome, `copyTo()` accepts an explicit `format` only for RGBA, RGBX, BGRA and BGRX. Any other `format`, even the frame's own, rejects with `NotSupportedError`; leave `format` out to copy in the frame's own format. `allocationSize()` still accepts the frame's own format. Invalid arguments and options make `copyTo()` reject the returned promise (with `TypeError` or `NotSupportedError`) instead of throwing. Only a call on an object that is not a `VideoFrame` still throws.

Custom layouts with overflow-inducing values (e.g., `offset: 2³²-2`) throw `TypeError` via checked arithmetic. The copy `rect` is validated against the output format. For YUV-to-RGB conversion, the read origin is then aligned down to the source chroma grid, as Chrome does.

### ImageDecoder Options

ImageDecoder supports all W3C spec options:

| Option                 | Status | Notes                                                                             |
| ---------------------- | ------ | --------------------------------------------------------------------------------- |
| `desiredWidth/Height`  | ✅     | Like Chrome: scales JPEG only, to M/8 of its size; other formats stay full size   |
| `preferAnimation`      | ✅     | `false`: GIF first frame only, AVIF still image; APNG/WebP ignore it, like Chrome |
| `colorSpaceConversion` | ✅     | `"default"` extracts color space metadata, `"none"` ignores it (Chromium-aligned) |

**Note:** `desiredWidth` and `desiredHeight` follow Chrome, not the spec. A missing one, or a 0, is no error: the desired size is then ignored. Chrome decodes a JPEG at M/8 of its size (rounded up), where M = ⌊8 × √(desired area / image area)⌋, or 8 when the desired area is at least the image's. A JPEG scaled this way is BGRX. When even 1/8 is too large (M = 0), `tracks.ready` rejects with `InvalidStateError` and the decoder closes. Like Chrome, libjpeg-turbo scales the JPEG while it decodes it.

**Note:** GIF and BMP are not decoded by FFmpeg, but by decoders that follow Chrome: Wuffs' rules for GIF, the `image` crate's for BMP. Every GIF frame is decoded; it lasts its delay (0 too) and starts when the frames before it end. A frame that fails to decode rejects with `RangeError`; once every frame failed, `decode()` rejects with `EncodingError` and the decoder closes.

### Per-Frame Quantizer Control

Per-frame quantizer control is available for VP9 and AV1 when using `bitrateMode: 'quantizer'`:

```typescript
encoder.configure({
  codec: 'vp09.00.10.08',
  width: 1920,
  height: 1080,
  bitrateMode: 'quantizer',
})

// Per-frame QP control (0-255 range per W3C WebCodecs spec)
encoder.encode(frame, { vp9: { quantizer: 128 } })
```

| Codec | Per-Frame QP | Notes                                                        |
| ----- | ------------ | ------------------------------------------------------------ |
| VP9   | ✅ Works     | Uses FFmpeg's dynamic qmax update mechanism                  |
| AV1   | ❌ No effect | FFmpeg's libaom wrapper doesn't support dynamic qmax updates |
| H.264 | ✅ Works     | Uses FFmpeg's frame quality mechanism (0-51 range)           |
| H.265 | ✅ Works     | Uses FFmpeg's frame quality mechanism (0-51 range)           |

**Note:** The 0-255 quantizer range for VP9/AV1 aligns with [Chromium's WebCodecs implementation](https://chromium-review.googlesource.com/c/chromium/src/+/7204065). Internally, values are converted to the 0-63 encoder range using `q_index / 4`.

## Logging

This library uses Rust's `tracing` crate for structured logging. Enable logging via the `WEBCODECS_LOG` environment variable:

```bash
# Enable all logs at info level
WEBCODECS_LOG=info node your-app.js

# Enable FFmpeg logs at debug level
WEBCODECS_LOG=ffmpeg=debug node your-app.js

# Enable WebCodecs codec errors at warn, FFmpeg at info
WEBCODECS_LOG=webcodecs=warn,ffmpeg=info node your-app.js

# Enable trace-level logging for everything
WEBCODECS_LOG=trace node your-app.js
```

### Log Targets

| Target      | Description                                                            |
| ----------- | ---------------------------------------------------------------------- |
| `ffmpeg`    | FFmpeg internal logs (codec initialization, encoding/decoding details) |
| `webcodecs` | WebCodecs API logs (codec errors, state transitions)                   |

### FFmpeg Log Level Mapping

| FFmpeg Level | Tracing Level |
| ------------ | ------------- |
| ERROR/FATAL  | `error`       |
| WARNING      | `warn`        |
| INFO         | `info`        |
| VERBOSE      | `debug`       |
| DEBUG/TRACE  | `trace`       |

Without `WEBCODECS_LOG` set, all logs are silently discarded.

## API Reference

This package implements the [W3C WebCodecs API](https://w3c.github.io/webcodecs/). Key classes:

- `VideoEncoder` / `VideoDecoder` - Video encoding and decoding with EventTarget support
- `AudioEncoder` / `AudioDecoder` - Audio encoding and decoding with EventTarget support
- `VideoFrame` - Raw video frame data (supports buffer data, existing VideoFrame, or `@napi-rs/canvas` Canvas)
- `AudioData` - Raw audio sample data
- `EncodedVideoChunk` / `EncodedAudioChunk` - Encoded media data
- `ImageDecoder` - Static image decoding
- `VideoColorSpace` - Color space information
- `Mp4Demuxer` / `WebMDemuxer` / `MkvDemuxer` - Container demuxing with seeking
- `Mp4Muxer` / `WebMMuxer` / `MkvMuxer` - Container muxing with streaming support

All encoders and decoders implement the `EventTarget` interface with `addEventListener()`, `removeEventListener()`, and `dispatchEvent()`.

For full API documentation, see the [W3C WebCodecs specification](https://w3c.github.io/webcodecs/).

## Development

### Requirements

- Rust (latest stable)
- Node.js 18+
- pnpm
- NASM 2.15.05 or newer, for x86_64 builds (libjpeg-turbo's SIMD code): `brew install nasm`,
  `apt-get install nasm` (Ubuntu 22.04 or Debian 11 and newer) or `choco install nasm` (then
  add `C:\Program Files\NASM` to `PATH`), or set `NASM` to its path

The build downloads the pinned FFmpeg 9.0 release by default. If you opt out
of that download or set `FFMPEG_DIR`, the supplied FFmpeg headers and libraries
must be from FFmpeg 9.x; FFmpeg 8.x system/Homebrew installations are rejected
by the ABI guard.

### Build

```bash
pnpm install
pnpm build
```

### Test

```bash
pnpm test
```

### Lint

```bash
pnpm lint
cargo clippy
```

## License

The original project source is [MIT licensed](LICENSE). The prebuilt native
addons statically link GPL-enabled FFmpeg, x264, x265, and other libraries;
their distribution is subject to additional terms, including GPLv3.

Read [LICENSES.md](LICENSES.md), [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md),
and the outstanding [Corresponding Source work](SOURCE_DISTRIBUTION.md) before
redistributing the prebuilt packages. The MIT source license alone does not
cover the bundled native binaries.