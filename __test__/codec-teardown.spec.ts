/**
 * Codec teardown tests: close()/reset() preempt queued work, flush() after an
 * error, and memory a closed encoder keeps.
 *
 * Expected behavior is what Chrome 155 does:
 * - close()/reset() return without waiting for queued work. No output or error
 *   callback for earlier work runs afterwards; one dequeue event follows when
 *   work was still queued or a dequeue event was still on its way.
 * - A codec only counts as closed by an error once its error callback ran.
 *   Before that, close()/reset() succeed and drop the error, and a flush fails
 *   with that error. After it, flush() fails with InvalidStateError.
 * - The NotSupportedError configure() reports for an unsupported config is such
 *   an error. Chrome 155 kept it across reset(); the specification and WPT drop
 *   it, and so do we.
 */

import { execFileSync, spawnSync } from 'node:child_process'

import test from 'ava'

import {
  AudioData,
  AudioDecoder,
  AudioEncoder,
  EncodedAudioChunk,
  EncodedVideoChunk,
  VideoDecoder,
  VideoEncoder,
  VideoFrame,
  createVideoFrameFromRGBA16Float,
  type AudioDecoderConfig,
  type VideoDecoderConfig,
} from '../index.js'
import { blockUntilQueueEmpty, delay, waitFor } from './helpers/index.js'

interface TeardownCodec {
  readonly state: string
  readonly encodeQueueSize?: number
  readonly decodeQueueSize?: number
  ondequeue: ((event: Event) => unknown) | null
  close(): void
  reset(): void
  flush(): Promise<void>
  addEventListener(type: string, listener: () => void): void
  dispatchEvent(event: Event | string): boolean
}

// Lets the deferred send microtasks hand queued work to the worker.
async function sendQueued() {
  await Promise.resolve()
  await Promise.resolve()
}

// Blocks the JS thread without running the event loop, so the worker can
// finish work whose callbacks cannot be delivered yet.
function blockJsThread(ms: number) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms)
}

function i420Frame(width: number, height: number, index: number, timestamp = index * 33_333) {
  const data = new Uint8Array((width * height * 3) / 2)
  for (let i = 0; i < data.length; i++) data[i] = (i * 7 + index * 13) & 0xff
  return new VideoFrame(data, { format: 'I420', codedWidth: width, codedHeight: height, timestamp })
}

function audioData(index: number, timestamp = index * 20_000) {
  const frames = 960
  const data = new Float32Array(frames * 2)
  for (let i = 0; i < data.length; i++) data[i] = Math.sin((index * frames + i) * 0.01) * 0.5
  return new AudioData({
    format: 'f32',
    sampleRate: 48_000,
    numberOfChannels: 2,
    numberOfFrames: frames,
    timestamp,
    data,
  })
}

async function encodeVp8Chunks(count: number, width = 320, height = 240) {
  const chunks: EncodedVideoChunk[] = []
  let config: VideoDecoderConfig | undefined
  const encoder = new VideoEncoder({
    output: (chunk, metadata) => {
      chunks.push(chunk)
      config ??= metadata?.decoderConfig as VideoDecoderConfig | undefined
    },
    error: (error) => {
      throw error
    },
  })
  encoder.configure({ codec: 'vp8', width, height, hardwareAcceleration: 'prefer-software' })
  for (let i = 0; i < count; i++) {
    const frame = i420Frame(width, height, i)
    encoder.encode(frame, { keyFrame: true })
    frame.close()
  }
  await encoder.flush()
  encoder.close()
  return { chunks, config: config! }
}

async function encodeOpusChunks(count: number) {
  const chunks: EncodedAudioChunk[] = []
  let config: AudioDecoderConfig | undefined
  const encoder = new AudioEncoder({
    output: (chunk, metadata) => {
      chunks.push(chunk)
      config ??= metadata?.decoderConfig as AudioDecoderConfig | undefined
    },
    error: (error) => {
      throw error
    },
  })
  encoder.configure({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 2 })
  for (let i = 0; i < count; i++) {
    const data = audioData(i)
    encoder.encode(data)
    data.close()
  }
  await encoder.flush()
  encoder.close()
  return { chunks, config: config! }
}

type Record = (entry: string, error?: DOMException) => void

interface CodecCase {
  name: string
  // Creates a configured codec whose callbacks write to `record`.
  make(record: Record): TeardownCodec
  // Queues work synchronously.
  queue(codec: TeardownCodec): void
  // Queues one work item synchronously.
  queueOne(codec: TeardownCodec): void
}

async function codecCases(): Promise<CodecCase[]> {
  const video = await encodeVp8Chunks(12)
  const audio = await encodeOpusChunks(400)
  return [
    {
      name: 'VideoEncoder',
      make: (record) => {
        const codec = new VideoEncoder({ output: () => record('output'), error: (e) => record('error:' + e.name) })
        codec.configure({ codec: 'vp8', width: 640, height: 480, hardwareAcceleration: 'prefer-software' })
        return codec
      },
      queue: (codec) => {
        for (let i = 0; i < 12; i++) {
          const frame = i420Frame(640, 480, i)
          ;(codec as VideoEncoder).encode(frame, { keyFrame: true })
          frame.close()
        }
      },
      queueOne: (codec) => {
        const frame = i420Frame(640, 480, 0)
        ;(codec as VideoEncoder).encode(frame, { keyFrame: true })
        frame.close()
      },
    },
    {
      name: 'VideoDecoder',
      make: (record) => {
        const codec = new VideoDecoder({
          output: (frame) => {
            record('output')
            frame.close()
          },
          error: (e) => record('error:' + e.name),
        })
        codec.configure({ ...video.config, hardwareAcceleration: 'prefer-software' })
        return codec
      },
      queue: (codec) => {
        for (const chunk of video.chunks) (codec as VideoDecoder).decode(chunk)
      },
      queueOne: (codec) => (codec as VideoDecoder).decode(video.chunks[0]),
    },
    {
      name: 'AudioEncoder',
      make: (record) => {
        const codec = new AudioEncoder({ output: () => record('output'), error: (e) => record('error:' + e.name) })
        codec.configure({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 2 })
        return codec
      },
      queue: (codec) => {
        for (let i = 0; i < 400; i++) {
          const data = audioData(i)
          ;(codec as AudioEncoder).encode(data)
          data.close()
        }
      },
      queueOne: (codec) => {
        const data = audioData(0)
        ;(codec as AudioEncoder).encode(data)
        data.close()
      },
    },
    {
      name: 'AudioDecoder',
      make: (record) => {
        const codec = new AudioDecoder({
          output: (data) => {
            record('output')
            data.close()
          },
          error: (e) => record('error:' + e.name),
        })
        codec.configure(audio.config)
        return codec
      },
      queue: (codec) => {
        for (const chunk of audio.chunks) (codec as AudioDecoder).decode(chunk)
      },
      queueOne: (codec) => (codec as AudioDecoder).decode(audio.chunks[0]),
    },
  ]
}

// Records each callback with whether it ran before or after the teardown call returned.
function phasedLog() {
  const entries: string[] = []
  let after = false
  return {
    record: (entry: string) => entries.push(`${entry}@${after ? 'after' : 'before'}`),
    markTeardown: () => {
      after = true
    },
    entries: () => [...entries],
    after: () => entries.filter((entry) => entry.endsWith('@after')),
  }
}

function queueSize(codec: TeardownCodec) {
  return codec.encodeQueueSize ?? codec.decodeQueueSize ?? 0
}

for (const teardown of ['close', 'reset'] as const) {
  test(`${teardown}() drops queued work: no output or error callback runs afterwards`, async (t) => {
    for (const codecCase of await codecCases()) {
      const log = phasedLog()
      const codec = codecCase.make(log.record)
      codec.ondequeue = () => log.record('dequeue')
      codecCase.queue(codec)
      await sendQueued()

      t.notThrows(() => codec[teardown](), `${codecCase.name}.${teardown}()`)
      log.markTeardown()
      await delay(300)

      const late = log.after()
      t.deepEqual(
        late.filter((entry) => !entry.startsWith('dequeue')),
        [],
        `${codecCase.name}: callbacks for work queued before ${teardown}()`,
      )
      t.true(
        late.length <= 1,
        `${codecCase.name}: at most one dequeue event after ${teardown}(), got ${late.join(' ')}`,
      )
      t.is(codec.state, teardown === 'close' ? 'closed' : 'unconfigured')
      if (teardown === 'reset') codec.close()
    }
  })

  test(`${teardown}() with work still queued fires one dequeue event`, async (t) => {
    for (const codecCase of await codecCases()) {
      const log = phasedLog()
      const codec = codecCase.make(log.record)
      codec.ondequeue = () => log.record('dequeue')
      // No microtask runs before the teardown, so all of this work is still queued.
      codecCase.queue(codec)
      codec[teardown]()
      log.markTeardown()
      // Wait for the event itself: a fixed delay can end first when another test
      // blocks the JS thread, because timers run before queued native callbacks.
      await waitFor(() => log.after().length > 0, `${codecCase.name}: dequeue event after ${teardown}()`)
      await delay(100)

      t.deepEqual(log.after(), ['dequeue@after'], codecCase.name)
      if (teardown === 'reset') codec.close()
    }
  })

  // Serial, because ava runs a file's serial tests before the others: the spin
  // below runs no timers, and in x64 Node under Rosetta at background priority it
  // took about 11 s, longer than the waitFor() of the tests that ran with it.
  test.serial(
    `${teardown}() after the worker emptied the queue still fires the dequeue event JS has not seen`,
    async (t) => {
      for (const codecCase of await codecCases()) {
        const log = phasedLog()
        const codec = codecCase.make(log.record)
        codec.ondequeue = () => log.record('dequeue')
        codecCase.queue(codec)
        // Only microtasks run in this loop, so the dequeue events the worker fires
        // cannot be delivered before the teardown.
        const deadline = Date.now() + 60_000
        while (queueSize(codec) > 0 && Date.now() < deadline) await Promise.resolve()
        t.is(queueSize(codec), 0, `${codecCase.name}: the worker emptied the queue`)
        t.deepEqual(log.entries(), [], `${codecCase.name}: nothing delivered before ${teardown}()`)

        codec[teardown]()
        log.markTeardown()
        await waitFor(() => log.after().length > 0, `${codecCase.name}: dequeue event after ${teardown}()`)
        // A second event would be queued with the first one; give it time to arrive.
        await delay(100)

        t.deepEqual(log.after(), ['dequeue@after'], codecCase.name)
        if (teardown === 'reset') codec.close()
      }
    },
  )

  // The event being dispatched is already visible, so tearing down from its
  // handler must not replace it. The queue is empty by then, so no event follows.
  // Chrome's encoders match; its decoders fire one more dequeue event on every
  // close() and reset() from the configured state, even an idle one, which the
  // spec only asks for when decodeQueueSize > 0.
  test(`${teardown}() from the ondequeue handler fires no second event`, async (t) => {
    for (const codecCase of await codecCases()) {
      const events: string[] = []
      const errors: string[] = []
      const codec = codecCase.make((entry) => {
        if (entry !== 'output') errors.push(entry)
      })
      codec.ondequeue = () => {
        events.push(`dequeue:${codec.state}`)
        if (events.length === 1) codec[teardown]()
      }
      codecCase.queueOne(codec)
      await waitFor(() => events.length > 0, `${codecCase.name}: dequeue event`)
      // A second event would be queued by the teardown; give it time to arrive.
      await delay(100)

      t.deepEqual(events, ['dequeue:configured'], codecCase.name)
      t.deepEqual(errors, [], codecCase.name)
      t.is(codec.state, teardown === 'close' ? 'closed' : 'unconfigured', codecCase.name)
      if (teardown === 'reset') codec.close()
    }
  })
}

// Worker errors that JS has not seen yet: the error callback cannot run while the
// JS thread is blocked, so the worker has already closed the codec natively.
function opaqueFrameEncoder(record: Record) {
  const encoder = new VideoEncoder({ output: () => record('output'), error: (e) => record('error:' + e.name) })
  encoder.configure({ codec: 'vp8', width: 16, height: 16, hardwareAcceleration: 'prefer-software' })
  const frame = createVideoFrameFromRGBA16Float(new Uint16Array(16 * 16 * 4), {
    codedWidth: 16,
    codedHeight: 16,
    timestamp: 0,
  })
  encoder.encode(frame)
  frame.close()
  return encoder
}

function junkAacDecoder(record: Record) {
  const decoder = new AudioDecoder({
    output: (data) => {
      record('output')
      data.close()
    },
    error: (e) => record('error:' + e.name),
  })
  // AAC-LC 48 kHz stereo AudioSpecificConfig; the chunks are noise
  decoder.configure({
    codec: 'mp4a.40.2',
    sampleRate: 48_000,
    numberOfChannels: 2,
    description: new Uint8Array([0x11, 0x90]),
  })
  for (let i = 0; i < 4; i++) {
    const data = new Uint8Array(400)
    for (let j = 0; j < data.length; j++) data[j] = (j * 151 + i * 89 + 7) & 0xff
    decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: i * 21_333, data }))
  }
  return decoder
}

const workerErrorCases: Array<[string, (record: Record) => TeardownCodec, string]> = [
  ['VideoEncoder opaque frame', opaqueFrameEncoder, 'error:OperationError'],
  ['AudioDecoder corrupt AAC', junkAacDecoder, 'error:EncodingError'],
]

for (const teardown of ['close', 'reset'] as const) {
  test(`${teardown}() succeeds and drops a worker error whose callback has not run`, async (t) => {
    for (const [name, make] of workerErrorCases) {
      const log: string[] = []
      const codec = make((entry) => log.push(entry))
      await sendQueued()
      blockJsThread(300)

      t.notThrows(() => codec[teardown](), `${name}: ${teardown}()`)
      await delay(300)
      t.deepEqual(log, [], `${name}: no callback after ${teardown}()`)
      t.is(codec.state, teardown === 'close' ? 'closed' : 'unconfigured', name)
      if (teardown === 'reset') codec.close()
    }
  })

  // Building the dropped error's DOMException would read the page's global
  // DOMException, and a throw there would become an uncaught exception. Chrome
  // builds it natively, so no page code runs for a dropped error.
  // Serial: the global stays replaced across an await.
  test.serial(`${teardown}() drops a worker error without reading the global DOMException`, async (t) => {
    const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'DOMException')!
    for (const [name, make] of workerErrorCases) {
      const log: string[] = []
      const codec = make((entry) => log.push(entry))
      await sendQueued()
      blockJsThread(300)

      codec[teardown]()
      Object.defineProperty(globalThis, 'DOMException', {
        configurable: true,
        get: () => {
          log.push('DOMException read')
          return descriptor.value
        },
      })
      try {
        await delay(300)
      } finally {
        Object.defineProperty(globalThis, 'DOMException', descriptor)
      }
      t.deepEqual(log, [], `${name}: nothing runs after ${teardown}()`)
      if (teardown === 'reset') codec.close()
    }
  })
}

test('reset() leaves an encoder usable after dropping a worker error', async (t) => {
  const log: string[] = []
  const encoder = opaqueFrameEncoder((entry) => log.push(entry))
  await sendQueued()
  blockJsThread(300)
  encoder.reset()

  encoder.configure({ codec: 'vp8', width: 16, height: 16, hardwareAcceleration: 'prefer-software' })
  const frame = i420Frame(16, 16, 0)
  encoder.encode(frame)
  frame.close()
  await encoder.flush()
  t.deepEqual(log, ['output'])
  encoder.close()
})

for (const [name, make, expected] of workerErrorCases) {
  test(`${name}: a flush pending when the error lands rejects with that error after the error callback`, async (t) => {
    const log: string[] = []
    const codec = make((entry) => log.push(entry))
    await codec.flush().catch((error: unknown) => {
      log.push(`flush:${(error as DOMException).name}:${error instanceof DOMException}`)
    })
    t.deepEqual(log, [expected, `flush:${expected.slice('error:'.length)}:true`])
  })
}

// Work that succeeds, then work that fails, then flush(). The flush buffers the
// outputs of the first work; they must reach JS before the error callback, never
// after the error closed the codec. Chrome: outputs, error, flush rejection.
const RESTART_TIMESTAMP = 100_000_000

interface FailAfterOutputCase {
  name: string
  // Configures the codec, queues `good` successful work items and one failing
  // item, and returns the codec. Synchronous, so a flush() right after it is
  // pending before the worker starts.
  run(record: Record, good: number, onOutput?: (timestamp: number) => void): TeardownCodec
  // Reconfigures after reset() and queues one successful work item.
  restart(codec: TeardownCodec): void
  error: string
}

function audioEncoder(record: Record, onOutput?: (timestamp: number) => void): AudioEncoder {
  return new AudioEncoder({
    output: (chunk) => {
      onOutput?.(chunk.timestamp)
      record('output')
    },
    error: (e) => record('error:' + e.name, e),
  })
}

function encodeAudio(encoder: AudioEncoder, count: number): void {
  for (let i = 0; i < count; i++) {
    const data = audioData(i)
    encoder.encode(data)
    data.close()
  }
}

function restartOpus(codec: TeardownCodec): void {
  const encoder = codec as AudioEncoder
  encoder.configure({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 2 })
  const data = audioData(0, RESTART_TIMESTAMP)
  encoder.encode(data)
  data.close()
}

async function failAfterOutputCases(maxGood = 3, videoSize = 320): Promise<FailAfterOutputCase[]> {
  const video = await encodeVp8Chunks(maxGood, videoSize, (videoSize * 3) / 4)
  const audio = await encodeOpusChunks(maxGood)
  return [
    {
      name: 'VideoEncoder: opaque frame',
      error: 'OperationError',
      run: (record, good, onOutput) => {
        const encoder = new VideoEncoder({
          output: (chunk) => {
            onOutput?.(chunk.timestamp)
            record('output')
          },
          error: (e) => record('error:' + e.name, e),
        })
        encoder.configure({ codec: 'vp8', width: 16, height: 16, hardwareAcceleration: 'prefer-software' })
        for (let i = 0; i < good; i++) {
          const frame = i420Frame(16, 16, i)
          encoder.encode(frame, { keyFrame: true })
          frame.close()
        }
        const opaque = createVideoFrameFromRGBA16Float(new Uint16Array(16 * 16 * 4), {
          codedWidth: 16,
          codedHeight: 16,
          timestamp: good * 33_333,
        })
        encoder.encode(opaque)
        opaque.close()
        return encoder
      },
      restart: (codec) => {
        const encoder = codec as VideoEncoder
        encoder.configure({ codec: 'vp8', width: 16, height: 16, hardwareAcceleration: 'prefer-software' })
        const frame = i420Frame(16, 16, 0, RESTART_TIMESTAMP)
        encoder.encode(frame, { keyFrame: true })
        frame.close()
      },
    },
    {
      name: 'VideoDecoder: corrupt chunk',
      error: 'EncodingError',
      run: (record, good, onOutput) => {
        const decoder = new VideoDecoder({
          output: (frame) => {
            onOutput?.(frame.timestamp)
            record('output')
            frame.close()
          },
          error: (e) => record('error:' + e.name, e),
        })
        // Low latency: each chunk decodes on its own, so the corrupt one fails in decode()
        decoder.configure({ ...video.config, optimizeForLatency: true, hardwareAcceleration: 'prefer-software' })
        for (let i = 0; i < good; i++) decoder.decode(video.chunks[i])
        decoder.decode(new EncodedVideoChunk({ type: 'key', timestamp: good * 33_333, data: new Uint8Array([0]) }))
        return decoder
      },
      restart: (codec) => {
        const decoder = codec as VideoDecoder
        decoder.configure({ ...video.config, optimizeForLatency: true, hardwareAcceleration: 'prefer-software' })
        const source = video.chunks[0]
        const data = new Uint8Array(source.byteLength)
        source.copyTo(data)
        decoder.decode(new EncodedVideoChunk({ type: source.type, timestamp: RESTART_TIMESTAMP, data }))
      },
    },
    {
      name: 'AudioEncoder: input that cannot be mixed down',
      error: 'EncodingError',
      run: (record, good, onOutput) => {
        const encoder = audioEncoder(record, onOutput)
        encoder.configure({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 2 })
        encodeAudio(encoder, good)
        // No channel layout is known for 32 channels, so there is no way to stereo
        const data = new AudioData({
          format: 'f32-planar',
          sampleRate: 48_000,
          numberOfFrames: 960,
          numberOfChannels: 32,
          timestamp: good * 20_000,
          data: new Float32Array(960 * 32),
        })
        encoder.encode(data)
        data.close()
        return encoder
      },
      restart: restartOpus,
    },
    {
      // MP3 has no 96 kHz. Only the encoder knows, so the queued reconfigure fails
      // on the worker.
      name: 'AudioEncoder: reconfigure the encoder cannot open',
      error: 'NotSupportedError',
      run: (record, good, onOutput) => {
        const encoder = audioEncoder(record, onOutput)
        encoder.configure({ codec: 'pcm-s16', sampleRate: 48_000, numberOfChannels: 2 })
        encodeAudio(encoder, good)
        encoder.configure({ codec: 'mp3', sampleRate: 96_000, numberOfChannels: 2 })
        return encoder
      },
      restart: restartOpus,
    },
    {
      name: 'AudioDecoder: corrupt chunk',
      error: 'EncodingError',
      run: (record, good, onOutput) => {
        const decoder = new AudioDecoder({
          output: (data) => {
            onOutput?.(data.timestamp)
            record('output')
            data.close()
          },
          error: (e) => record('error:' + e.name, e),
        })
        decoder.configure(audio.config)
        for (let i = 0; i < good; i++) decoder.decode(audio.chunks[i])
        // An Opus code 3 packet that declares zero frames
        decoder.decode(
          new EncodedAudioChunk({ type: 'key', timestamp: good * 20_000, data: new Uint8Array([0x03, 0x00]) }),
        )
        return decoder
      },
      restart: (codec) => {
        const decoder = codec as AudioDecoder
        decoder.configure(audio.config)
        const source = audio.chunks[0]
        const data = new Uint8Array(source.byteLength)
        source.copyTo(data)
        decoder.decode(new EncodedAudioChunk({ type: source.type, timestamp: RESTART_TIMESTAMP, data }))
      },
    },
  ]
}

test('outputs of work before a failure reach JS before the error callback, and the pending flush rejects after it', async (t) => {
  for (const failCase of await failAfterOutputCases()) {
    const log: string[] = []
    const codec = failCase.run((entry) => log.push(entry), 2)
    await codec.flush().catch((error: unknown) => log.push(`flush:${(error as DOMException).name}`))
    await delay(100)
    t.deepEqual(log, ['output', 'output', `error:${failCase.error}`, `flush:${failCase.error}`], failCase.name)
    t.is(codec.state, 'closed', failCase.name)
  }
})

test('a pending flush rejects with the very error that the error callback gets', async (t) => {
  const makers: Array<[string, (record: Record) => TeardownCodec]> = []
  for (const failCase of await failAfterOutputCases()) {
    makers.push([failCase.name, (record) => failCase.run(record, 1)])
  }
  for (const [Codec, config] of [
    [VideoEncoder, { width: 16, height: 16 }],
    [VideoDecoder, {}],
    [AudioEncoder, { sampleRate: 48_000, numberOfChannels: 1 }],
    [AudioDecoder, { sampleRate: 48_000, numberOfChannels: 1 }],
  ] as const) {
    const make = (record: Record) => {
      const codec = new Codec({ output: () => {}, error: (e: DOMException) => record('error', e) })
      ;(codec.configure as (config: object) => void)({ codec: 'bogus', ...config })
      return codec as unknown as TeardownCodec
    }
    makers.push([`${Codec.name}: unsupported config`, make])
  }
  for (const [name, make] of makers) {
    const errors: unknown[] = []
    const codec = make((_, error) => error && errors.push(error))
    // Every one of them, not just the first
    const flushes = await Promise.allSettled([codec.flush(), codec.flush()])
    t.is(errors.length, 1, name)
    for (const flush of flushes) t.is(flush.status === 'rejected' && flush.reason, errors[0], name)
    t.true((errors[0] as DOMException).message.length > 10, name)
  }
})

// Some Node-API versions cannot retain a primitive with napi_create_reference.
// Reporting it must not leave a pending exception that stops the remaining
// outputs and the codec's own error callback.
test.serial('primitive output exceptions do not stop later outputs or the codec error callback', async (t) => {
  for (const thrown of ['primitive-output-threw', 42] as const) {
    for (const failCase of await failAfterOutputCases()) {
      const log: string[] = []
      process.setUncaughtExceptionCaptureCallback((error) => {
        log.push(`uncaught:${String(error)}`)
      })
      try {
        const codec = failCase.run((entry) => {
          log.push(entry)
          if (entry === 'output') throw thrown
        }, 2)
        await codec.flush().catch((error: unknown) => log.push(`flush:${(error as DOMException).name}`))
        await delay(20)
      } finally {
        process.setUncaughtExceptionCaptureCallback(null)
      }
      t.deepEqual(
        log,
        [
          'output',
          `uncaught:${String(thrown)}`,
          'output',
          `uncaught:${String(thrown)}`,
          `error:${failCase.error}`,
          `flush:${failCase.error}`,
        ],
        `${String(thrown)}: ${failCase.name}`,
      )
    }
  }
})

// The exceptions of listeners are reported from a microtask, like those of other
// EventTargets in Node, so page code that replaces queueMicrotask can get in the way.
const failListener = (message: string) => () => {
  throw new Error(message)
}

// A failed exception scheduler must not leave a second exception pending and
// suppress the codec's own error callback. Report both exceptions.
test.serial('a failed exception scheduler does not stop codec error callbacks', async (t) => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'queueMicrotask')!
  for (const failCase of await failAfterOutputCases()) {
    const log: string[] = []
    process.setUncaughtExceptionCaptureCallback((error) => {
      log.push(`uncaught:${error instanceof Error ? error.message : String(error)}`)
    })
    try {
      Object.defineProperty(globalThis, 'queueMicrotask', {
        configurable: true,
        get() {
          throw new Error('queue-microtask-getter')
        },
      })
      const codec: TeardownCodec = failCase.run((entry) => {
        log.push(entry)
        if (entry === 'output') codec.dispatchEvent('output')
      }, 2)
      codec.addEventListener('output', failListener('listener-threw'))
      await codec.flush().catch((error: unknown) => log.push(`flush:${(error as DOMException).name}`))
      await delay(20)
    } finally {
      process.setUncaughtExceptionCaptureCallback(null)
      Object.defineProperty(globalThis, 'queueMicrotask', descriptor)
    }
    t.deepEqual(
      log.filter((entry) => entry === 'output'),
      ['output', 'output'],
      failCase.name,
    )
    t.deepEqual(
      log.filter((entry) => entry.startsWith('uncaught:')).sort(),
      [
        'uncaught:listener-threw',
        'uncaught:listener-threw',
        'uncaught:queue-microtask-getter',
        'uncaught:queue-microtask-getter',
      ].sort(),
      failCase.name,
    )
    t.deepEqual(log.slice(-2), [`error:${failCase.error}`, `flush:${failCase.error}`], failCase.name)
  }
})

// A scheduler that returns without running its callback has not reported the exception. A native
// backstop reports it after the current task, and a reporter retained by the scheduler is inert
// after that backstop releases the native reference.
test.serial('an unrun exception scheduler cannot suppress listener exceptions', async (t) => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'queueMicrotask')!
  for (const retain of [false, true]) {
    for (const failCase of await failAfterOutputCases()) {
      const label = `${retain ? 'retained no-op' : 'no-op'} scheduler: ${failCase.name}`
      const log: string[] = []
      const retainedReporters: Array<() => void> = []
      process.setUncaughtExceptionCaptureCallback((error) => {
        log.push(`uncaught:${error instanceof Error ? error.message : String(error)}`)
      })
      try {
        Object.defineProperty(globalThis, 'queueMicrotask', {
          configurable: true,
          writable: true,
          value: (reporter: () => void) => {
            if (retain) retainedReporters.push(reporter)
          },
        })
        const codec: TeardownCodec = failCase.run((entry) => {
          log.push(entry)
          if (entry === 'output') codec.dispatchEvent('output')
        }, 2)
        codec.addEventListener('output', failListener('listener-threw'))
        await codec.flush().catch((error: unknown) => log.push(`flush:${(error as DOMException).name}`))
        await waitFor(
          () => log.filter((entry) => entry.startsWith('uncaught:')).length >= 2,
          `${label}: listener exceptions`,
        )
        for (const reporter of retainedReporters) reporter()
        await delay(20)
      } finally {
        process.setUncaughtExceptionCaptureCallback(null)
        Object.defineProperty(globalThis, 'queueMicrotask', descriptor)
      }
      t.deepEqual(
        log.filter((entry) => !entry.startsWith('uncaught:')),
        ['output', 'output', `error:${failCase.error}`, `flush:${failCase.error}`],
        label,
      )
      t.deepEqual(
        log.filter((entry) => entry.startsWith('uncaught:')),
        ['uncaught:listener-threw', 'uncaught:listener-threw'],
        label,
      )
    }
  }
})

test.serial('an exception backstop runs between the outputs of a pending flush', async (t) => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'queueMicrotask')!
  const good = 1100
  for (const failCase of await failAfterOutputCases(good, 64)) {
    const log: string[] = []
    const uncaught: string[] = []
    let outputs = 0
    process.setUncaughtExceptionCaptureCallback((error) => {
      uncaught.push(error instanceof Error ? error.message : String(error))
    })
    try {
      Object.defineProperty(globalThis, 'queueMicrotask', {
        configurable: true,
        writable: true,
        value: () => {},
      })
      const codec: TeardownCodec = failCase.run((entry) => {
        if (entry === 'output') {
          outputs += 1
          if (outputs === 1000) codec.dispatchEvent('output')
        } else {
          log.push(entry)
        }
      }, good)
      codec.addEventListener('output', failListener('listener-threw'))
      await codec.flush().catch((error: unknown) => log.push(`flush:${(error as DOMException).name}`))
      await waitFor(() => uncaught.length > 0, `${failCase.name}: exception backstop`)
      await delay(20)
    } finally {
      process.setUncaughtExceptionCaptureCallback(null)
      Object.defineProperty(globalThis, 'queueMicrotask', descriptor)
    }
    t.is(outputs, good, failCase.name)
    t.deepEqual(uncaught, ['listener-threw'], failCase.name)
    t.deepEqual(log, [`error:${failCase.error}`, `flush:${failCase.error}`], failCase.name)
  }
})

// A page-provided scheduler can invoke the native reporter synchronously, throw after it, or
// invoke it again. Each listener exception owns one native reference, however the scheduler behaves.
test.serial('synchronous exception schedulers consume each listener exception once', async (t) => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'queueMicrotask')!
  let retainedReporter: (() => void) | undefined
  let reentrantCalls = 0
  const schedulers: {
    name: string
    retain?: boolean
    reenter?: boolean
    run(reporter: () => void): void
  }[] = [
    {
      name: 'synchronous reporter',
      run: (reporter) => reporter(),
    },
    {
      name: 'throw after synchronous reporter',
      run: (reporter) => {
        try {
          reporter()
        } catch {}
        throw new Error('queue-microtask-call')
      },
    },
    {
      name: 'repeated synchronous reporter',
      run: (reporter) => {
        let listenerError: unknown
        try {
          reporter()
        } catch (error) {
          listenerError = error
        }
        reporter()
        throw listenerError
      },
    },
    {
      name: 'retained reporter after scheduler failure',
      retain: true,
      run: (reporter) => {
        retainedReporter = reporter
        throw new Error('queue-microtask-call')
      },
    },
    {
      name: 'retained reporter re-entered by the exception handler',
      retain: true,
      reenter: true,
      run: (reporter) => {
        retainedReporter = reporter
        throw new Error('queue-microtask-call')
      },
    },
  ]
  const failCases = await failAfterOutputCases()
  for (const scheduler of schedulers) {
    for (const failCase of failCases) {
      const label = `${scheduler.name}: ${failCase.name}`
      retainedReporter = undefined
      reentrantCalls = 0
      const log: string[] = []
      process.setUncaughtExceptionCaptureCallback((error) => {
        if (scheduler.reenter) {
          reentrantCalls += 1
          retainedReporter?.()
        }
        log.push(`uncaught:${error instanceof Error ? error.message : String(error)}`)
      })
      try {
        Object.defineProperty(globalThis, 'queueMicrotask', {
          configurable: true,
          writable: true,
          value: (reporter: () => void) => scheduler.run(reporter),
        })
        const codec: TeardownCodec = failCase.run((entry) => {
          log.push(entry)
          if (entry === 'output') codec.dispatchEvent('output')
        }, 2)
        codec.addEventListener('output', failListener('listener-threw'))
        await codec.flush().catch((error: unknown) => log.push(`flush:${(error as DOMException).name}`))
        await delay(20)
        if (scheduler.retain) {
          t.truthy(retainedReporter, label)
          retainedReporter!()
        }
        if (scheduler.reenter) t.true(reentrantCalls > 0, label)
      } finally {
        process.setUncaughtExceptionCaptureCallback(null)
        Object.defineProperty(globalThis, 'queueMicrotask', descriptor)
      }
      t.deepEqual(
        log.filter((entry) => entry === 'output'),
        ['output', 'output'],
        label,
      )
      const expected = ['uncaught:listener-threw', 'uncaught:listener-threw']
      t.deepEqual(log.filter((entry) => entry.startsWith('uncaught:')).sort(), expected.sort(), label)
      t.deepEqual(log.slice(-2), [`error:${failCase.error}`, `flush:${failCase.error}`], label)
    }
  }
})

// The exceptions are built from the global DOMException, which page code can
// replace. When the replacement throws, a flush that reset() or close() aborts
// rejects with what was thrown, or with what a replaced constructor returned, as
// it is. A value whose cause is itself must not crash the process: napi-rs's
// Error::from follows `cause` with no limit. (Chrome builds a native DOMException.)
interface DOMExceptionReplacement {
  name: string
  // Replaces the global DOMException and returns the value the flush must reject with.
  install(): unknown
}

function errorCausedBySelf(message: string): Error {
  const error = new Error(message)
  error.cause = error
  return error
}

function replaceDOMExceptionWithThrowingGetter(thrown: unknown): unknown {
  Object.defineProperty(globalThis, 'DOMException', {
    configurable: true,
    get: () => {
      throw thrown
    },
  })
  return thrown
}

const domExceptionReplacements: DOMExceptionReplacement[] = [
  {
    name: 'getter throws an Error',
    install: () => replaceDOMExceptionWithThrowingGetter(new Error('replaced DOMException')),
  },
  {
    name: 'getter throws an Error whose cause is itself',
    install: () => replaceDOMExceptionWithThrowingGetter(errorCausedBySelf('replaced DOMException')),
  },
  {
    name: 'constructor returns an Error whose cause is itself',
    install: () => {
      const returned = errorCausedBySelf('replaced DOMException')
      Object.defineProperty(globalThis, 'DOMException', {
        configurable: true,
        writable: true,
        value: function ReplacedDOMException() {
          return returned
        },
      })
      return returned
    },
  },
  {
    name: 'getter throws a string',
    install: () => replaceDOMExceptionWithThrowingGetter('replaced DOMException'),
  },
]

/** How a flush() ended: with the replaced DOMException's `value`, or with a `Native` one. */
function rejection(error: unknown, value: unknown, Native: typeof DOMException): string {
  if (error === value) return 'flush:rejected with that value'
  return `flush:${error instanceof Native ? error.name : String(error)}`
}

// Like in Chrome the flush rejects with the exception that the error callback gets, so a
// replacement made there comes too late for it.
// Serial: the global stays replaced across an await.
test.serial('a pending flush still settles when page code replaced DOMException in the error callback', async (t) => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'DOMException')!
  for (const replacement of domExceptionReplacements) {
    for (const failCase of await failAfterOutputCases()) {
      const log: string[] = []
      let expected: unknown = Symbol('not replaced')
      // Cleared before the global is restored, so an error callback that comes
      // later cannot replace it again.
      let armed = true
      try {
        const codec = failCase.run((entry) => {
          log.push(entry)
          if (armed && entry.startsWith('error:')) {
            expected = replacement.install()
          }
        }, 2)
        const flush = codec.flush().then(
          () => 'flush:resolved',
          (error: unknown) => rejection(error, expected, descriptor.value),
        )
        // Await the flush with no timer. A flush that never settles (the bug)
        // fails the test: ava reports "Promise returned by test never
        // resolved" when the event loop runs empty, or the test fails at ava's
        // timeout. A timer could fail a flush that settles: if the JS thread is
        // blocked for longer than the timer before the flush's result reaches
        // JS, the overdue timer runs first.
        log.push(await flush)
      } finally {
        armed = false
        Object.defineProperty(globalThis, 'DOMException', descriptor)
      }
      t.deepEqual(
        log,
        ['output', 'output', `error:${failCase.error}`, `flush:${failCase.error}`],
        `${replacement.name}: ${failCase.name}`,
      )
    }
  }
})

const throwingDOMExceptionReplacements = [
  {
    name: 'getter throws',
    install(thrown: Error) {
      replaceDOMExceptionWithThrowingGetter(thrown)
    },
  },
  {
    name: 'constructor throws',
    install(thrown: Error) {
      Object.defineProperty(globalThis, 'DOMException', {
        configurable: true,
        writable: true,
        value: function ReplacedDOMException() {
          throw thrown
        },
      })
    },
  },
]

// Building the callback's DOMException still reports a replacement's exception
// as uncaught. That report must not overtake outputs produced before the error,
// and the pending flush must still reject. The capture callback restores the
// native global so the flush rejection does not depend on the replacement.
test.serial('buffered outputs precede a throwing DOMException replacement and the flush still settles', async (t) => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'DOMException')!
  for (const replacement of throwingDOMExceptionReplacements) {
    for (const failCase of await failAfterOutputCases()) {
      const log: string[] = []
      const thrown = new Error('replacement-threw')
      let resolveUncaught!: () => void
      const uncaught = new Promise<void>((resolve) => {
        resolveUncaught = resolve
      })
      process.setUncaughtExceptionCaptureCallback((error) => {
        log.push(`uncaught:${error instanceof Error ? error.message : String(error)}`)
        Object.defineProperty(globalThis, 'DOMException', descriptor)
        resolveUncaught()
      })
      try {
        replacement.install(thrown)
        const codec = failCase.run((entry) => log.push(entry), 2)
        const flush = codec.flush().then(
          () => 'flush:resolved',
          (error: unknown) => `flush:${error === thrown ? failCase.error : (error as DOMException).name}`,
        )
        const [flushResult] = await Promise.all([flush, uncaught])
        log.push(flushResult)
      } finally {
        process.setUncaughtExceptionCaptureCallback(null)
        Object.defineProperty(globalThis, 'DOMException', descriptor)
      }
      t.deepEqual(
        log,
        ['output', 'output', 'uncaught:replacement-threw', `flush:${failCase.error}`],
        `${replacement.name}: ${failCase.name}`,
      )
    }
  }
})

// Node runs at most 999 calls of one ThreadsafeFunction before it moves on to the
// next, so an error that takes another way to JS than the outputs would overtake
// them. Chrome: all outputs, then the error.
test('outputs queued behind more than 999 others still reach JS before the error callback', async (t) => {
  const good = 1100
  for (const failCase of await failAfterOutputCases(good, 64)) {
    const log: string[] = []
    const codec = failCase.run((entry) => log.push(entry), good)
    await sendQueued()
    // Keep the JS thread busy until the worker is done: every output and the
    // error are queued before any callback runs.
    blockUntilQueueEmpty(codec)
    blockJsThread(200)
    await waitFor(() => log.some((entry) => entry.startsWith('error:')), `${failCase.name} error callback`)
    await delay(100)
    const errorAt = log.findIndex((entry) => entry.startsWith('error:'))
    t.deepEqual(
      { before: errorAt, error: log[errorAt], after: log.length - errorAt - 1 },
      { before: good, error: `error:${failCase.error}`, after: 0 },
      failCase.name,
    )
    t.is(codec.state, 'closed', failCase.name)
  }
})

test('microtask checkpoints let reset() cancel old work, with or without a pending flush', async (t) => {
  const good = 2100
  const failCases = await failAfterOutputCases(good, 64)
  const schedules: Array<[string, (callback: () => void) => void]> = [
    ['queueMicrotask', (callback) => queueMicrotask(callback)],
    ['Promise continuation', (callback) => void Promise.resolve().then(callback)],
  ]
  for (const flushFirst of [false, true]) {
    for (const [scheduleName, schedule] of schedules) {
      for (const failCase of failCases) {
        const label = `${flushFirst ? 'pending flush' : 'no pending flush'}: ${scheduleName}: ${failCase.name}`
        const errors: string[] = []
        let codec: TeardownCodec | undefined
        let oldOutputs = 0
        let lateOldOutputs = 0
        let newOutputs = 0
        let restarted = false
        let resetError: unknown
        let flushResult: string | undefined
        let oldFlushResult: string | undefined
        codec = failCase.run(
          (entry) => {
            if (entry !== 'output') errors.push(entry)
          },
          good,
          (timestamp) => {
            if (timestamp >= RESTART_TIMESTAMP) {
              newOutputs += 1
            } else if (restarted) {
              lateOldOutputs += 1
            } else {
              oldOutputs += 1
              if (oldOutputs === 1000) {
                schedule(() => {
                  try {
                    codec!.reset()
                    restarted = true
                    failCase.restart(codec!)
                    void codec!.flush().then(
                      () => {
                        flushResult = 'ok'
                      },
                      (error: unknown) => {
                        flushResult = (error as DOMException).name
                      },
                    )
                  } catch (error) {
                    resetError = error
                  }
                })
              }
            }
          },
        )
        if (flushFirst) {
          void codec.flush().then(
            () => {
              oldFlushResult = 'ok'
            },
            (error: unknown) => {
              oldFlushResult = (error as DOMException).name
            },
          )
        }
        await sendQueued()
        blockUntilQueueEmpty(codec)
        blockJsThread(200)
        await waitFor(() => resetError !== undefined || flushResult !== undefined, `${label}: reset or flush`)
        await delay(100)

        t.deepEqual(
          {
            resetError:
              resetError === undefined ? undefined : `${(resetError as Error).name}: ${(resetError as Error).message}`,
            oldOutputs,
            lateOldOutputs,
            newOutputDelivered: newOutputs > 0,
            errors,
            oldFlushResult,
            flushResult,
            state: codec.state,
          },
          {
            resetError: undefined,
            oldOutputs: 1000,
            lateOldOutputs: 0,
            newOutputDelivered: true,
            errors: [],
            oldFlushResult: flushFirst ? 'AbortError' : undefined,
            flushResult: 'ok',
            state: 'configured',
          },
          label,
        )
        if (codec.state !== 'closed') codec.close()
      }
    }
  }
})

test('a failed-state flush from an output rejects after the outputs and error', async (t) => {
  const good = 2100
  for (const failCase of await failAfterOutputCases(good, 64)) {
    const events: string[] = []
    let outputs = 0
    let flushResult: string | undefined
    const codec = failCase.run((entry) => {
      events.push(entry)
      if (entry === 'output') {
        outputs += 1
        if (outputs === 1000) {
          void codec.flush().then(
            () => {
              flushResult = 'ok'
              events.push('flush:ok')
            },
            (error: unknown) => {
              flushResult = (error as DOMException).name
              events.push(`flush:${flushResult}`)
            },
          )
        }
      }
    }, good)
    codec.ondequeue = () => events.push('dequeue')
    await sendQueued()
    blockUntilQueueEmpty(codec)
    blockJsThread(200)
    await waitFor(
      () => flushResult !== undefined && events.some((entry) => entry.startsWith('error:')),
      `${failCase.name}: error and flush`,
    )
    await delay(100)

    const errorAt = events.findIndex((entry) => entry.startsWith('error:'))
    const flushAt = events.findIndex((entry) => entry.startsWith('flush:'))
    t.deepEqual(
      {
        outputs,
        outputsBeforeError: events.slice(0, errorAt).filter((entry) => entry === 'output').length,
        outputsAfterError: events.slice(errorAt + 1).filter((entry) => entry === 'output').length,
        error: events[errorAt],
        flushResult,
        flushAfterError: flushAt > errorAt,
        dequeueAfterError: events.some((entry, index) => index > errorAt && entry === 'dequeue'),
        state: codec.state,
      },
      {
        outputs: good,
        outputsBeforeError: good,
        outputsAfterError: 0,
        error: `error:${failCase.error}`,
        flushResult: failCase.error,
        flushAfterError: true,
        // For the command that failed. As in Chrome a configure() is not in the queue.
        dequeueAfterError: failCase.error !== 'NotSupportedError',
        state: 'closed',
      },
      failCase.name,
    )
  }
})

test('a raw fallback batch cannot trap an error continuation', (t) => {
  const script = `
    process.isBun = true;
    const fs = require('node:fs');
    const { ImageDecoder, VideoEncoder, VideoFrame, createVideoFrameFromRGBA16Float } = require('./index.js');
    let imageDecoder;
    let outputs = 0;
    const encoder = new VideoEncoder({
      output() {
        outputs += 1;
        if (outputs === 1) {
          imageDecoder = new ImageDecoder({ data: new ReadableStream({ start() {} }), type: 'image/jpeg' });
          fs.writeSync(1, 'RAW_SCHEDULED\\n');
        }
        if (outputs === 1000 || outputs === 2100) fs.writeSync(1, 'OUTPUT:' + outputs + '\\n');
      },
      error(error) {
        fs.writeSync(1, 'ERROR:' + error.name + '\\n');
        setTimeout(() => {
          imageDecoder.close();
          fs.writeSync(1, 'DONE\\n');
          process.exit(0);
        }, 100);
      },
    });
    encoder.configure({ codec: 'vp8', width: 16, height: 16, hardwareAcceleration: 'prefer-software' });
    for (let i = 0; i < 2100; i++) {
      const frame = new VideoFrame(new Uint8Array(16 * 16 * 3 / 2).fill(i & 255), {
        format: 'I420', codedWidth: 16, codedHeight: 16, timestamp: i * 33333,
      });
      encoder.encode(frame, { keyFrame: true });
      frame.close();
    }
    const opaque = createVideoFrameFromRGBA16Float(new Uint16Array(16 * 16 * 4), {
      codedWidth: 16, codedHeight: 16, timestamp: 2100 * 33333,
    });
    encoder.encode(opaque);
    opaque.close();
    Promise.resolve().then(() => Promise.resolve()).then(() => {
      const deadline = Date.now() + 20000;
      while (encoder.encodeQueueSize > 0 && Date.now() < deadline) {
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1);
      }
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 200);
    });
  `
  const output = execFileSync(process.execPath, ['-e', script], {
    cwd: process.cwd(),
    env: childEnv(),
    timeout: 120_000,
    encoding: 'utf8',
  })
  t.deepEqual(output.trim().split('\n'), [
    'RAW_SCHEDULED',
    'OUTPUT:1000',
    'OUTPUT:2100',
    'ERROR:OperationError',
    'DONE',
  ])
})

test('close() in an output callback that runs before the error callback drops the error', async (t) => {
  for (const failCase of await failAfterOutputCases()) {
    const log: string[] = []
    let codec: TeardownCodec | undefined
    let closed = false
    codec = failCase.run((entry) => {
      log.push(entry)
      if (entry === 'output' && !closed) {
        closed = true
        codec!.close()
      }
    }, 2)
    // The first output callback closes the codec: the second output and the
    // error are dropped, and the flush is aborted.
    const flush = await codec.flush().then(
      () => 'ok',
      (error: unknown) => (error as DOMException).name,
    )
    await delay(100)
    t.deepEqual(log, ['output'], failCase.name)
    t.is(flush, 'AbortError', failCase.name)
    t.is(codec.state, 'closed', failCase.name)
  }
})

// ============================================================================
// flush() after the error callback ran: InvalidStateError
// ============================================================================

const badConfigCases: Array<[string, (record: Record) => TeardownCodec]> = [
  [
    'VideoEncoder',
    (record) => {
      const codec = new VideoEncoder({ output: () => record('output'), error: (e) => record('error:' + e.name) })
      codec.configure({ codec: 'bogus', width: 64, height: 64 })
      return codec
    },
  ],
  [
    'VideoDecoder',
    (record) => {
      const codec = new VideoDecoder({ output: (f) => f.close(), error: (e) => record('error:' + e.name) })
      codec.configure({ codec: 'bogus' })
      return codec
    },
  ],
  [
    'AudioEncoder',
    (record) => {
      const codec = new AudioEncoder({ output: () => record('output'), error: (e) => record('error:' + e.name) })
      codec.configure({ codec: 'bogus', sampleRate: 48_000, numberOfChannels: 2 })
      return codec
    },
  ],
  [
    'AudioDecoder',
    (record) => {
      const codec = new AudioDecoder({ output: (d) => d.close(), error: (e) => record('error:' + e.name) })
      codec.configure({ codec: 'bogus', sampleRate: 48_000, numberOfChannels: 2 })
      return codec
    },
  ],
]

test('flush() after the error callback ran rejects with InvalidStateError', async (t) => {
  const cases: Array<[string, (record: Record) => TeardownCodec]> = [
    ...badConfigCases,
    ...workerErrorCases.map(([name, make]): [string, (record: Record) => TeardownCodec] => [name, make]),
  ]
  for (const [name, make] of cases) {
    const log: string[] = []
    const codec = make((entry) => log.push(entry))
    await waitFor(() => log.some((entry) => entry.startsWith('error:')), `${name} error callback`)

    const error = await t.throwsAsync(codec.flush(), undefined, name)
    t.true(error instanceof DOMException, `${name}: DOMException`)
    t.is((error as DOMException).name, 'InvalidStateError', name)
    t.throws(() => codec.close(), { name: 'InvalidStateError' }, `${name}: close() after the error callback`)
  }
})

test('decoders reject a flush issued before the error callback with that error', async (t) => {
  for (const [name, make] of badConfigCases.filter(([name]) => name.endsWith('Decoder'))) {
    const log: string[] = []
    const codec = make((entry) => log.push(entry))
    await codec.flush().catch((error: unknown) => log.push(`flush:${(error as DOMException).name}`))
    t.deepEqual(log, ['error:NotSupportedError', 'flush:NotSupportedError'], name)
  }
})

// ============================================================================
// An unsupported config: reset() and close() drop the error
// ============================================================================

interface UnsupportedConfigCase {
  name: string
  // Creates an unconfigured codec. The error callback records the codec state it sees.
  make(record: Record): TeardownCodec
  configureBogus(codec: TeardownCodec): void
  configureGood(codec: TeardownCodec): void
  // Queues work after configureGood(). Returns how many outputs it gives.
  queue(codec: TeardownCodec): number
}

const unsupportedConfigCases: UnsupportedConfigCase[] = [
  {
    name: 'VideoEncoder',
    make: (record) => {
      const codec: VideoEncoder = new VideoEncoder({
        output: () => record('output'),
        error: (e) => record(`error:${e.name}:${codec.state}`),
      })
      return codec
    },
    configureBogus: (codec) => (codec as VideoEncoder).configure({ codec: 'bogus', width: 64, height: 48 }),
    configureGood: (codec) =>
      (codec as VideoEncoder).configure({
        codec: 'vp8',
        width: 64,
        height: 48,
        hardwareAcceleration: 'prefer-software',
      }),
    queue: (codec) => {
      for (let i = 0; i < 3; i++) {
        const frame = i420Frame(64, 48, i)
        ;(codec as VideoEncoder).encode(frame, { keyFrame: true })
        frame.close()
      }
      return 3
    },
  },
  {
    name: 'VideoDecoder',
    make: (record) => {
      const codec: VideoDecoder = new VideoDecoder({
        output: (frame) => {
          record('output')
          frame.close()
        },
        error: (e) => record(`error:${e.name}:${codec.state}`),
      })
      return codec
    },
    configureBogus: (codec) => (codec as VideoDecoder).configure({ codec: 'bogus' }),
    configureGood: (codec) => (codec as VideoDecoder).configure({ codec: 'vp8' }),
    queue: () => 0,
  },
  {
    name: 'AudioEncoder',
    make: (record) => {
      const codec: AudioEncoder = new AudioEncoder({
        output: () => record('output'),
        error: (e) => record(`error:${e.name}:${codec.state}`),
      })
      return codec
    },
    configureBogus: (codec) =>
      (codec as AudioEncoder).configure({ codec: 'bogus', sampleRate: 48_000, numberOfChannels: 2 }),
    configureGood: (codec) =>
      (codec as AudioEncoder).configure({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 2 }),
    queue: (codec) => {
      for (let i = 0; i < 3; i++) {
        const data = audioData(i)
        ;(codec as AudioEncoder).encode(data)
        data.close()
      }
      return 4 // flush() encodes what the encoder's delay held back
    },
  },
  {
    name: 'AudioDecoder',
    make: (record) => {
      const codec: AudioDecoder = new AudioDecoder({
        output: (data) => {
          record('output')
          data.close()
        },
        error: (e) => record(`error:${e.name}:${codec.state}`),
      })
      return codec
    },
    configureBogus: (codec) =>
      (codec as AudioDecoder).configure({ codec: 'bogus', sampleRate: 48_000, numberOfChannels: 2 }),
    configureGood: (codec) =>
      (codec as AudioDecoder).configure({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 2 }),
    queue: () => 0,
  },
]

// WPT: "reset() cancels queued configure() error and allows subsequent configuration"
test('reset() drops the NotSupportedError from configure()', async (t) => {
  for (const config of unsupportedConfigCases) {
    const log: string[] = []
    const codec = config.make((entry) => log.push(entry))
    config.configureBogus(codec)
    t.is(codec.state, 'configured', `${config.name}: state after configure()`)
    codec.reset()
    t.is(codec.state, 'unconfigured', `${config.name}: state after reset()`)

    // Let an error that is already on its way arrive.
    await delay(50)
    config.configureGood(codec)
    const queued = config.queue(codec)
    await codec.flush()
    await delay(50)
    t.deepEqual(
      log,
      Array.from({ length: queued }, () => 'output'),
      config.name,
    )
    t.is(codec.state, 'configured', config.name)
    codec.close()
  }
})

test('close() drops the NotSupportedError from configure(), also after reset()', async (t) => {
  for (const config of unsupportedConfigCases) {
    for (const resetFirst of [false, true]) {
      const log: string[] = []
      const codec = config.make((entry) => log.push(entry))
      config.configureBogus(codec)
      if (resetFirst) codec.reset()
      codec.close()
      await delay(200)
      t.deepEqual(log, [], `${config.name}${resetFirst ? ' after reset()' : ''}`)
      t.is(codec.state, 'closed', config.name)
    }
  }
})

test.serial('close() drops the configure() NotSupportedError without reading the global DOMException', async (t) => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'DOMException')!
  for (const config of unsupportedConfigCases) {
    const log: string[] = []
    const codec = config.make((entry) => log.push(entry))
    config.configureBogus(codec)
    codec.close()
    Object.defineProperty(globalThis, 'DOMException', {
      configurable: true,
      get: () => {
        log.push('DOMException read')
        return descriptor.value
      },
    })
    try {
      await delay(200)
    } finally {
      Object.defineProperty(globalThis, 'DOMException', descriptor)
    }
    t.deepEqual(log, [], config.name)
  }
})

// The same as "a pending flush still settles when page code replaced DOMException in
// the error callback", for a flush that is aborted by reset() or close(), or that fails
// with the NotSupportedError of a configure() before it. (Chrome aborts with a native
// AbortError.)
const abortTriggers = ['reset()', 'close()', 'unsupported configure()'] as const

// Serial: the global stays replaced across an await.
test.serial('an aborted flush still settles when page code replaced DOMException', async (t) => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'DOMException')!
  for (const trigger of abortTriggers) {
    for (const replacement of domExceptionReplacements) {
      for (const config of unsupportedConfigCases) {
        const log: string[] = []
        let expected: unknown = Symbol('not replaced')
        // Cleared before the global is restored, so an error callback that comes
        // later cannot replace it again.
        let armed = trigger === 'unsupported configure()'
        let queued = 0
        try {
          const codec = config.make((entry) => {
            log.push(entry)
            if (armed && entry.startsWith('error:')) {
              expected = replacement.install()
            }
          })
          config.configureGood(codec)
          queued = config.queue(codec)
          if (trigger === 'unsupported configure()') config.configureBogus(codec)
          const flush = codec.flush().then(
            () => 'flush:resolved',
            (error: unknown) => rejection(error, expected, descriptor.value),
          )
          if (trigger === 'reset()') {
            expected = replacement.install()
            codec.reset()
          } else if (trigger === 'close()') {
            expected = replacement.install()
            codec.close()
          }
          // Awaited with no timer, for the reason given in that test.
          log.push(await flush)
        } finally {
          armed = false
          Object.defineProperty(globalThis, 'DOMException', descriptor)
        }
        t.deepEqual(
          log,
          trigger === 'unsupported configure()'
            ? [
                ...Array.from({ length: queued }, () => 'output'),
                'error:NotSupportedError:closed',
                'flush:NotSupportedError',
              ]
            : ['flush:rejected with that value'],
          `${trigger}: ${replacement.name}: ${config.name}`,
        )
      }
    }
  }
})

// FLAC needs a description. The error does not depend on the decoder's state.
test('AudioDecoder: NotSupportedError for FLAC without a description, also when reconfiguring', async (t) => {
  for (const configuredFirst of [false, true]) {
    for (const reset of [false, true]) {
      const name = `${configuredFirst ? 'after opus' : 'first configure'}${reset ? ', reset()' : ''}`
      const log: string[] = []
      const decoder: AudioDecoder = new AudioDecoder({
        output: (data) => data.close(),
        error: (e) => log.push(`error:${e.name}:${decoder.state}`),
      })
      if (configuredFirst) decoder.configure({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 2 })
      decoder.configure({ codec: 'flac', sampleRate: 48_000, numberOfChannels: 2 })
      t.is(decoder.state, 'configured', `${name}: state after configure()`)
      if (reset) {
        decoder.reset()
        await delay(200)
        t.deepEqual(log, [], name)
        t.is(decoder.state, 'unconfigured', name)
        decoder.close()
      } else {
        await waitFor(() => log.length > 0, `${name}: error callback`)
        await delay(50)
        t.deepEqual(log, ['error:NotSupportedError:closed'], name)
        t.is(decoder.state, 'closed', name)
      }
    }
  }
})

// ============================================================================
// Memory a closed encoder keeps
// ============================================================================

// The child's stdout carries the test result, so it must not inherit WEBCODECS_LOG
// (CI sets it, and the log output goes to stdout).
function childEnv(): NodeJS.ProcessEnv {
  const env = { ...process.env }
  delete env.WEBCODECS_LOG
  return env
}

// The peak RSS stays flat only when the allocator reuses, or hands back to the OS, the
// blocks that the closed encoders freed. libmalloc does for blocks this large (with its
// medium zone off under Rosetta, see below); other allocators are not checked, so the
// check runs on macOS only.
const rssTest = process.platform === 'darwin' ? test : test.skip

rssTest('VideoEncoder: an encoder an error closed frees its codec while it is still referenced', (t) => {
  // Each encoder fills an x264 1080p context, then a failing configure() closes it.
  // The encoders stay referenced, so whatever they still hold adds up in the peak RSS.
  const script = `
    const fs = require('node:fs');
    const { VideoEncoder, VideoFrame } = require('./index.js');
    const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
    // the peak RSS so far, in MB (maxRSS is in KB)
    const peak = () => process.resourceUsage().maxRSS / 1024;
    const settle = async () => { for (let i = 0; i < 5; i++) { global.gc(); await sleep(50); } };
    (async () => {
      const kept = [];
      const peaks = [];
      for (let k = 0; k < 3; k++) {
        const errors = [];
        const encoder = new VideoEncoder({ output: () => {}, error: (e) => errors.push(e.name) });
        kept.push(encoder);
        encoder.configure({ codec: 'avc1.640028', width: 1920, height: 1080, hardwareAcceleration: 'prefer-software' });
        for (let i = 0; i < 2; i++) {
          const frame = new VideoFrame(new Uint8Array(1920 * 1080 * 3 / 2).fill(90 + i), {
            format: 'I420', codedWidth: 1920, codedHeight: 1080, timestamp: i * 33333,
          });
          encoder.encode(frame);
          frame.close();
        }
        while (encoder.encodeQueueSize > 0) await sleep(10);
        encoder.configure({ codec: 'bogus', width: 1920, height: 1080 });
        while (errors.length === 0) await sleep(10);
        await settle();
        peaks.push(peak());
      }
      fs.writeSync(1, JSON.stringify({ peaks, states: kept.map((e) => e.state) }));
      process.exit(0);
    })();
  `
  const result = JSON.parse(
    execFileSync(process.execPath, ['--expose-gc', '-e', script], {
      cwd: process.cwd(),
      // x64 Node under Rosetta (as in CI) puts blocks of 32 KB to 8 MB in libmalloc's
      // medium zone. It keeps the ones the encoders free resident and does not reuse
      // them all, so RSS grew 12 to 28 MB per encoder with nothing leaked. With that
      // zone off they are freed as in arm64 Node, which has none.
      env: { ...childEnv(), MallocMediumZone: '0' },
      timeout: 120_000,
      encoding: 'utf8',
    }),
  ) as { peaks: number[]; states: string[] }
  t.deepEqual(result.states, ['closed', 'closed', 'closed'])
  // A 1080p x264 context is about 40 MB: one that a closed encoder keeps raises the peak by
  // that much for each next encoder, while a released one is reused or faulted in again. An
  // RSS sample would also depend on when the OS takes freed pages back: under load it took
  // them back early for the first encoder only, and RSS seemed to grow 22 MB per encoder.
  const growth = (result.peaks[2] - result.peaks[0]) / 2
  t.true(growth < 20, `peak RSS grows ${growth.toFixed(1)} MB per closed encoder (peaks ${result.peaks.join(', ')})`)
})

test('a worker_thread that ends in the middle of blocking work leaves no panics in the log', (t) => {
  const script = `
    const { Worker } = require('node:worker_threads')
    const work = {
      support: () => webcodecs.VideoDecoder.isConfigSupported({ codec: 'vp8', codedWidth: 64, codedHeight: 64 }),
      demux: () => {
        const demuxer = new webcodecs.MkvDemuxer({ videoOutput: async () => {}, error() {} })
        return demuxer.loadBuffer(file()).then(() => demuxer.demuxAsync())
      },
      next: () => {
        const demuxer = new webcodecs.MkvDemuxer({ error() {} })
        return demuxer.loadBuffer(file()).then(() => demuxer[Symbol.asyncIterator]().next())
      },
    }
    const file = () => {
      const muxer = new webcodecs.MkvMuxer()
      muxer.addVideoTrack({ codec: 'vp8', width: 16, height: 16 })
      for (let i = 0; i < 100; i++) {
        muxer.addVideoChunk(new webcodecs.EncodedVideoChunk({ type: 'key', timestamp: i * 1000, data: new Uint8Array(9) }))
      }
      return muxer.finalize()
    }
    const loop = async (start) => { for (;;) await start() }
    ;(async () => {
      for (const start of Object.values(work)) {
        for (let i = 0; i < 25; i++) {
          // Only the worker loads the package, so its runtime ends with the worker.
          const source = \`
            const webcodecs = require(\${JSON.stringify(require.resolve('./index.js'))})
            const file = \${file}
            for (let i = 0; i < 20; i++) void (\${loop})(\${start})
            require('node:worker_threads').parentPort.postMessage('ready')
          \`
          const worker = new Worker(source, { eval: true })
          const exited = new Promise((resolve) => worker.once('exit', resolve))
          await new Promise((resolve) => worker.once('message', resolve))
          await new Promise((resolve) => setTimeout(resolve, i % 5))
          void worker.terminate()
          await exited
        }
      }
      console.log('done')
    })()
  `
  const { stdout, stderr } = spawnSync(process.execPath, ['-e', script], { encoding: 'utf8', timeout: 120_000 })
  t.is(stdout, 'done\n')
  t.is(stderr, '')
})
