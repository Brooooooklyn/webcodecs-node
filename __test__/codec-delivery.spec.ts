/**
 * How outputs, errors and flush() results get from a codec's worker thread to JS: in one order, as
 * they are made, and never far ahead of the output callback.
 */

import { execFile } from 'node:child_process'
import { join } from 'node:path'
import { promisify } from 'node:util'

import test from 'ava'

import {
  AudioData,
  AudioDecoder,
  AudioEncoder,
  EncodedAudioChunk,
  EncodedVideoChunk,
  Mp4Demuxer,
  VideoDecoder,
  VideoEncoder,
} from '../index.js'
import { blockUntilQueueEmpty, generateSolidColorI420Frame, TestColors, waitFor } from './helpers/index.js'
import { chunkData } from './helpers/video-chunks.js'

const BUNNY = join(import.meta.dirname, 'fixtures', 'small_buck_bunny.mp4')
const WIDTH = 1920
const HEIGHT = 1080
const FRAMES = 60
/** 32 MiB of frames of 3 MB each, the one in work, and what the decoder's own threads hold */
const MAX_AHEAD = 24

const sleeper = new Int32Array(new SharedArrayBuffer(4))
const block = (ms: number) => Atomics.wait(sleeper, 0, 0, ms)

async function keyFrame(): Promise<Uint8Array> {
  const chunks: Uint8Array[] = []
  const encoder = new VideoEncoder({
    output: (chunk) => chunks.push(chunkData(chunk)),
    error: (error) => {
      throw error
    },
  })
  encoder.configure({ codec: 'vp8', width: WIDTH, height: HEIGHT })
  const frame = generateSolidColorI420Frame(WIDTH, HEIGHT, TestColors.red, 0)
  encoder.encode(frame)
  frame.close()
  await encoder.flush()
  encoder.close()
  return chunks[0]
}

/** A decoder with `FRAMES` 1080p frames to decode */
function busyDecoder(data: Uint8Array, output: () => void): VideoDecoder {
  const decoder = new VideoDecoder({
    output: (frame) => {
      output()
      frame.close()
    },
    error: (error) => {
      throw error
    },
  })
  decoder.configure({ codec: 'vp8' })
  for (let i = 0; i < FRAMES; i++) decoder.decode(new EncodedVideoChunk({ type: 'key', timestamp: i, data }))
  return decoder
}

/** Block the JS thread until the decoder has made all outputs that it makes without JS. */
function blockUntilAhead(decoder: VideoDecoder) {
  while (FRAMES - decoder.decodeQueueSize < 8) block(1)
  block(100)
}

for (const flushing of [false, true]) {
  test(`a decoder stays a few frames ahead of the output callback ${flushing ? 'during' : 'before'} a flush`, async (t) => {
    let outputs = 0
    let ahead = 0
    let flushed = false
    const decoder = busyDecoder(await keyFrame(), () => {
      if (outputs === 0) blockUntilAhead(decoder)
      ahead = Math.max(ahead, FRAMES - decoder.decodeQueueSize - outputs)
      t.false(flushed)
      outputs += 1
    })
    // Without a flush some frames can stay in the decoder.
    if (!flushing) await waitFor(() => decoder.decodeQueueSize === 0, 'the last frame')
    await decoder.flush()
    flushed = true
    t.is(outputs, FRAMES)
    t.true(ahead <= MAX_AHEAD, `${ahead} frames ahead`)
    decoder.close()
  })
}

test('close() and reset() wake a decoder that waits for the output callback', async (t) => {
  const data = await keyFrame()
  for (const method of ['reset', 'close'] as const) {
    let outputs = 0
    const decoder = busyDecoder(data, () => outputs++)
    const flushed = decoder.flush()
    // The decoder gets its work from a microtask.
    await Promise.resolve()
    blockUntilAhead(decoder)
    // close() waits for the worker thread, so it hangs if that does not wake.
    decoder[method]()
    await t.throwsAsync(flushed, { name: 'AbortError' })
    t.is(outputs, 0, method)
    t.is(decoder.decodeQueueSize, 0, method)
    if (method === 'reset') decoder.close()
  }
})

const execFileAsync = promisify(execFile)

async function runNode(script: string): Promise<string> {
  // CI sets WEBCODECS_LOG. The child runs without it: execFile() ends a child whose log is above 1 MiB.
  const env = { ...process.env }
  delete env.WEBCODECS_LOG
  const { stdout } = await execFileAsync(process.execPath, ['-e', script], { env, timeout: 120_000 })
  return stdout.trim()
}

test('an env that ends wakes a decoder that waits for the output callback', async (t) => {
  // In a Worker that is terminated, and in the main thread that exits
  const stdout = await runNode(`
    const { Worker } = require('node:worker_threads')
    const addon = require.resolve('./index.js')
    const start = async (addon, FRAMES, ready) => {
      const { VideoDecoder, VideoEncoder, VideoFrame, EncodedVideoChunk } = require(addon)
      const chunks = []
      const encoder = new VideoEncoder({ output: (chunk) => chunks.push(chunk), error: console.error })
      const [width, height] = [1920, 1080]
      encoder.configure({ codec: 'vp8', width, height })
      const pixels = new Uint8Array((width * height * 3) / 2)
      const frame = new VideoFrame(pixels, { format: 'I420', codedWidth: width, codedHeight: height, timestamp: 0 })
      encoder.encode(frame)
      await encoder.flush()
      const data = new Uint8Array(chunks[0].byteLength)
      chunks[0].copyTo(data)
      const decoder = new VideoDecoder({ output: (frame) => frame.close(), error: console.error })
      decoder.configure({ codec: 'vp8' })
      for (let i = 0; i < FRAMES; i++) decoder.decode(new EncodedVideoChunk({ type: 'key', timestamp: i, data }))
      decoder.flush().catch(() => {})
      await null
      const sleeper = new Int32Array(new SharedArrayBuffer(4))
      while (FRAMES - decoder.decodeQueueSize < 8) Atomics.wait(sleeper, 0, 0, 1)
      Atomics.wait(sleeper, 0, 0, 100)
      ready()
    }
    const source = \`(\${start})(\${JSON.stringify(addon)}, ${FRAMES}, () => {
      require('node:worker_threads').parentPort.postMessage('ready')
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0)
    })\`
    const worker = new Worker(source, { eval: true })
    worker.once('message', async () => {
      const code = await worker.terminate()
      start(addon, ${FRAMES}, () => {
        console.log('worker ' + code)
        process.exit()
      })
    })
  `)
  t.is(stdout, 'worker 1')
})

const OPUS = { codec: 'opus', sampleRate: 48_000, numberOfChannels: 1 }

function silence(): AudioData {
  return new AudioData({
    format: 'f32',
    sampleRate: 48_000,
    numberOfFrames: 960,
    numberOfChannels: 1,
    timestamp: 0,
    data: new Float32Array(960),
  })
}

test('flush() calls resolve in the order they were made, after the outputs before them', async (t) => {
  for (let round = 0; round < 100; round++) {
    const log: string[] = []
    const encoder = new AudioEncoder({ output: () => log.push('output'), error: (error) => log.push(error.name) })
    encoder.configure(OPUS)
    const flushes: Promise<unknown>[] = []
    for (let i = 0; i < 4; i++) {
      const data = silence()
      if (i < 2) encoder.encode(data)
      data.close()
      flushes.push(encoder.flush().then(() => log.push(`flush ${i}`)))
    }
    await Promise.all(flushes)
    encoder.close()
    const order = log.filter((entry) => entry !== 'output')
    t.deepEqual(order, ['flush 0', 'flush 1', 'flush 2', 'flush 3'], `round ${round}`)
    t.is(log[0], 'output', `round ${round}`)
    t.true(log.lastIndexOf('output') < log.indexOf('flush 1'), `round ${round}: ${log.join()}`)
  }
})

/** Fails when it decodes: an Opus code 3 packet that declares zero frames */
const badOpus = () => new EncodedAudioChunk({ type: 'key', timestamp: 0, data: new Uint8Array([0x03, 0x00]) })

test('an error rejects the pending flushes with the exception that the error callback gets', async (t) => {
  const log: unknown[] = []
  const decoder = new AudioDecoder({
    output: () => log.push('output'),
    error: (error) => {
      log.push(error)
      // In Chrome the promise reactions run before this.
      queueMicrotask(() => log.push('microtask'))
    },
  })
  decoder.configure(OPUS)
  decoder.decode(badOpus())
  const flushes = [decoder.flush(), decoder.flush()].map((flush) => flush.catch((error: unknown) => log.push(error)))
  await Promise.all(flushes)
  await new Promise((resolve) => setImmediate(resolve))
  const [error] = log
  t.true(error instanceof DOMException)
  t.is(log.length, 4)
  t.true(log[1] === error && log[2] === error)
  t.is(log[3], 'microtask')
  t.is(decoder.state, 'closed')
})

test('flush() on a codec that is not configured rejects at once', async (t) => {
  const log: string[] = []
  const decoder = new AudioDecoder({ output: () => {}, error: () => {} })
  const rejected = decoder.flush().catch((error: DOMException) => log.push(error.name))
  queueMicrotask(() => log.push('microtask'))
  await rejected
  await Promise.resolve()
  t.deepEqual(log, ['InvalidStateError', 'microtask'])
  decoder.close()
})

test('the queue empties while the JS thread is blocked when the outputs are small', async (t) => {
  let outputs = 0
  const encoder = new AudioEncoder({ output: () => outputs++, error: (error) => t.fail(error.message) })
  encoder.configure(OPUS)
  for (let i = 0; i < 2000; i++) {
    const data = silence()
    encoder.encode(data)
    data.close()
  }
  const flushed = encoder.flush()
  await Promise.resolve()
  blockUntilQueueEmpty(encoder)
  t.is(outputs, 0)
  await flushed
  t.true(outputs >= 2000)
  encoder.close()
})

test('timers and I/O go on while outputs keep coming', async (t) => {
  const stdout = await runNode(`
    const lib = require('./index.js')
    const block = (ms) => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms)
    async function ticksDuring(work) {
      let ticks = 0
      const timer = setInterval(() => ticks++, 5)
      await work()
      clearInterval(timer)
      return ticks
    }
    async function main() {
      const data = new Uint8Array(960)
      const muxer = new lib.MkvMuxer()
      muxer.addVideoTrack({ codec: 'vp8', width: 16, height: 16 })
      for (let i = 0; i < 40; i++) {
        muxer.addVideoChunk(new lib.EncodedVideoChunk({ type: 'key', timestamp: i * 1000, data: data.subarray(0, 10) }))
      }
      const demuxer = new lib.MkvDemuxer({ videoOutput: () => block(20), error: console.error })
      await demuxer.loadBuffer(muxer.finalize())
      const decoder = new lib.AudioDecoder({ output: () => block(20), error: console.error })
      decoder.configure({ codec: 'pcm-s16', sampleRate: 48000, numberOfChannels: 1 })
      for (let i = 0; i < 40; i++) decoder.decode(new lib.EncodedAudioChunk({ type: 'key', timestamp: i, data }))
      console.log(JSON.stringify([await ticksDuring(() => decoder.flush()), await ticksDuring(() => demuxer.demuxAsync())]))
    }
    main()
  `)
  // 40 outputs of 20 ms each. Node.js calls back up to 1000 times before it looks at timers.
  for (const ticks of JSON.parse(stdout) as number[]) t.true(ticks >= 15, stdout)
})

const linuxTest = process.platform === 'linux' ? test : test.skip

test('a codec with many outputs does not hold up other codecs and demuxers', async (t) => {
  const count = 5000
  let outputs = 0
  const data = new Uint8Array(960)
  const chunk = (timestamp: number) => new EncodedAudioChunk({ type: 'key', timestamp, data })
  const decoder = (output: () => void) => {
    const made = new AudioDecoder({
      output: (audio) => (audio.close(), output()),
      error: (error) => t.fail(error.message),
    })
    made.configure({ codec: 'pcm-s16', sampleRate: 48000, numberOfChannels: 1 })
    return made
  }
  const demuxer = new Mp4Demuxer({ videoOutput() {}, error: (error) => t.fail(error.message) })
  await demuxer.load(BUNNY)

  const busy = decoder(() => {
    outputs++
    block(0.2)
  })
  for (let i = 0; i < count; i++) busy.decode(chunk(i * 10_000))
  await Promise.resolve()
  // All of its outputs wait now.
  blockUntilQueueEmpty(busy)
  const other = decoder(() => {})
  other.decode(chunk(0))
  await other.flush()
  const afterFlush = outputs
  await demuxer.demuxAsync(100)
  const afterDemuxing = outputs
  await busy.flush()
  t.is(outputs, count)
  t.true(afterFlush < count / 2, `${afterFlush} outputs before the other codec was done`)
  t.true(afterDemuxing < count, 'the demuxer was done last')
  for (const codec of [busy, other, demuxer]) codec.close()
})

linuxTest('a codec that is reset again and again has two encoders at most', async (t) => {
  const stdout = await runNode(`
    const fs = require('node:fs')
    const { VideoEncoder, VideoFrame } = require('./index.js')
    const [width, height] = [1280, 720]
    const init = { format: 'I420', codedWidth: width, codedHeight: height, timestamp: 0 }
    const frame = new VideoFrame(new Uint8Array(width * height * 1.5).map((_, i) => i * 31), init)
    const threads = () => fs.readdirSync('/proc/self/task').length
    async function main() {
      let outputs = 0
      const encoder = new VideoEncoder({ output: () => outputs++, error: console.error })
      const config = { codec: 'avc1.640028', width, height, hardwareAcceleration: 'prefer-software' }
      const before = threads()
      encoder.configure(config)
      encoder.encode(frame)
      await encoder.flush()
      const ofOne = threads() - before
      let most = 0
      for (let i = 0; i < 50; i++) {
        encoder.reset()
        encoder.configure(config)
        encoder.encode(frame)
        await new Promise((resolve) => setTimeout(resolve, 3))
        most = Math.max(most, threads())
      }
      outputs = 0
      await encoder.flush()
      console.log(JSON.stringify({ ofOne, most: most - before, outputs }))
    }
    main()
  `)
  const { ofOne, most, outputs } = JSON.parse(stdout) as Record<string, number>
  t.is(outputs, 1)
  // On a busy machine, many workers wait or are just ending. Without a limit there are more than 90 threads.
  t.true(most < 5 * ofOne, `${most} threads, and ${ofOne} of one encoder`)
})

linuxTest('the worker thread of a codec ends after an error, while JS still holds the codec', async (t) => {
  const stdout = await runNode(`
    const fs = require('node:fs')
    const { AudioDecoder, EncodedAudioChunk } = require('./index.js')
    const threads = () => fs.readdirSync('/proc/self/task').filter((id) => {
      try {
        return fs.readFileSync('/proc/self/task/' + id + '/comm', 'utf8') === 'AudioDecoder\\n'
      } catch {
        return false // It just ended.
      }
    }).length
    ;(async () => {
      const decoders = Array.from({ length: 5 }, () => new AudioDecoder({ output: () => {}, error: () => {} }))
      const flushes = decoders.map((decoder) => {
        decoder.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 1 })
        return decoder.flush()
      })
      await Promise.all(flushes)
      const before = threads()
      const failures = decoders.map((decoder) => {
        decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: 0, data: new Uint8Array([3, 0]) }))
        return decoder.flush().catch((error) => error.name)
      })
      const errors = await Promise.all(failures)
      const deadline = Date.now() + 10_000
      while (threads() > 0 && Date.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 5))
      const states = decoders.map((decoder) => decoder.state)
      console.log(JSON.stringify([before, threads(), new Set(errors).size, new Set(states).size, states[0]]))
    })()
  `)
  t.deepEqual(JSON.parse(stdout), [5, 0, 1, 1, 'closed'])
})

test('replacing Promise.prototype.then with a no-op (before or after import) does not deadlock codec release', async (t) => {
  for (const mode of ['after-import', 'during-import-then-restored'] as const) {
    const setup =
      mode === 'after-import'
        ? `
          const { VideoEncoder, VideoFrame } = require('./index.js')
          const nativeThen = Promise.prototype.then
          Promise.prototype.then = () => {}
        `
        : `
          const nativeThen = Promise.prototype.then
          Promise.prototype.then = () => {}
          const { VideoEncoder, VideoFrame } = require('./index.js')
          Promise.prototype.then = nativeThen
        `
    const stdout = await runNode(`
      ${setup}
      let chunks = 0
      const timer = setTimeout(() => {
        console.error('timed out waiting for encoded output (${mode})')
        process.exit(1)
      }, 15000)
      const encoder = new VideoEncoder({
        output: (chunk) => {
          if (chunk.byteLength > 0) chunks++
        },
        error: (error) => {
          console.error(error)
          process.exit(1)
        },
      })
      encoder.configure({ codec: 'vp8', width: 64, height: 64, bitrate: 100000 })
      const frame = new VideoFrame(new Uint8Array(64 * 64 * 4), {
        format: 'RGBA',
        codedWidth: 64,
        codedHeight: 64,
        timestamp: 0,
      })
      encoder.encode(frame, { keyFrame: true })
      frame.close()
      nativeThen.call(
        encoder.flush(),
        () => {
          clearTimeout(timer)
          encoder.close()
          console.log(JSON.stringify({ chunks }))
        },
        (error) => {
          console.error(error)
          process.exit(1)
        },
      )
    `)
    const { chunks } = JSON.parse(stdout) as { chunks: number }
    t.true(chunks >= 1, `${mode}: expected at least 1 encoded chunk, got ${chunks}`)
  }
})
