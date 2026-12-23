/**
 * The way of a video through the whole package, without a test runner, for runtimes that cannot run ava:
 *
 *   bun __test__/smoke.mjs
 *
 * Exits with 1 when anything fails. The process has to end by itself.
 */
import assert from 'node:assert/strict'

import {
  AudioData,
  AudioDecoder,
  AudioEncoder,
  ImageDecoder,
  Mp4Demuxer,
  Mp4Muxer,
  VideoDecoder,
  VideoEncoder,
  VideoFrame,
} from '../index.js'

const FRAMES = 30
const size = { width: 320, height: 240 }

const muxer = new Mp4Muxer({ fastStart: true })
const videoConfig = { codec: 'avc1.64000d', ...size, bitrate: 500_000, framerate: 30 }
const audioConfig = { codec: 'opus', sampleRate: 48_000, numberOfChannels: 2 }

assert.equal((await VideoEncoder.isConfigSupported(videoConfig)).supported, true)

const video = []
const videoEncoder = new VideoEncoder({ output: (chunk, metadata) => video.push([chunk, metadata]), error: fail })
let dequeueEvents = 0
videoEncoder.addEventListener('dequeue', () => dequeueEvents++)
videoEncoder.configure(videoConfig)
for (let i = 0; i < FRAMES; i++) {
  const data = new Uint8Array(size.width * size.height * 4).fill(i * 8)
  const frame = new VideoFrame(data, {
    format: 'RGBA',
    codedWidth: size.width,
    codedHeight: size.height,
    timestamp: Math.round((i * 1e6) / 30),
  })
  videoEncoder.encode(frame)
  frame.close()
}

const audio = []
const audioEncoder = new AudioEncoder({ output: (chunk, metadata) => audio.push([chunk, metadata]), error: fail })
audioEncoder.configure(audioConfig)
audioEncoder.encode(
  new AudioData({
    format: 'f32',
    sampleRate: 48_000,
    numberOfChannels: 2,
    numberOfFrames: 48_000,
    timestamp: 0,
    data: new Float32Array(96_000).map((_, i) => Math.sin(i / 20) / 4),
  }),
)
await Promise.all([videoEncoder.flush(), audioEncoder.flush()])
videoEncoder.close()
audioEncoder.close()
assert.equal(video.length, FRAMES)
assert.ok(dequeueEvents > 0, 'dequeue events')

muxer.addVideoTrack({ ...size, codec: videoConfig.codec, description: video[0][1].decoderConfig.description })
muxer.addAudioTrack({ ...audioConfig, description: audio[0][1].decoderConfig.description })
for (const [chunk] of video) muxer.addVideoChunk(chunk)
for (const [chunk] of audio) muxer.addAudioChunk(chunk)
await muxer.flush()
const file = muxer.finalize()
muxer.close()

const frames = []
let samples = 0
const videoDecoder = new VideoDecoder({
  output: (frame) => {
    frames.push(frame.timestamp)
    frame.close()
  },
  error: fail,
})
const audioDecoder = new AudioDecoder({
  output: (data) => {
    samples += data.numberOfFrames
    data.close()
  },
  error: fail,
})
const demuxer = new Mp4Demuxer({
  videoOutput: (chunk) => videoDecoder.decode(chunk),
  audioOutput: (chunk) => audioDecoder.decode(chunk),
  error: fail,
})
await demuxer.loadBuffer(file)
videoDecoder.configure(demuxer.videoDecoderConfig)
audioDecoder.configure(demuxer.audioDecoderConfig)
await demuxer.demuxAsync()
await Promise.all([videoDecoder.flush(), audioDecoder.flush()])
videoDecoder.close()
audioDecoder.close()
demuxer.close()
assert.equal(frames.length, FRAMES)
assert.deepEqual(
  frames,
  frames.toSorted((a, b) => a - b),
)
assert.ok(samples >= 48_000, `${samples} samples`)

// A PNG of one red pixel
const png = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==',
  'base64',
)
const imageDecoder = new ImageDecoder({ data: png, type: 'image/png' })
const { image } = await imageDecoder.decode()
const pixel = new Uint8Array(4)
await image.copyTo(pixel, { format: 'RGBA' })
assert.deepEqual([...pixel], [255, 0, 0, 255])
image.close()
imageDecoder.close()

// Errors have the right classes in every runtime
assert.throws(() => new VideoFrame(new Uint8Array(4), { format: 'nonsense' }), TypeError)
const closed = new VideoDecoder({ output: () => {}, error: () => {} })
closed.close()
assert.throws(
  () => closed.configure({ codec: 'vp8' }),
  (error) => error.name === 'InvalidStateError',
)

console.log(`ok: ${frames.length} frames, ${samples} samples, a file of ${file.length} bytes`)

/** @param {Error} error */
function fail(error) {
  console.error(error)
  process.exit(1)
}
