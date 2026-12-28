# @napi-rs/webcodecs

[![CI](https://github.com/Brooooooklyn/webcodecs-node/actions/workflows/CI.yml/badge.svg)](https://github.com/Brooooooklyn/webcodecs-node/actions/workflows/CI.yml)

The [W3C WebCodecs API](https://w3c.github.io/webcodecs/) for Node.js, with FFmpeg as the backend, built with [NAPI-RS](https://napi.rs).

## Features

- **WebCodecs as in the browser** - the classes, configs, errors and event order of the specification, checked against the Web Platform Tests and Chrome
- **Video encoding and decoding** - H.264, H.265, VP8, VP9 and AV1, with 8, 10 and 12 bits, and alpha for H.265, VP8 and VP9
- **Audio encoding and decoding** - AAC, Opus, MP3, FLAC, Vorbis, ALAC, AC-3 and PCM
- **Containers** - read and write MP4, WebM and MKV, as files, from memory or as a live stream
- **Image decoding** - JPEG, PNG, WebP, GIF, BMP, AVIF, JPEG XL
- **Canvas integration** - `VideoFrame`s from `@napi-rs/canvas`
- **Hardware acceleration** - with automatic fallback to software, see [Hardware Acceleration](#hardware-acceleration)
- **Nothing to install** - prebuilt for macOS, Windows and Linux (glibc and musl; x64, arm64 and armv7)

See the [changelog](CHANGELOG.md) for what is new. Coming from version 1.5? See [Upgrading from 1.5](docs/upgrading-from-1.5.md).

## Installation

```bash
npm install @napi-rs/webcodecs
# or
pnpm add @napi-rs/webcodecs
# or
yarn add @napi-rs/webcodecs
# or
bun add @napi-rs/webcodecs
```

It needs Node.js `^22.20 || ^24.12 || >=25`. To make `VideoFrame`s from a canvas, install `@napi-rs/canvas` as well.

## Quick Start

### Video Encoding

```typescript
import { VideoEncoder, VideoFrame } from '@napi-rs/webcodecs'

const encoder = new VideoEncoder({
  output: (chunk, metadata) => {
    console.log(`${chunk.type} chunk at ${chunk.timestamp} us: ${chunk.byteLength} bytes`)
  },
  error: (e) => console.error(e),
})

encoder.configure({
  codec: 'avc1.420028', // H.264 Baseline, level 4.0
  width: 1920,
  height: 1080,
  bitrate: 5_000_000,
  framerate: 30,
  latencyMode: 'realtime',
})

const pixels = new Uint8Array(1920 * 1080 * 4)
for (let i = 0; i < 30; i++) {
  const frame = new VideoFrame(pixels, {
    format: 'RGBA',
    codedWidth: 1920,
    codedHeight: 1080,
    timestamp: Math.round((i * 1_000_000) / 30), // microseconds
  })
  encoder.encode(frame, { keyFrame: i === 0 })
  frame.close()

  // Do not queue more than the encoder can take
  while (encoder.encodeQueueSize > 4) {
    await new Promise((resolve) => encoder.addEventListener('dequeue', resolve, { once: true }))
  }
}

await encoder.flush()
encoder.close()
```

### Video Decoding

`decoderConfig` comes from an encoder (`metadata.decoderConfig` of the first chunk) or from a [demuxer](#container-demuxing). For H.264 and H.265 it has a `description`, without which the chunks cannot be decoded.

```typescript
import { VideoDecoder } from '@napi-rs/webcodecs'

const decoder = new VideoDecoder({
  output: (frame) => {
    console.log(`Frame at ${frame.timestamp} us: ${frame.codedWidth}x${frame.codedHeight} ${frame.format}`)
    frame.close()
  },
  error: (e) => console.error(e),
})

decoder.configure(decoderConfig)
for (const chunk of chunks) {
  decoder.decode(chunk) // an EncodedVideoChunk
}

await decoder.flush()
decoder.close()
```

- Each chunk is one picture with everything that belongs to it. `decode()` throws `DataError` for a first key chunk of H.264 or H.265 whose parameter sets are neither in the chunk nor in the `description`, and two pictures in one chunk are an `EncodingError`.
- A damaged chunk ends the decoder with an `EncodingError` when FFmpeg notices the damage. H.264 pictures that are lost to damage are only logged, see [Logging](#logging).
- H.264 and H.265 chunks may have start codes or lengths, with or without a `description`. The first key chunk decides for all chunks up to the next `configure()`.

Close every `VideoFrame` and `AudioData` when you are done with it. The garbage collector frees the ones that nobody closed, but later. Chunks have no `close()` and need none.

Close the codecs as well: an encoder for 1920x1080 keeps 60 to 200 MB and several threads. Up to 64 MB of the memory of closed frames stays with the process for the next ones.

### Audio Encoding

```typescript
import { AudioData, AudioEncoder } from '@napi-rs/webcodecs'

const encoder = new AudioEncoder({
  output: (chunk, metadata) => {
    console.log(`Chunk at ${chunk.timestamp} us: ${chunk.byteLength} bytes`)
  },
  error: (e) => console.error(e),
})

encoder.configure({
  codec: 'opus',
  sampleRate: 48000,
  numberOfChannels: 2,
  bitrate: 128_000,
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

`AudioData` with another sample rate, channel count or sample format than the config is converted. (Browsers refuse it.) Rates from 3000 to 768000 Hz are possible.

### Image Decoding

```typescript
import { readFileSync } from 'node:fs'
import { ImageDecoder } from '@napi-rs/webcodecs'

const decoder = new ImageDecoder({
  data: readFileSync('image.png'),
  type: 'image/png',
})

const { image } = await decoder.decode()
console.log(`${image.codedWidth}x${image.codedHeight}`)
image.close()
decoder.close()
```

Animated GIF, PNG, WebP, AVIF and JPEG XL files have more frames:

```typescript
import { readFileSync } from 'node:fs'
import { ImageDecoder } from '@napi-rs/webcodecs'

const decoder = new ImageDecoder({ data: readFileSync('animation.gif'), type: 'image/gif' })

await decoder.tracks.ready // the header is read, no frame is decoded yet
const { frameCount, repetitionCount } = decoder.tracks.selectedTrack!
for (let frameIndex = 0; frameIndex < frameCount; frameIndex++) {
  const { image } = await decoder.decode({ frameIndex })
  console.log(`${image.timestamp} us, for ${image.duration} us`)
  image.close()
}
decoder.close()
```

Each frame is decoded when you ask for it. That is fastest in ascending order, because most frames build on the one before. A decoder keeps up to 64 MiB of decoded frames.

You can start as many decoders as you like, with `Promise.all()` for example. They decode as many pictures at the same time as the machine has cores (at least two), and the others wait.

When `data` is a `ReadableStream`, `ImageDecoder` keeps all of it in memory. Limit streams that you do not trust before you pass them on.

### Container Demuxing

```typescript
import { AudioDecoder, Mp4Demuxer, VideoDecoder } from '@napi-rs/webcodecs'

const videoDecoder = new VideoDecoder({
  output: (frame) => frame.close(),
  error: (e) => console.error(e),
})
const audioDecoder = new AudioDecoder({
  output: (data) => data.close(),
  error: (e) => console.error(e),
})

const demuxer = new Mp4Demuxer({
  videoOutput: (chunk) => videoDecoder.decode(chunk),
  audioOutput: (chunk) => audioDecoder.decode(chunk),
  error: (e) => console.error(e),
})

await demuxer.load('./video.mp4') // or loadBuffer(uint8Array)
console.log(demuxer.tracks, demuxer.duration) // duration in microseconds

if (demuxer.videoDecoderConfig) videoDecoder.configure(demuxer.videoDecoderConfig)
if (demuxer.audioDecoderConfig) audioDecoder.configure(demuxer.audioDecoderConfig)

await demuxer.demuxAsync() // everything; demuxAsync(100) stops after 100 chunks
await Promise.all([videoDecoder.flush(), audioDecoder.flush()])

demuxer.close()
videoDecoder.close()
audioDecoder.close()
```

- An output callback may return a promise. No more than 64 of them are pending at a time: then the demuxer waits, so a slow consumer is not flooded.
- A demuxer is also an async iterator, which reads only as fast as you take the chunks:

```typescript
import { WebMDemuxer } from '@napi-rs/webcodecs'

const demuxer = new WebMDemuxer({ error: (e) => console.error(e) })
await demuxer.load('./video.webm')
demuxer.seek(1_000_000) // to the last key frame at or before 1 second

for await (const { chunkType, videoChunk, audioChunk } of demuxer) {
  console.log(chunkType, (videoChunk ?? audioChunk)?.timestamp)
}
demuxer.close()
```

- `load()` takes file names only, no URLs.
- `videoDecoderConfig` also says how the pictures are to be shown: `rotation` and `flip`, for example of a video that a phone recorded upright, and `displayAspectWidth` and `displayAspectHeight` when the pixels are not square. The decoder gives them on to its frames as `rotation`, `flip`, `displayWidth` and `displayHeight`; the pixels stay as they are in the file.
- `seek()` normally takes less than a millisecond. In a file without an index it reads up to the target, and your program waits for that time. On a pipe that somebody still writes to, that is until the target has arrived. `seek()` throws when a single read takes more than a second, for example on a network drive that stalls.
- `Mp4Demuxer` does not read AVIF and HEIF pictures; AVIF files are for `ImageDecoder`.
- A damaged file ends in the state `'failed'`: every method then reports the same error, and only `close()` is left to call.
- Audio and video may start at negative timestamps: the delay of the audio encoder, or what somebody cut off without encoding again. Decode these chunks, because later ones need them, but do not play what comes before 0.

### Container Muxing

Add the tracks first, then the chunks in the order in which the encoder gives them out. The muxer takes the `description`, the colour space, the rotation and flip and the display aspect ratio from the `metadata` of the first chunk.

```typescript
import { writeFileSync } from 'node:fs'
import { Mp4Muxer, VideoEncoder, VideoFrame } from '@napi-rs/webcodecs'

const config = { codec: 'avc1.420028', width: 1920, height: 1080, framerate: 30, bitrate: 5_000_000 }

const muxer = new Mp4Muxer({ fastStart: true })
muxer.addVideoTrack(config)

const encoder = new VideoEncoder({
  output: (chunk, metadata) => muxer.addVideoChunk(chunk, metadata),
  error: (e) => console.error(e),
})
encoder.configure(config)

for (let i = 0; i < 30; i++) {
  const frame = new VideoFrame(new Uint8Array(1920 * 1080 * 1.5).fill(i * 8), {
    format: 'I420',
    codedWidth: 1920,
    codedHeight: 1080,
    timestamp: Math.round((i * 1_000_000) / 30),
  })
  encoder.encode(frame)
  frame.close()
}
await encoder.flush()
encoder.close()

writeFileSync('output.mp4', muxer.finalize())
muxer.close()
```

To copy a file into another container without encoding it again, pass the configs of the demuxer with the chunks. That keeps the rotation and the shape of the pixels too:

```typescript
import { writeFileSync } from 'node:fs'
import { MkvMuxer, Mp4Demuxer } from '@napi-rs/webcodecs'

const demuxer = new Mp4Demuxer({ error: (e) => console.error(e) })
await demuxer.load('./video.mp4')
const video = demuxer.videoDecoderConfig!
const audio = demuxer.audioDecoderConfig!

const muxer = new MkvMuxer()
muxer.addVideoTrack({ codec: video.codec, width: video.codedWidth!, height: video.codedHeight! })
muxer.addAudioTrack(audio)

for await (const { videoChunk, audioChunk } of demuxer) {
  if (videoChunk) muxer.addVideoChunk(videoChunk, { decoderConfig: video })
  if (audioChunk) muxer.addAudioChunk(audioChunk, { decoderConfig: audio })
}

writeFileSync('copy.mkv', muxer.finalize())
muxer.close()
demuxer.close()
```

A later chunk with another rotation, flip or aspect ratio is an error, because a file has only one for the whole track.

#### Live Output

With `streaming`, the file comes out in pieces while you add chunks. MP4 needs `fragmented: true` for that. `live: true` makes WebM and MKV files without duration and index, for output that cannot be changed later.

```typescript
import { Mp4Muxer } from '@napi-rs/webcodecs'

const muxer = new Mp4Muxer({
  fragmented: true,
  streaming: { bufferCapacity: 256 * 1024 }, // the most that one read() returns
})
muxer.addVideoTrack({ codec: 'avc1.420028', width: 1920, height: 1080 })

const writeAvailable = () => {
  // null: nothing yet. An empty array: nothing more to come.
  for (let data = muxer.read(); data?.length; data = muxer.read()) {
    stream.write(data)
  }
}

for (const { chunk, metadata } of encodedChunks) {
  muxer.addVideoChunk(chunk, metadata)
  writeAvailable()
}

muxer.finalize()
writeAvailable()
stream.end()
muxer.close()
```

- A fragment comes about every second and at each key frame. `flush()` ends the present one early, so that everything added so far can be read.
- Call `read()` often: output that you do not read stays in memory, however much it is.
- Every track needs a chunk, or a `description`, within the first 10 seconds of media. A video with a rotation, a flip or pixels that are not square needs its first chunk by then, because the header of the file says so. The same holds for WebM and MKV without `streaming`.

#### Timestamps in MP4

MP4 files count time in units that each video track chooses, and the time between two frames is limited to 2³¹ of them:

| `framerate` of the track | Timestamps in the file                             | Longest pause between two frames |
| ------------------------ | -------------------------------------------------- | -------------------------------- |
| left out                 | at most 6 µs off                                   | 6.6 hours                        |
| set, e.g. `30`           | frames at that rate start exactly, others 5 µs off | at least 3 hours                 |
| `0`                      | exact to the microsecond                           | 35 minutes                       |

In files with B-frames, FFmpeg up to version 6 loses the order of the pictures after pauses of more than about 20 to 50 minutes. Newer versions, Chrome and this package read them correctly.

#### Errors of a Muxer

Tracks and chunks that the file cannot hold are refused with an error, for example MP3 at a sample rate that MP3 does not have, or a timestamp that goes back too far. The muxer stays usable without them. Only an error in the middle of writing breaks the file: then the state is `'failed'`, and every method except `close()` throws the same error.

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

`isConfigSupported()` is the authority: it knows what the encoders and decoders of this build can do.

### Video

| Codec | Codec string            | Encoding                              | Bits per sample | Alpha | Temporal layers¹ | Quantizer per frame |
| ----- | ----------------------- | ------------------------------------- | --------------- | ----- | ---------------- | ------------------- |
| H.264 | `avc1.*`                | x264, hardware                        | 8, 10           | -     | ✅²              | ✅ 0-51             |
| H.265 | `hev1.*`, `hvc1.*`      | x265, hardware                        | 8, 10, 12       | ✅³   | -                | ✅ 0-51             |
| VP8   | `vp8`                   | libvpx                                | 8               | ✅    | ✅               | -                   |
| VP9   | `vp09.*`, `vp9`         | libvpx                                | 8, 10, 12       | ✅⁴   | ✅               | ✅ 0-255²           |
| AV1   | `av01.*`, `av01`, `av1` | libaom (Windows x64: rav1e), hardware | 8, 10, 12       | -     | ✅²              | ✅ 0-255²           |

All of them can be decoded, with alpha where it exists.

¹ `scalabilityMode` `L1T2` and `L1T3`. `metadata.svc.temporalLayerId` names the layer of each chunk, and the chunks of the higher layers can be left out. Modes with spatial layers are not supported.

² On Windows x64, AV1 has neither layers nor quantizers. A build with an FFmpeg of your own needs the patches of [tools/build-ffmpeg](tools/build-ffmpeg/README.md): without them AV1 and H.264 have no temporal layers, AV1 has no quantizer mode, VP9 quantizers above 220 count as 220, and VP9 and H.265 cannot combine quantizers with `alpha: 'keep'`.

³ In software only, Main and Main 10. `hardwareAcceleration: 'prefer-hardware'` is not supported together with it.

⁴ Profile 0 only.

### Audio

| Codec  | Codec string                                                         | Encoding | Decoding |
| ------ | -------------------------------------------------------------------- | -------- | -------- |
| AAC    | `mp4a.40.2`, `mp4a.67`                                               | ✅ LC    | ✅¹      |
| Opus   | `opus`                                                               | ✅       | ✅       |
| MP3    | `mp3`                                                                | ✅       | ✅       |
| FLAC   | `flac`                                                               | ✅       | ✅       |
| Vorbis | `vorbis`                                                             | ✅       | ✅       |
| ALAC   | `alac`                                                               | ✅       | ✅       |
| AC-3   | `ac-3`                                                               | ✅       | ✅       |
| PCM    | `pcm-u8`, `pcm-s16`, `pcm-s24`, `pcm-s32`, `pcm-f32`, `ulaw`, `alaw` | ✅       | ✅       |

¹ Also HE-AAC (`mp4a.40.5`, `mp4a.40.29`).

FLAC and ALAC are lossless for 24 bits per sample: they store `s32` and `f32` input with 24 bits, `s16` and `u8` input with 16 bits. The first `AudioData` after `configure()` decides for all that follow. Audio that was decoded to `f32` from a lossy codec fills those bits with noise, which makes the file much larger, so copy it to `s16` first if 16 bits are enough.

### Image

JPEG, PNG and APNG, WebP, GIF, BMP, AVIF and JPEG XL (`image/jpeg`, `image/png`, `image/webp`, `image/gif`, `image/bmp`, `image/avif`, `image/jxl`).

### Containers

| Container | Video codecs                              | Audio codecs                                        | Demuxer       | Muxer       |
| --------- | ----------------------------------------- | --------------------------------------------------- | ------------- | ----------- |
| MP4       | H.264, H.265, AV1; reading only: VP8, VP9 | AAC, Opus, MP3, FLAC; reading only: ALAC, AC-3, PCM | `Mp4Demuxer`  | `Mp4Muxer`  |
| WebM      | VP8, VP9, AV1                             | Opus, Vorbis                                        | `WebMDemuxer` | `WebMMuxer` |
| MKV       | H.264, H.265, VP8, VP9, AV1               | AAC, Opus, Vorbis, FLAC, MP3, ALAC, AC-3, PCM       | `MkvDemuxer`  | `MkvMuxer`  |

## Platform Support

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

## Hardware Acceleration

`hardwareAcceleration` is a hint: a configuration that the hardware does not take is handled in software, so `isConfigSupported()` gives the same answer with and without a GPU.

| `hardwareAcceleration`    | VideoEncoder                                                  | VideoDecoder          |
| ------------------------- | ------------------------------------------------------------- | --------------------- |
| `prefer-hardware`         | Every hardware encoder of the platform in turn, then software | The same for decoders |
| `no-preference` (default) | macOS: hardware, then software. Everywhere else: software     | Software              |
| `prefer-software`         | Software                                                      | Software              |

NVENC and NVDEC on Linux and Media Foundation and Direct3D 11 on Windows have been tested manually on NVIDIA RTX hardware, while CI runs Linux and Windows without GPUs and the other backends (VAAPI, Quick Sync and AMF) have only been tested with substitutes. That is why `no-preference` stays software outside macOS.

| Platform | Encoders, in the order they are tried                                           | Decoders, in the order they are tried |
| -------- | ------------------------------------------------------------------------------- | ------------------------------------- |
| macOS    | VideoToolbox (H.264, HEVC)                                                      | VideoToolbox                          |
| Linux    | NVENC (H.264, HEVC, AV1), VAAPI¹, Quick Sync¹                                   | NVDEC, VAAPI¹                         |
| Windows  | NVENC (H.264, HEVC, AV1), AMF (H.264, HEVC, AV1), Quick Sync¹, Media Foundation | Direct3D 11, NVDEC                    |

¹ Only in builds against an FFmpeg that has it. The FFmpeg of the published packages has neither VAAPI nor Quick Sync; on Windows arm64 it has Media Foundation and Direct3D 11 only, and on Linux armv7 none of these.

- **What goes to a hardware encoder**: 8-bit 4:2:0 video without alpha, without temporal layers (`scalabilityMode` `L1T2`, `L1T3`) and without `bitrateMode: 'quantizer'`. Everything else is encoded in software.
- **When hardware fails**: an encoder or decoder that does not open, or fails before its first output, is replaced by the next one, and the frames or chunks it got are processed again. The exception is an encoder on macOS that opened with `prefer-hardware` and then fails: that is an error, as in Chrome. An encoder that fails three times in a row is left alone for a minute; `resetHardwareFallbackState()` ends that early, and also looks again for devices that were missing.
- **Copies**: a `VideoFrame` lives in system memory. Encoding on hardware copies it to the device, NV12 and I420 without a conversion first where the encoder takes them, and a frame decoded on hardware is copied back. Nothing stays on the GPU between a decoder and an encoder.
- **Rate changes**: when `configure()` only changes the bitrate, NVENC in `realtime` mode (with a key frame) and Quick Sync go on with the new one; NVENC in `quality` mode and the other hardware encoders are flushed and opened again. A stream stays with the encoder that it started with, on hardware or in software, while `configure()` only changes `bitrate`, `bitrateMode`, `latencyMode` or `contentHint`, because each encoder has a `description` of its own. It moves to software for `bitrateMode: 'quantizer'`, which hardware does not take, and moves when `hardwareAcceleration` becomes `'prefer-hardware'` or `'prefer-software'`. Should a device give other parameter sets when it is opened again, a new `decoderConfig` comes with them.

`getHardwareAccelerators()` and `getAvailableHardwareAccelerators()` report the devices that open on this machine, and `getPreferredHardwareAccelerator()` the first of them that `prefer-hardware` would use. Whether a device takes a certain codec or size only shows when an encoder or decoder is opened on it.

## Encoder Settings

### Latency Mode

- `latencyMode: 'quality'` (the default) takes more time for better pictures at the same rate: about 3 times the CPU time of `'realtime'` for VP9, several times for VP8, 1.4 times for H.264 in Main and High profile, and hardly more in Baseline. H.265 also looks ahead and uses B-frames, so its chunks come some frames later, and in the order in which they are decoded: their timestamps go back at times. The muxers of this package and mediabunny expect that. For libraries that need rising timestamps, such as mp4-muxer and @remotion/webcodecs, use `'realtime'`. The first H.265 frame after a `flush()` is a key frame in this mode. The chunks of the other codecs come right after their frames, in the order of the timestamps, except for [AV1 on Windows x64](#platform-support), which is 13 frames late, and for H.264 in Main and High profile from the hardware encoder of macOS, which uses B-frames too.
- `latencyMode: 'realtime'` is for live video: every chunk comes right after its frame, for every codec but [AV1 on Windows x64](#platform-support), and there are no key frames at fixed distances. Besides the first one and those that you ask for, H.264 and VP9 can make one where the scene changes, and H.265 when the frames come at another rate than `framerate` says.

A player can only seek to key frames. In quality mode there is one at least every 250 frames, every 128 for VP8, but none for AV1. Ask for more with `encode(frame, { keyFrame: true })`.

`contentHint: 'text'` or `'detail'` tells the software encoders of VP8, VP9 and AV1 (not on Windows x64) that the video shows a screen. H.264 has no settings for that, and H.265 only leaves out B-frames, at a constant bitrate. Everything else is encoded as camera pictures.

### Bitrate

- Without a `bitrate`, it is 2 Mbit/s for 1280x720 at 30 fps, scaled by the number of pixels and the `framerate`, and at least 10 kbit/s.
- The software encoders keep the bitrate by the **timestamps** of the frames. `framerate` only says what to expect (30 by default).
- `bitrateMode` is `'variable'` by default. VP9 streams come out larger than asked for with it: films by 10 to 30 % in quality mode, videos with many scene cuts or slides by much more. `'constant'` keeps closer to the rate from moment to moment. `'quantizer'` leaves the choice to you, frame by frame:

```typescript
import { VideoEncoder } from '@napi-rs/webcodecs'

const encoder = new VideoEncoder({ output: (chunk) => {}, error: (e) => console.error(e) })
encoder.configure({ codec: 'vp09.00.40.08', width: 1920, height: 1080, bitrateMode: 'quantizer' })

encoder.encode(frame, { vp9: { quantizer: 128 } }) // 0-255 for vp9 and av1, 0-51 for avc and hevc
await encoder.flush()
encoder.close()
```

### Changes While Encoding

`configure()` can be called again at any time; the frames before it are encoded with the old config first. When only `bitrate` or `framerate` change, the software encoders of H.264, VP9, AV1 (not on Windows x64) and VP8 with `bitrateMode: 'constant'` go on without a key frame. Every other change starts with a key frame. For hardware, the default on macOS, see [Hardware Acceleration](#hardware-acceleration).

### Codec Strings and Levels

The size has to fit the level of an H.264 or H.265 codec string, as in Chrome: `avc1.42001E` (level 3.0) is not supported at 1920x1080, `avc1.420028` (level 4.0) is. A bitrate or framerate above the level is accepted; the stream then declares the level that it needs for its bitrate and frame rate at the start.

A stream keeps its `description` when frames come faster or slower than announced, and when only the bitrate changes, so that one file can hold it. A new one comes with another size, codec string, colour space or `scalabilityMode`, for AV1 also with `contentHint` `'text'` or `'detail'`, and for H.265 also with another `framerate`, `latencyMode` or `alpha`, and when `bitrateMode` changes from or to `'quantizer'`. For H.264 and H.265 only an MP4 file that is not fragmented can hold several descriptions, H.265 with `sampleEntry: 'hev1'`. The other files refuse chunks with another one.

### Alpha

VP8, VP9 and H.265 keep the transparency of a frame with `alpha: 'keep'` (the default is `'discard'`):

```typescript
import { VideoEncoder, VideoFrame } from '@napi-rs/webcodecs'

const encoder = new VideoEncoder({
  output: (chunk, metadata) => {
    // VP8 and VP9 have the alpha picture in metadata.alphaSideData, H.265 has it in the chunk
    console.log(chunk.byteLength, metadata?.alphaSideData?.byteLength)
  },
  error: (e) => console.error(e),
})

encoder.configure({ codec: 'vp09.00.40.08', width: 1920, height: 1080, alpha: 'keep' })

const frame = new VideoFrame(new Uint8Array(1920 * 1080 * 2.5), {
  format: 'I420A', // or RGBA, BGRA
  codedWidth: 1920,
  codedHeight: 1080,
  timestamp: 0,
})
encoder.encode(frame)
frame.close()
await encoder.flush()
encoder.close()
```

WebM and MKV store the alpha picture: create the muxer's track with `alpha: true` and pass on the `metadata`. [canvas-to-video.js](example/canvas-to-video.js) and [video.html](example/video.html) show the whole way to a transparent video in a browser.

## Queues, Backpressure and Lifetime

- `encode()` and `decode()` only queue work; each codec has a thread of its own. Watch `encodeQueueSize` or `decodeQueueSize` and the `dequeue` event so that the queue does not grow without limit.
- FFmpeg and the encoders start more threads, up to a few per core. Where the number of threads is limited, as in many containers, leave room for them: a codec that cannot start one reports an `OperationError`, or its `configure()` throws.
- Outputs arrive while a `flush()` is pending. `flush()` resolves after the last of them.
- When 32 MB or more in at least 4 outputs wait for their callback, the codec pauses until your code lets the event loop run. So never wait for a queue in a blocking loop. A callback cannot wait for a codec, demuxer or image either by running the event loop itself, as the package `deasync` does.
- `close()` and `reset()` drop all work that is queued. Call `flush()` first if you want its results.
- Callbacks do not hold up the rest of your program: when they have run for 10 ms, timers and I/O get their turn. They see the `AsyncLocalStorage` stores that were set when the codec was made.
- A codec with work keeps the process alive until your code has got all results, like a file that is being read. An idle codec does not, so a program ends without `close()`. `process.exit()` ends at once.

## Errors

Errors are `DOMException`s with the names of the specification, or `TypeError`s for wrong arguments. Muxers and demuxers are not part of the specification: they throw plain `Error`s, and `TypeError`s for wrong arguments.

```typescript
import { VideoEncoder } from '@napi-rs/webcodecs'

const encoder = new VideoEncoder({
  output: (chunk) => {},
  error: (e) => console.error(e.name, e.message), // e.g. 'NotSupportedError', 'OperationError'
})
encoder.close()

try {
  encoder.configure({ codec: 'vp8', width: 640, height: 480 })
} catch (e) {
  console.log(e instanceof DOMException && e.name) // 'InvalidStateError'
}
```

After an error the codec is closed, the error callback runs once, and pending `flush()` calls reject. An exception that your own output callback throws is an uncaught exception, as everywhere in Node.js.

## Images and Frames

### VideoFrame Format Conversion

`VideoFrame.copyTo()` and `VideoFrame.allocationSize()` support format conversion per W3C WebCodecs spec:

```typescript
import { VideoFrame } from '@napi-rs/webcodecs'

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
const layout = await frame.copyTo(rgbaBuffer, { format: 'RGBA' }) // [{ offset, stride }]

frame.close()
```

**Supported conversions:**

| Source Format                                                       | Target Format          | Status               |
| ------------------------------------------------------------------- | ---------------------- | -------------------- |
| I420, I422 and I444 (with alpha and 10 or 12 bits, too), NV12, NV21 | RGBA, RGBX, BGRA, BGRX | ✅                   |
| RGBA, RGBX, BGRA, BGRX                                              | RGBA, RGBX, BGRA, BGRX | ✅                   |
| RGBA, RGBX, BGRA, BGRX                                              | any YUV format         | ❌ NotSupportedError |

Per WPT `videoFrame-copyTo-rgb.any.js`, RGB-to-YUV conversion is refused with `NotSupportedError` (`allocationSize()` throws, `copyTo()` rejects).

Like Chrome, `copyTo()` accepts an explicit `format` only for RGBA, RGBX, BGRA and BGRX. Any other `format`, even the frame's own, rejects with `NotSupportedError`; leave `format` out to copy in the frame's own format. `allocationSize()` still accepts the frame's own format. Invalid arguments and options make `copyTo()` reject the returned promise (with `TypeError` or `NotSupportedError`) instead of throwing. Only a call on an object that is not a `VideoFrame` still throws.

Custom layouts with overflow-inducing values (e.g., `offset: 2³²-2`) throw `TypeError` via checked arithmetic. The copy `rect` is validated against the output format. For YUV-to-RGB conversion, the read origin is then aligned down to the source chroma grid, as Chrome does.

### ImageDecoder Options

ImageDecoder supports all W3C spec options:

| Option                 | Status | Notes                                                                                                                                             |
| ---------------------- | ------ | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `desiredWidth/Height`  | ✅     | Like Chrome: scales JPEG only, to M/8 of its size; other formats stay full size                                                                   |
| `preferAnimation`      | ✅     | For AVIF only: whether its animation or its still picture is selected at first                                                                    |
| `colorSpaceConversion` | ✅     | `"default"`: frames have the colour space that the file names, or sRGB. `"none"`: YUV frames have only their matrix and range, RGB frames nothing |

**Note:** The pixels are never converted to another colour space. An ICC profile gives the frame its `primaries` and `transfer` if they have a name, as with sRGB, Display P3 or BT.2020, and `null` for what has none, as with Adobe RGB. A profile that has only tables for whole colours gives `null` for both. A damaged profile is not used: the frame is sRGB, or for a PNG what its other chunks say. With a profile for CMYK, or one for gray in a picture with colours, the frame is sRGB, except for a BMP, where such a profile counts as well.

**Note:** `desiredWidth` and `desiredHeight` follow Chrome, not the spec. A missing one, or a 0, is no error: the desired size is then ignored. Chrome decodes a JPEG at M/8 of its size (rounded up), where M = ⌊8 × √(desired area / image area)⌋, at least 1 and at most 8. A JPEG scaled this way is BGRX. Like Chrome, libjpeg-turbo scales the JPEG while it decodes it.

**Note:** A JPEG of more than 4096x4096 pixels fails to decode when its file is so small that at least 15/16 of the picture must be missing: less than one byte for 128 blocks of 8x8 samples, counted over all colour components. Chrome decodes it, mostly gray, but a file of a few hundred bytes can take gigabytes that way.

**Note:** GIF and BMP are not decoded by FFmpeg, but by decoders that follow Chrome: Wuffs' rules for GIF, the `image` crate's for BMP. A GIF frame lasts its delay (0 too) and starts when the frames before it end. A frame that fails to decode rejects with `RangeError`; once every frame failed, `decode()` rejects with `EncodingError` and the decoder closes.

**Note:** AVIF and JPEG XL files are read by code of this package as well, FFmpeg only decodes the pictures in them. AVIF grids give the whole picture. As in Chrome, an AVIF may have up to 32768 pixels a side and 16384x16384 pixels in all.

**Note:** Frames have the `rotation` and `flip` that the file asks for: EXIF in JPEG and PNG, `irot` and `imir` in AVIF. The pixels are as they are in the file, and `displayWidth` and `displayHeight` are those of the turned picture.

**Note:** `tracks` is empty until `tracks.ready` resolves, and again after `close()`. It has indices and an iterator. An animated AVIF has two tracks, a still picture and the animation; set `selected` on one of them to switch.

**Note:** `completed` rejects with `NotReadableError` when the `ReadableStream` fails. For a type that is not supported, `tracks.ready` and `decode()` reject with `NotSupportedError`. A stream that gives no data does not keep the process alive.

## Web Platform Tests

The package runs the unmodified [Web Platform Tests](https://github.com/web-platform-tests/wpt) for WebCodecs that do not need a browser, and ports of others. [`__test__/wpt/README.md`](./__test__/wpt/README.md) lists the results and the known differences:

- The ambiguous codec strings `vp9`, `av01` and `av1` are accepted.
- `AudioEncoder` converts input that differs from its config instead of failing.
- The pixel formats `I420AP12`, `I422AP12` and `I444AP12` are missing.
- Transfer and serialization of frames and chunks between threads, and everything that needs a DOM, are not available.

## Logging

Set the environment variable `WEBCODECS_LOG` to get a log on stderr:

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

Without `WEBCODECS_LOG`, or when it is empty, there is no log. A value that does not parse is reported and ignored.

## API Reference

The classes are those of the [W3C WebCodecs specification](https://w3c.github.io/webcodecs/): `VideoEncoder`, `VideoDecoder`, `AudioEncoder`, `AudioDecoder`, `VideoFrame`, `AudioData`, `EncodedVideoChunk`, `EncodedAudioChunk`, `ImageDecoder` and `VideoColorSpace`. The codecs have `addEventListener()`, `removeEventListener()`, `dispatchEvent()` and `ondequeue`, but they do not inherit from Node.js' `EventTarget`.

`Mp4Demuxer`, `WebMDemuxer`, `MkvDemuxer`, `Mp4Muxer`, `WebMMuxer`, `MkvMuxer` and the hardware functions belong to this package. [index.d.ts](index.d.ts) and [standard.d.ts](standard.d.ts) document them.

`import '@napi-rs/webcodecs/polyfill'` defines the W3C classes as globals where they are missing, and declares their types, with and without TypeScript's `dom` library. With `dom`, these types need TypeScript 5.8 or newer; before that, import the classes from the package. Type aliases such as `VideoPixelFormat` have to be imported from the package.

The `dom` library lacks many pixel formats, such as those with 10 and 12 bits, and `bt2020`, `smpte432`, `linear`, `pq` and `hlg` of colour spaces. In a project that uses it, this matters for code that takes its types from there, such as other muxers:

- The decoder configs of demuxers and encoders fit. Their `colorSpace` has the types of `dom`, so compare its values as strings: `String(config.colorSpace?.transfer) === 'pq'`.
- A `VideoFrame` that is imported from the package has all formats in its type, and does not fit. Use the global class of the polyfill, or pass `frame as globalThis.VideoFrame`.

## Development

You need:

- Rust (latest stable)
- Node.js `^22.20 || ^24.12 || >=25`, and pnpm
- on Linux with glibc, a C++ compiler and libc++: `apt-get install g++ libc++-dev libc++abi-dev` (on arm64 also
  `libclang-rt-18-dev`)
- NASM 2.15.05 or newer, for x86_64 builds (libjpeg-turbo's SIMD code): `brew install nasm`,
  `apt-get install nasm` (Ubuntu 22.04 or Debian 11 and newer) or `choco install nasm` (then
  add `C:\Program Files\NASM` to `PATH`), or set `NASM` to its path

```bash
pnpm install
pnpm build
pnpm test
pnpm lint
cargo clippy
cargo test --lib
```

The build downloads a pinned FFmpeg 9.0 release, and stops when it cannot. If you opt out of that download (`FFMPEG_SKIP_DOWNLOAD=1`) or set `FFMPEG_DIR`, the FFmpeg headers and libraries must be from FFmpeg 9.x; FFmpeg 8.x installations are rejected. [tools/build-ffmpeg](tools/build-ffmpeg/README.md) builds the archives of the release, with our patches.

## License

The source of this project is [MIT licensed](LICENSE). The native packages also contain FFmpeg, x264, x265 and other
libraries, so each of them as a whole is under the GNU General Public License, version 3 or later. The MIT license alone
does not cover them. If you redistribute them, also as a part of an application, read:

- [LICENSES.md](LICENSES.md): which license applies to what
- [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md): what the binaries contain, and its notices
- [SOURCE_DISTRIBUTION.md](SOURCE_DISTRIBUTION.md): where the complete source of the binaries is