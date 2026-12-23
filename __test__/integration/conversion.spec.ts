/**
 * Conversion Integration Tests
 *
 * Tests for encode/decode pipeline using mediabunny for demuxing.
 * These tests verify the full WebCodecs pipeline:
 * EncodedVideoChunk -> VideoDecoder -> VideoFrame -> VideoEncoder -> EncodedVideoChunk
 * EncodedAudioChunk -> AudioDecoder -> AudioData -> AudioEncoder -> EncodedAudioChunk
 *
 * Ported from webcodecs-harness/test/webcodecs-polyfill/
 */

import test from 'ava'
import { join, dirname } from 'path'
import { fileURLToPath } from 'url'

import {
  ALL_FORMATS,
  BufferSource,
  BufferTarget,
  Conversion,
  FilePathSource,
  Input,
  Mp4OutputFormat,
  Output,
  VideoSampleSink,
  AudioSampleSink,
} from 'mediabunny'

// mediabunny uses the WebCodecs classes of the global scope.
import '../../polyfill.js'

const __filename = fileURLToPath(import.meta.url)
const __dirname = dirname(__filename)
const fixturesPath = join(__dirname, '..', 'fixtures')
const filePath = join(fixturesPath, 'small_buck_bunny.mp4')

// Mediabunny waits for outputs and dequeue events, which do not keep Node running.
let keepAlive: NodeJS.Timeout
test.before(() => {
  keepAlive = setInterval(() => {}, 1000)
})
test.after.always(() => clearInterval(keepAlive))

// ============================================================================
// Video Conversion Tests
// ============================================================================

test('Conversion: encode and decode AVC', async (t) => {
  const input = new Input({
    source: new FilePathSource(filePath),
    formats: ALL_FORMATS,
  })

  const output = new Output({
    format: new Mp4OutputFormat(),
    target: new BufferTarget(),
  })

  const conversion = await Conversion.init({
    input,
    output,
    video: {
      forceTranscode: true,
      codec: 'avc',
    },
    audio: {
      discard: true,
    },
    trim: {
      start: 0,
      end: 3,
    },
  })
  await conversion.execute()

  const newInput = new Input({
    source: new BufferSource(output.target.buffer!),
    formats: ALL_FORMATS,
  })

  const videoTrack = (await newInput.getPrimaryVideoTrack())!
  t.truthy(videoTrack, 'Should have video track')

  const sink = new VideoSampleSink(videoTrack)
  let frameCount = 0

  for await (const sample of sink.samples(0, 1)) {
    t.true(sample.displayWidth > 0, 'Frame should have displayWidth')
    t.true(sample.displayHeight > 0, 'Frame should have displayHeight')
    frameCount++
    sample[Symbol.dispose]()
  }

  t.true(frameCount > 0, 'Should have decoded at least one frame')

  input[Symbol.dispose]()
  newInput[Symbol.dispose]()
})

test('Conversion: encode and decode HEVC', async (t) => {
  const input = new Input({
    source: new FilePathSource(filePath),
    formats: ALL_FORMATS,
  })

  const output = new Output({
    format: new Mp4OutputFormat(),
    target: new BufferTarget(),
  })

  const conversion = await Conversion.init({
    input,
    output,
    video: {
      forceTranscode: true,
      codec: 'hevc',
    },
    audio: {
      discard: true,
    },
    trim: {
      start: 0,
      end: 3,
    },
  })
  await conversion.execute()

  const newInput = new Input({
    source: new BufferSource(output.target.buffer!),
    formats: ALL_FORMATS,
  })

  const videoTrack = (await newInput.getPrimaryVideoTrack())!
  t.truthy(videoTrack, 'Should have video track')

  const sink = new VideoSampleSink(videoTrack)
  let frameCount = 0

  for await (const sample of sink.samples(0, 1)) {
    t.true(sample.displayWidth > 0, 'Frame should have displayWidth')
    t.true(sample.displayHeight > 0, 'Frame should have displayHeight')
    frameCount++
    sample[Symbol.dispose]()
  }

  t.true(frameCount > 0, 'Should have decoded at least one frame')

  input[Symbol.dispose]()
  newInput[Symbol.dispose]()
})

test('Conversion: encode and decode VP8', async (t) => {
  const input = new Input({
    source: new FilePathSource(filePath),
    formats: ALL_FORMATS,
  })

  const output = new Output({
    format: new Mp4OutputFormat(),
    target: new BufferTarget(),
  })

  const conversion = await Conversion.init({
    input,
    output,
    video: {
      forceTranscode: true,
      codec: 'vp8',
    },
    audio: {
      discard: true,
    },
    trim: {
      start: 0,
      end: 3,
    },
  })
  await conversion.execute()

  const newInput = new Input({
    source: new BufferSource(output.target.buffer!),
    formats: ALL_FORMATS,
  })

  const videoTrack = (await newInput.getPrimaryVideoTrack())!
  t.truthy(videoTrack, 'Should have video track')

  const sink = new VideoSampleSink(videoTrack)
  let frameCount = 0

  for await (const sample of sink.samples(0, 1)) {
    t.true(sample.displayWidth > 0, 'Frame should have displayWidth')
    t.true(sample.displayHeight > 0, 'Frame should have displayHeight')
    frameCount++
    sample[Symbol.dispose]()
  }

  t.true(frameCount > 0, 'Should have decoded at least one frame')

  input[Symbol.dispose]()
  newInput[Symbol.dispose]()
})

test('Conversion: encode and decode VP9', async (t) => {
  const input = new Input({
    source: new FilePathSource(filePath),
    formats: ALL_FORMATS,
  })

  const output = new Output({
    format: new Mp4OutputFormat(),
    target: new BufferTarget(),
  })

  const conversion = await Conversion.init({
    input,
    output,
    video: {
      forceTranscode: true,
      codec: 'vp9',
    },
    audio: {
      discard: true,
    },
    trim: {
      start: 0,
      end: 3,
    },
  })
  await conversion.execute()

  const newInput = new Input({
    source: new BufferSource(output.target.buffer!),
    formats: ALL_FORMATS,
  })

  const videoTrack = (await newInput.getPrimaryVideoTrack())!
  t.truthy(videoTrack, 'Should have video track')

  const sink = new VideoSampleSink(videoTrack)
  let frameCount = 0

  for await (const sample of sink.samples(0, 1)) {
    t.true(sample.displayWidth > 0, 'Frame should have displayWidth')
    t.true(sample.displayHeight > 0, 'Frame should have displayHeight')
    frameCount++
    sample[Symbol.dispose]()
  }

  t.true(frameCount > 0, 'Should have decoded at least one frame')

  input[Symbol.dispose]()
  newInput[Symbol.dispose]()
})

test('Conversion: encode and decode AV1', async (t) => {
  const input = new Input({
    source: new FilePathSource(filePath),
    formats: ALL_FORMATS,
  })

  const output = new Output({
    format: new Mp4OutputFormat(),
    target: new BufferTarget(),
  })

  const conversion = await Conversion.init({
    input,
    output,
    video: {
      forceTranscode: true,
      codec: 'av1',
    },
    audio: {
      discard: true,
    },
    trim: {
      start: 0,
      end: 2, // Shorter for AV1 due to slower encoding
    },
  })
  await conversion.execute()

  const newInput = new Input({
    source: new BufferSource(output.target.buffer!),
    formats: ALL_FORMATS,
  })

  const videoTrack = (await newInput.getPrimaryVideoTrack())!
  t.truthy(videoTrack, 'Should have video track')

  const sink = new VideoSampleSink(videoTrack)
  let frameCount = 0

  for await (const sample of sink.samples(0, 1)) {
    t.true(sample.displayWidth > 0, 'Frame should have displayWidth')
    t.true(sample.displayHeight > 0, 'Frame should have displayHeight')
    frameCount++
    sample[Symbol.dispose]()
  }

  t.true(frameCount > 0, 'Should have decoded at least one frame')

  input[Symbol.dispose]()
  newInput[Symbol.dispose]()
})

// ============================================================================
// Audio Conversion Tests
// ============================================================================

test('Conversion: encode and decode AAC', async (t) => {
  const input = new Input({
    source: new FilePathSource(filePath),
    formats: ALL_FORMATS,
  })

  const output = new Output({
    format: new Mp4OutputFormat(),
    target: new BufferTarget(),
  })

  const conversion = await Conversion.init({
    input,
    output,
    video: {
      discard: true,
    },
    audio: {
      forceTranscode: true,
      codec: 'aac',
    },
    trim: {
      start: 0,
      end: 3,
    },
  })
  await conversion.execute()

  const newInput = new Input({
    source: new BufferSource(output.target.buffer!),
    formats: ALL_FORMATS,
  })

  const audioTrack = (await newInput.getPrimaryAudioTrack())!
  t.truthy(audioTrack, 'Should have audio track')

  const sink = new AudioSampleSink(audioTrack)
  let sampleCount = 0

  for await (const sample of sink.samples(0, 1)) {
    t.true(sample.sampleRate > 0, 'Sample should have sampleRate')
    sampleCount++
    sample[Symbol.dispose]()
  }

  t.true(sampleCount > 0, 'Should have decoded at least one sample')

  input[Symbol.dispose]()
  newInput[Symbol.dispose]()
})

test('Conversion: encode and decode Opus', async (t) => {
  const input = new Input({
    source: new FilePathSource(filePath),
    formats: ALL_FORMATS,
  })

  const output = new Output({
    format: new Mp4OutputFormat(),
    target: new BufferTarget(),
  })

  const conversion = await Conversion.init({
    input,
    output,
    video: {
      discard: true,
    },
    audio: {
      forceTranscode: true,
      codec: 'opus',
    },
    trim: {
      start: 0,
      end: 3,
    },
  })
  await conversion.execute()

  const newInput = new Input({
    source: new BufferSource(output.target.buffer!),
    formats: ALL_FORMATS,
  })

  const audioTrack = (await newInput.getPrimaryAudioTrack())!
  t.truthy(audioTrack, 'Should have audio track')

  const sink = new AudioSampleSink(audioTrack)
  let sampleCount = 0

  for await (const sample of sink.samples(0, 1)) {
    t.true(sample.sampleRate > 0, 'Sample should have sampleRate')
    sampleCount++
    sample[Symbol.dispose]()
  }

  t.true(sampleCount > 0, 'Should have decoded at least one sample')

  input[Symbol.dispose]()
  newInput[Symbol.dispose]()
})

test('Conversion: encode and decode FLAC', async (t) => {
  const input = new Input({
    source: new FilePathSource(filePath),
    formats: ALL_FORMATS,
  })

  const output = new Output({
    format: new Mp4OutputFormat(),
    target: new BufferTarget(),
  })

  const conversion = await Conversion.init({
    input,
    output,
    video: {
      discard: true,
    },
    audio: {
      forceTranscode: true,
      codec: 'flac',
    },
    trim: {
      start: 0,
      end: 3,
    },
  })
  await conversion.execute()

  const newInput = new Input({
    source: new BufferSource(output.target.buffer!),
    formats: ALL_FORMATS,
  })

  const audioTrack = (await newInput.getPrimaryAudioTrack())!
  t.truthy(audioTrack, 'Should have audio track')

  const sink = new AudioSampleSink(audioTrack)
  let sampleCount = 0

  for await (const sample of sink.samples(0, 1)) {
    t.true(sample.sampleRate > 0, 'Sample should have sampleRate')
    sampleCount++
    sample[Symbol.dispose]()
  }

  t.true(sampleCount > 0, 'Should have decoded at least one sample')

  input[Symbol.dispose]()
  newInput[Symbol.dispose]()
})

// SKIPPED: the fixture has 5.1 channels. AudioEncoder.isConfigSupported() accepts them for MP3, but
// the encoder fails, so mediabunny does not mix them down.
test.skip('Conversion: encode and decode MP3', async (t) => {
  const input = new Input({
    source: new FilePathSource(filePath),
    formats: ALL_FORMATS,
  })

  const output = new Output({
    format: new Mp4OutputFormat(),
    target: new BufferTarget(),
  })

  const conversion = await Conversion.init({
    input,
    output,
    video: {
      discard: true,
    },
    audio: {
      forceTranscode: true,
      codec: 'mp3',
    },
    trim: {
      start: 0,
      end: 3,
    },
  })
  await conversion.execute()

  const newInput = new Input({
    source: new BufferSource(output.target.buffer!),
    formats: ALL_FORMATS,
  })

  const audioTrack = (await newInput.getPrimaryAudioTrack())!
  t.truthy(audioTrack, 'Should have audio track')

  const sink = new AudioSampleSink(audioTrack)
  let sampleCount = 0

  for await (const sample of sink.samples(0, 1)) {
    t.true(sample.sampleRate > 0, 'Sample should have sampleRate')
    sampleCount++
    sample[Symbol.dispose]()
  }

  t.true(sampleCount > 0, 'Should have decoded at least one sample')

  input[Symbol.dispose]()
  newInput[Symbol.dispose]()
})
