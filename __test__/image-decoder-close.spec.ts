/**
 * What close() does to an ImageDecoder that still reads a ReadableStream. The expected values are
 * Chrome 155's.
 */

import { execFile } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'

import test from 'ava'

import { ImageDecoder } from '../index.js'

const fixtures = join(dirname(fileURLToPath(import.meta.url)), 'fixtures/wpt')
const files = (['png', 'gif', 'jpeg', 'webp', 'avif'] as const).map((name) => {
  const extension = name === 'jpeg' ? 'jpg' : name
  return { type: `image/${name}`, data: new Uint8Array(readFileSync(join(fixtures, `four-colors.${extension}`))) }
})

interface Source {
  chunks?: Uint8Array[]
  ends?: boolean
  onCancel?: (decoder: ImageDecoder) => void
}

/** A decoder of a stream, what its promises come to, and what its source's cancel() gets */
function open(type: string, { chunks = [], ends = false, onCancel }: Source) {
  const cancelled: unknown[] = []
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(chunk)
      if (ends) controller.close()
    },
    cancel(reason) {
      cancelled.push(reason)
      onCancel?.(decoder)
    },
  })
  const decoder: ImageDecoder = new ImageDecoder({ data: stream, type })
  const ready = outcome(decoder.tracks.ready)
  const completed = outcome(decoder.completed)
  const decoded = outcome(decoder.decode().then(({ image }) => image.close()))
  return { decoder, stream, cancelled, ready, completed, decoded }
}

const outcome = (promise: Promise<unknown>) =>
  promise.then(
    () => 'resolved',
    (error: Error) =>
      error instanceof DOMException ? `${error.name}: ${error.message}` : `not a DOMException: ${error}`,
  )

const ABORTED = 'AbortError: Aborted by failure.'
const turn = () => new Promise((resolve) => setImmediate(resolve))

test('close() cancels an open stream before it returns, and rejects what is pending', async (t) => {
  for (const { type } of files) {
    const { decoder, stream, cancelled, ready, completed, decoded } = open(type, {})
    await turn()
    decoder.close()
    t.deepEqual(cancelled, [undefined], type)
    t.is(await ready, ABORTED, type)
    t.is(await completed, ABORTED, type)
    t.is(await decoded, ABORTED, type)
    t.is(await outcome(decoder.completed), ABORTED, `${type}: completed, read after close()`)
    t.is(await outcome(decoder.tracks.ready), ABORTED, `${type}: ready, read after close()`)
    t.false(decoder.complete, type)
    t.true(stream.locked, type)
  }
})

test('close() rejects completed when the whole image is there and its stream is open', async (t) => {
  for (const { type, data } of files) {
    const { decoder, cancelled, ready, completed, decoded } = open(type, { chunks: [data] })
    t.is(await ready, 'resolved', type)
    t.is(await decoded, 'resolved', type)
    decoder.close()
    t.deepEqual(cancelled, [undefined], type)
    t.is(await completed, ABORTED, type)
    t.is(await outcome(decoder.tracks.ready), 'resolved', type)
    t.false(decoder.complete, type)
  }
})

test('close() before the end of a stream is read rejects what is pending', async (t) => {
  for (const { type, data } of files) {
    const { decoder, ready, completed, decoded } = open(type, { chunks: [data], ends: true })
    decoder.close()
    t.deepEqual([await ready, await completed, await decoded], [ABORTED, ABORTED, ABORTED], type)
    // The work that was going on does not complete the data any more.
    for (let i = 0; i < 20; i++) await turn()
    t.false(decoder.complete, type)
  }
})

test('close() after the end of a stream leaves completed resolved', async (t) => {
  for (const { type, data } of files) {
    const { decoder, cancelled, completed } = open(type, { chunks: [data], ends: true })
    t.is(await completed, 'resolved', type)
    decoder.close()
    t.is(await outcome(decoder.completed), 'resolved', type)
    t.true(decoder.complete, type)
    t.deepEqual(cancelled, [], type)
  }
})

test('completed rejects with a NotReadableError when the stream fails', async (t) => {
  const failure = new RangeError('stream broke')
  for (const { type, data } of files) {
    for (const [label, size, rest] of [
      ['a header', 12, 'InvalidStateError: Failed to retrieve track metadata.'],
      ['all bytes', data.length, 'resolved'],
    ] as const) {
      let fail!: () => void
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(data.subarray(0, size))
          fail = () => controller.error(failure)
        },
      })
      const decoder = new ImageDecoder({ data: stream, type })
      const ready = outcome(decoder.tracks.ready)
      // The error drops what the stream has not given yet
      await turn()
      fail()
      const error = (await t.throwsAsync(decoder.completed))!
      t.true(error instanceof DOMException, `${type}, ${label}`)
      t.is(`${error.name}: ${error.message}`, 'NotReadableError: stream broke', `${type}, ${label}`)
      t.is(error.cause, failure, `${type}, ${label}`)
      t.is(await ready, rest, `${type}, ${label}`)
      decoder.close()
    }
  }
})

test('a chunk that is not a Uint8Array fails the decoder and cancels its stream', async (t) => {
  for (const { type } of files) {
    const { cancelled, ready, completed } = open(type, { chunks: ['text' as unknown as Uint8Array] })
    t.is(await completed, 'DataError: The stream gave a chunk that is not a Uint8Array', type)
    t.is(await ready, 'InvalidStateError: Failed to retrieve track metadata.', type)
    t.is(cancelled.length, 1, type)
  }
})

test('a decoder that fails cancels its stream', async (t) => {
  for (const { type } of files.slice(0, 3)) {
    const { decoder, cancelled, ready, completed, decoded } = open(type, { chunks: [new Uint8Array(2000).fill(7)] })
    t.is(await ready, 'InvalidStateError: Failed to retrieve track metadata.', type)
    t.is(await decoded, 'EncodingError: Failed to decode frame at index 0', type)
    t.is(await completed, 'AbortError: Aborted by close.', type)
    await turn()
    t.deepEqual(cancelled, [undefined], type)
    t.true(decoder.closed, type)
    decoder.close()
    t.deepEqual(cancelled, [undefined], type)
  }
})

test("the source's cancel() can throw, and can call the decoder", async (t) => {
  for (const { type } of files) {
    const throwing = open(type, {
      onCancel: () => {
        throw new Error('no')
      },
    })
    throwing.decoder.close()
    t.is(await throwing.completed, ABORTED, type)

    let inner: Promise<string> | undefined
    const calling = open(type, {
      onCancel: (decoder) => {
        decoder.close()
        t.true(decoder.closed)
        inner = outcome(decoder.decode())
      },
    })
    calling.decoder.close()
    t.regex((await inner)!, /^InvalidStateError/, type)
    t.is(calling.cancelled.length, 1, type)
    t.is(await calling.decoded, ABORTED, type)
  }
  // An unhandled rejection would show by now.
  await turn()
})

test('a stream that never ends does not keep the process alive once the decoder is closed', async (t) => {
  const env = { ...process.env }
  delete env.WEBCODECS_LOG
  const script = `
    const { ImageDecoder } = require('./index.js')
    const bytes = new Uint8Array(2000).fill(7)
    const open = (type, chunk) =>
      new ImageDecoder({ type, data: new ReadableStream({ start: (c) => chunk && c.enqueue(chunk) }) })
    const decoders = ['png', 'gif', 'jpeg', 'webp', 'avif', 'bmp'].map((name) => open('image/' + name))
    for (const decoder of decoders) decoder.decode().catch(() => {})
    // These close themselves, on a failure.
    for (const name of ['png', 'gif', 'jpeg']) open('image/' + name, bytes)
    setTimeout(() => {
      for (const decoder of decoders) decoder.close()
      console.log('closed')
    }, 50)
  `
  const { stdout } = await promisify(execFile)(process.execPath, ['-e', script], { env, timeout: 60_000 })
  t.is(stdout, 'closed\n')
})

test('a closed decoder that is still referenced has nothing on the event loop', async (t) => {
  const { WEBCODECS_LOG: _, ...env } = process.env
  const script = `
    const { ImageDecoder } = require('./index.js')
    const type = 'image/png'
    const file = new Uint8Array(require('node:fs').readFileSync(process.argv[1]))
    const handles = () => process.report.getReport().libuv.filter((handle) => handle.type === 'async').length
    const turn = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms))
    const outcome = (promise) => promise.then(({ image }) => image.close(), (error) => error.name)
    const stream = (chunk) => new ReadableStream({ start: (controller) => controller.enqueue(chunk) })
    const sources = {
      buffer: () => file,
      stream: () => stream(file),
      'part of a stream': () => stream(file.subarray(0, 60)),
      'broken buffer': () => new Uint8Array(2000).fill(7),
      'broken stream': () => stream(new Uint8Array(2000).fill(7)),
    }
    const kept = []
    /** How many handles are left of what \`use\` does with 40 decoders */
    const left = async (data, use) => {
      const before = handles()
      const decoders = Array.from({ length: 40 }, () => new ImageDecoder({ type, data: data() }))
      kept.push(...decoders)
      await Promise.all(decoders.map(use))
      for (let i = 0; i < 100 && handles() > before; i++) await turn(5)
      return handles() - before
    }
    ;(async () => {
      const result = {}
      for (const [name, data] of Object.entries(sources)) {
        result[name] = [
          await left(data, (decoder) => decoder.close()),
          await left(data, async (decoder) => {
            const decoded = outcome(decoder.decode())
            if (!name.startsWith('part')) await decoded
            decoder.close()
            await decoded
            // It rejects without the help of another thread
            await outcome(decoder.decode())
          }),
        ]
      }
      // Page code calls decode() while close() makes the error for the calls before.
      const Native = DOMException
      result.inside = []
      const inside = await left(sources.buffer, async (decoder) => {
        const decoded = [outcome(decoder.decode())]
        globalThis.DOMException = class extends Native {
          constructor(...args) {
            super(...args)
            globalThis.DOMException = Native
            decoded.push(outcome(decoder.decode()))
          }
        }
        decoder.close()
        result.inside = await Promise.all(decoded)
      })
      result.inside.push(inside)
      console.log(JSON.stringify(result))
      process.exit()
    })()
  `
  const file = join(fixtures, 'four-colors.png')
  const { stdout } = await promisify(execFile)(process.execPath, ['-e', script, file], { env, timeout: 60_000 })
  t.deepEqual(JSON.parse(stdout), {
    buffer: [0, 0],
    stream: [0, 0],
    'part of a stream': [0, 0],
    'broken buffer': [0, 0],
    'broken stream': [0, 0],
    inside: ['AbortError', 'InvalidStateError', 0],
  })
})
