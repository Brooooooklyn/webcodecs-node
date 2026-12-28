/**
 * Control messages: configure(), encode() and decode() take effect in the order of the calls, the
 * same way in all four codec classes.
 */

import test from 'ava'

import {
  AudioData,
  AudioDecoder,
  AudioEncoder,
  VideoDecoder,
  VideoEncoder,
  VideoFrame,
  type EncodedAudioChunk,
  type EncodedVideoChunk,
} from '../index.js'
import { blockUntilQueueEmpty, delay } from './helpers/index.js'

type Codec = VideoEncoder | VideoDecoder | AudioEncoder | AudioDecoder

interface Callbacks {
  output: (timestamp: number) => void
  error: (error: DOMException) => void
}

interface CodecCase {
  name: string
  make(callbacks: Callbacks): Codec
  configure(codec: Codec): void
  configureUnsupported(codec: Codec): void
  /** Queues an item whose output has this timestamp. */
  queue(codec: Codec, timestamp: number): void
}

const VIDEO = { codec: 'vp8', width: 64, height: 64, hardwareAcceleration: 'prefer-software' } as const
const AUDIO = { codec: 'opus', sampleRate: 48_000, numberOfChannels: 1 }
const STEP = 20_000

const queueSize = (codec: Codec) => ('encodeQueueSize' in codec ? codec.encodeQueueSize : codec.decodeQueueSize)

function videoFrame(timestamp: number) {
  const data = new Uint8Array(64 * 64 * 1.5).fill((timestamp / STEP) % 256)
  return new VideoFrame(data, { format: 'I420', codedWidth: 64, codedHeight: 64, timestamp })
}

function audioData(timestamp: number) {
  const data = Float32Array.from({ length: 960 }, (_, i) => Math.sin((timestamp / STEP) * 960 + i) / 2)
  return new AudioData({
    format: 'f32',
    sampleRate: 48_000,
    numberOfChannels: 1,
    numberOfFrames: 960,
    timestamp,
    data,
  })
}

async function codecCases(items: number): Promise<CodecCase[]> {
  const encoders: CodecCase[] = [
    {
      name: 'VideoEncoder',
      make: ({ output, error }) => new VideoEncoder({ output: (chunk) => output(chunk.timestamp), error }),
      configure: (codec) => (codec as VideoEncoder).configure(VIDEO),
      configureUnsupported: (codec) => (codec as VideoEncoder).configure({ ...VIDEO, codec: 'bogus' }),
      queue(codec, timestamp) {
        const frame = videoFrame(timestamp)
        ;(codec as VideoEncoder).encode(frame)
        frame.close()
      },
    },
    {
      name: 'AudioEncoder',
      make: ({ output, error }) => new AudioEncoder({ output: (chunk) => output(chunk.timestamp), error }),
      configure: (codec) => (codec as AudioEncoder).configure(AUDIO),
      configureUnsupported: (codec) => (codec as AudioEncoder).configure({ ...AUDIO, codec: 'bogus' }),
      queue(codec, timestamp) {
        const data = audioData(timestamp)
        ;(codec as AudioEncoder).encode(data)
        data.close()
      },
    },
  ]

  const videoChunks: EncodedVideoChunk[] = []
  const videoEncoder = new VideoEncoder({ output: (chunk) => videoChunks.push(chunk), error: console.error })
  videoEncoder.configure(VIDEO)
  const audioChunks: EncodedAudioChunk[] = []
  const audioEncoder = new AudioEncoder({ output: (chunk) => audioChunks.push(chunk), error: console.error })
  audioEncoder.configure(AUDIO)
  for (let i = 0; i < items; i++) {
    encoders[0].queue(videoEncoder, i * STEP)
    encoders[1].queue(audioEncoder, i * STEP)
  }
  await Promise.all([videoEncoder.flush(), audioEncoder.flush()])
  videoEncoder.close()
  audioEncoder.close()

  return [
    ...encoders,
    {
      name: 'VideoDecoder',
      make: ({ output, error }) =>
        new VideoDecoder({
          output(frame) {
            output(frame.timestamp)
            frame.close()
          },
          error,
        }),
      configure: (codec) => (codec as VideoDecoder).configure({ codec: 'vp8' }),
      configureUnsupported: (codec) => (codec as VideoDecoder).configure({ codec: 'bogus' }),
      queue: (codec, timestamp) => (codec as VideoDecoder).decode(videoChunks[timestamp / STEP]),
    },
    {
      name: 'AudioDecoder',
      make: ({ output, error }) =>
        new AudioDecoder({
          output(data) {
            output(data.timestamp)
            data.close()
          },
          error,
        }),
      configure: (codec) => (codec as AudioDecoder).configure(AUDIO),
      configureUnsupported: (codec) => (codec as AudioDecoder).configure({ ...AUDIO, codec: 'bogus' }),
      queue: (codec, timestamp) => (codec as AudioDecoder).decode(audioChunks[timestamp / STEP]),
    },
  ]
}

test('configure() with an unsupported config closes the codec after the outputs of the work before it', async (t) => {
  const items = 8
  for (const codecCase of await codecCases(items + 2)) {
    const { name } = codecCase
    const log: Array<number | string> = []
    const codec = codecCase.make({
      output: (timestamp) => log.push(timestamp),
      error: (error) => log.push(`${error.name}, ${codec.state}`),
    })
    codecCase.configure(codec)
    for (let i = 0; i < items; i++) codecCase.queue(codec, i * STEP)
    codecCase.configureUnsupported(codec)

    // The codec cannot know yet, so all of this is still allowed, and dropped.
    t.is(codec.state, 'configured', name)
    codecCase.queue(codec, 0)
    t.is(queueSize(codec), items + 1, name)
    codecCase.configure(codec)
    await t.throwsAsync(codec.flush(), { name: 'NotSupportedError' }, name)
    await delay(20)

    // An encoder can have an output more for what its delay held back.
    const outputs = log.slice(0, items)
    t.deepEqual(
      outputs,
      Array.from({ length: items }, (_, i) => i * STEP),
      `${name}: outputs`,
    )
    t.is(log.at(-1), 'NotSupportedError, closed', name)
    t.is(log.filter((entry) => typeof entry === 'string').length, 1, `${name}: errors`)
    t.true(log.length <= items + 2, `${name}: ${log.join(' ')}`)
    t.is(queueSize(codec), 0, name)
  }
})

test('the queue size does not change while the listeners of a dequeue event run', async (t) => {
  // So many that the first event comes before the worker is through
  const items = 600
  const sleeper = new Int32Array(new SharedArrayBuffer(4))
  for (const codecCase of await codecCases(items)) {
    const { name } = codecCase
    const seen: number[] = []
    const changed: string[] = []
    const codec = codecCase.make({ output: () => {}, error: (error) => t.fail(`${name}: ${error.message}`) })
    const listener = () => {
      const size = queueSize(codec)
      if (seen.at(-1) !== size) seen.push(size)
      // The worker goes on meanwhile.
      Atomics.wait(sleeper, 0, 0, 5)
      if (queueSize(codec) !== size) changed.push(`${size} -> ${queueSize(codec)}`)
    }
    codec.ondequeue = listener
    codec.addEventListener('dequeue', listener)
    codecCase.configure(codec)
    for (let i = 0; i < items; i++) codecCase.queue(codec, i * STEP)
    await codec.flush()
    while (queueSize(codec) > 0 || seen.at(-1) !== 0) await delay(5)

    t.deepEqual(changed, [], name)
    // Every event shows a smaller queue than the one before.
    t.deepEqual(
      seen,
      [...new Set(seen)].toSorted((a, b) => b - a),
      name,
    )
    codec.close()
  }
})

test('work queued by a dequeue listener shows in the queue size at once', async (t) => {
  for (const codecCase of await codecCases(3)) {
    const { name } = codecCase
    const codec = codecCase.make({ output: () => {}, error: (error) => t.fail(`${name}: ${error.message}`) })
    const sizes = new Promise<number[]>((resolve) => {
      codec.addEventListener(
        'dequeue',
        () => {
          const before = queueSize(codec)
          codecCase.queue(codec, STEP)
          const after = queueSize(codec)
          codec.reset()
          resolve([before, after, queueSize(codec)])
        },
        { once: true },
      )
    })
    codecCase.configure(codec)
    codecCase.queue(codec, 0)
    // The microtask that sends the item
    await Promise.resolve()
    blockUntilQueueEmpty(codec)
    t.deepEqual(await sizes, [0, 1, 0], name)
    codec.close()
  }
})
