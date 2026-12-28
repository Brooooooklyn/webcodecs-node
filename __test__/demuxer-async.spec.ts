/**
 * Demuxers and time: inputs that take long, callers that ask for several things at once, and
 * callbacks that are slower than the file.
 */

import { execFileSync } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, readdirSync, readFileSync, readlinkSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { Worker } from 'node:worker_threads'

import test from 'ava'

import { EncodedAudioChunk, EncodedVideoChunk, MkvDemuxer, MkvMuxer, Mp4Demuxer } from '../index.js'
import { demuxAll } from './helpers/containers.js'
import { encodeVideo, FRAME_DURATION, HEIGHT, WIDTH } from './helpers/media.js'

const BUNNY = path.join(import.meta.dirname, 'fixtures', 'small_buck_bunny.mp4')
const ROOT = path.join(import.meta.dirname, '..')

/** Run a script to its natural end and return what it printed. It fails when that takes too long. */
function run(script: string, ...nodeArgs: string[]): string {
  const env = { ...process.env }
  delete env.WEBCODECS_LOG
  const source = `const lib = require('./index.js'); const fs = require('node:fs'); (async () => { ${script} })()`
  return execFileSync(process.execPath, [...nodeArgs, '-e', source], {
    cwd: ROOT,
    env,
    timeout: 90_000,
    encoding: 'utf8',
  })
}

function inDirectory<T>(task: (directory: string) => T): T {
  const directory = mkdtempSync(path.join(tmpdir(), 'webcodecs-demuxer-'))
  try {
    return task(directory)
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
}

/** 10 seconds of VP8, more than one read of the input and than probing takes */
async function longFile(): Promise<Uint8Array> {
  const timestamps = Array.from({ length: 250 }, (_, i) => i * FRAME_DURATION)
  const muxer = new MkvMuxer()
  muxer.addVideoTrack({ codec: 'vp8', width: WIDTH, height: HEIGHT, framerate: 25 })
  for (const { chunk, metadata } of await encodeVideo({ codec: 'vp8' }, { timestamps })) {
    muxer.addVideoChunk(chunk, metadata)
  }
  const file = muxer.finalize()
  muxer.close()
  return file
}

// ============================================================================
// Inputs that never go on
// ============================================================================

const testPipe = process.platform === 'win32' ? test.skip : test

testPipe('nothing waits for a read that does not come back', async (t) => {
  const bytes = await longFile()
  inDirectory((directory) => {
    const file = path.join(directory, 'file.mkv')
    writeFileSync(file, bytes)
    // One for each, because a read of the last demuxer may still take what comes
    const reads = ['demux', 'demuxAsync', 'next']
    for (const read of reads) execFileSync('mkfifo', [path.join(directory, read)])
    const output = run(`
      const bytes = fs.readFileSync(${JSON.stringify(file)})
      const seen = []
      const messageOf = (promise) => promise.then(() => 'resolved', (error) => error.message)
      for (const read of ${JSON.stringify(reads)}) {
        const pipe = ${JSON.stringify(directory)} + '/' + read
        // The process feeds the pipe itself, so it must not stop. The pipe stays open, and nothing
        // tells the demuxer that no more comes.
        const writer = await fs.promises.open(pipe, 'r+')
        const written = writer.write(bytes)
        let stalled
        const chunks = new Promise((resolve) => (stalled = resolve))
        let count = 0
        const take = () => { if (++count === 200) stalled() }
        const d = new lib.MkvDemuxer({ videoOutput: take, error: (error) => seen.push(error.message) })
        await d.load(pipe)
        let pending
        if (read === 'next') {
          const iterator = d[Symbol.asyncIterator]()
          pending = messageOf((async () => { for (;;) { await iterator.next(); take() } })())
        } else {
          pending = messageOf(Promise.resolve(d[read]()))
        }
        await chunks
        await new Promise((resolve) => setTimeout(resolve, 100))
        const reading = [d.state, d.tracks.length, d.videoDecoderConfig.codec]
        d.close()
        seen.push([read, ...reading, d.state, d.tracks.length, await pending])
        await written
        await writer.close()
      }
      console.log(JSON.stringify(seen))
    `)
    const reading = ['demuxing', 1, 'vp8', 'closed', 0]
    t.deepEqual(JSON.parse(output), [
      ['demux', ...reading, 'resolved'],
      ['demuxAsync', ...reading, 'resolved'],
      ['next', ...reading, 'Demuxer is closed'],
    ])
  })
})

testPipe('close() ends a load() of a file that never opens', (t) => {
  inDirectory((directory) => {
    const pipe = path.join(directory, 'pipe.mkv')
    execFileSync('mkfifo', [pipe])
    const output = run(`
      const d = new lib.MkvDemuxer({ error() {} })
      const loading = d.load(${JSON.stringify(pipe)}).catch((error) => console.log(error.message))
      d.close()
      await loading
    `)
    t.is(output, 'Demuxer was closed before it finished loading\n')
  })
})

testPipe('seek() does not wait long for an input that stalls', (t) => {
  inDirectory((directory) => {
    const pipe = path.join(directory, 'pipe')
    execFileSync('mkfifo', [pipe])
    const output = run(`
      const muxer = new lib.MkvMuxer()
      muxer.addVideoTrack({ codec: 'vp8', width: 16, height: 16 })
      for (let i = 0; i < 100; i++) {
        const data = new Uint8Array(20_000).map((_, n) => n * n * i)
        muxer.addVideoChunk(new lib.EncodedVideoChunk({ type: 'key', timestamp: i * 100_000, data }))
      }
      const bytes = muxer.finalize()
      const writer = await fs.promises.open(${JSON.stringify(pipe)}, 'r+')
      const written = writer.write(bytes.subarray(0, 1_000_000))
      const d = new lib.MkvDemuxer({ error() {} })
      await d.load(${JSON.stringify(pipe)})
      const seen = []
      const seek = (timestamp) => {
        try { d.seek(timestamp) } catch (error) { seen.push(error.message) }
      }
      // It has to read what is not there yet
      seek(9_000_000)
      // This one never starts, and neither does it later
      seek(0)
      const iterator = d[Symbol.asyncIterator]()
      const next = iterator.next()
      await written
      const rest = writer.write(bytes.subarray(1_000_000))
      let { timestamp } = (await next).value.videoChunk
      seen.push(timestamp >= 9_000_000, d.state)
      while (timestamp < 9_900_000) ({ timestamp } = (await iterator.next()).value.videoChunk)
      d.close()
      await rest
      await writer.close()
      console.log(JSON.stringify(seen))
    `)
    t.deepEqual(JSON.parse(output), [
      'Seek has not finished: a read of the input has not finished within 1 s. Reads wait for it',
      'Cannot seek: a read of the input has not finished within 1 s',
      true,
      'demuxing',
    ])
  })
})

testPipe('seek() waits for an input that is slow but goes on', (t) => {
  inDirectory((directory) => {
    const pipe = path.join(directory, 'pipe')
    const file = path.join(directory, 'file')
    execFileSync('mkfifo', [pipe])
    // Takes 2 seconds for the part that the seek has to read. Ends with an error when the pipe closes
    const write = `
      const bytes = fs.readFileSync(${JSON.stringify(file)})
      const pipe = fs.openSync(${JSON.stringify(pipe)}, 'w')
      const clock = new Int32Array(new SharedArrayBuffer(4))
      for (let at = 0; at < bytes.length; at += 50_000) {
        fs.writeSync(pipe, bytes.subarray(at, at + 50_000))
        if (at >= 1_000_000) Atomics.wait(clock, 0, 0, 100)
      }
    `
    const output = run(`
      const muxer = new lib.MkvMuxer()
      muxer.addVideoTrack({ codec: 'vp8', width: 16, height: 16 })
      for (let i = 0; i < 100; i++) {
        const data = new Uint8Array(20_000).map((_, n) => n * n * i)
        muxer.addVideoChunk(new lib.EncodedVideoChunk({ type: 'key', timestamp: i * 100_000, data }))
      }
      fs.writeFileSync(${JSON.stringify(file)}, muxer.finalize())
      require('node:child_process').spawn(process.execPath, ['-e', ${JSON.stringify(write)}], { stdio: 'ignore' })
      const d = new lib.MkvDemuxer({ error() {} })
      await d.load(${JSON.stringify(pipe)})
      const start = performance.now()
      d.seek(9_000_000)
      const seconds = (performance.now() - start) / 1000
      const { value } = await d[Symbol.asyncIterator]().next()
      console.log(value.videoChunk.timestamp >= 9_000_000, seconds > 1)
      d.close()
    `)
    t.is(output, 'true true\n')
  })
})

// ============================================================================
// Several things at once
// ============================================================================

test('demuxers that wait for JS leave the threads to others', async (t) => {
  const file = path.join(ROOT, '__test__', 'fixtures', 'animated.gif')
  // As many as there are threads for blocking work
  const output = run(`
    const muxer = new lib.MkvMuxer()
    muxer.addVideoTrack({ codec: 'vp8', width: 16, height: 16 })
    for (let i = 0; i < 100; i++) {
      muxer.addVideoChunk(new lib.EncodedVideoChunk({ type: 'key', timestamp: i * 1000, data: new Uint8Array(10) }))
    }
    const file = muxer.finalize()
    let waiting = 0
    let goOn
    const gate = new Promise((resolve) => (goOn = resolve))
    const sessions = []
    for (let i = 0; i < 512; i++) {
      const d = new lib.MkvDemuxer({ videoOutput: () => (waiting++, gate), error(error) { throw error } })
      await d.loadBuffer(file)
      sessions.push(d.demuxAsync())
    }
    while (waiting < 512 * 64) await new Promise((resolve) => setTimeout(resolve, 10))
    const images = new lib.ImageDecoder({ data: fs.readFileSync(${JSON.stringify(file)}), type: 'image/gif' })
    await images.decode()
    const other = new lib.MkvDemuxer({ error() {} })
    await other.loadBuffer(file)
    await other[Symbol.asyncIterator]().next()
    other.seek(0)
    goOn()
    await Promise.all(sessions)
    console.log(waiting)
  `)
  t.is(output, `${512 * 100}\n`)
})

for (const read of ['demux()', 'demuxAsync()']) {
  test(`${read} as the last statement of a script reads the whole file`, async (t) => {
    const file = await demuxAll(Mp4Demuxer, BUNNY)
    const output = run(`
      let count = 0
      const d = new lib.Mp4Demuxer({ videoOutput: () => count++, audioOutput: () => count++, error() {} })
      await d.load(${JSON.stringify(BUNNY)})
      process.on('exit', () => console.log(count, d.state))
      d.${read}
    `)
    t.is(output, `${file.video.length + file.audio.length} ended\n`)
  })
}

test('next() calls get their chunks in the order in which they were made', async (t) => {
  const key = ({ value }: IteratorResult<{ videoChunk?: { timestamp: number }; audioChunk?: { timestamp: number } }>) =>
    `${value?.videoChunk?.timestamp} ${value?.audioChunk?.timestamp}`
  const load = async () => {
    const demuxer = new Mp4Demuxer({ error: () => {} })
    await demuxer.load(BUNNY)
    return demuxer
  }
  const one = await load()
  const iterator = one[Symbol.asyncIterator]()
  const expected: string[] = []
  for (let i = 0; i < 300; i++) expected.push(key(await iterator.next()))
  one.close()
  t.is(new Set(expected).size, 300)

  for (let round = 0; round < 5; round++) {
    const demuxer = await load()
    const iterator = demuxer[Symbol.asyncIterator]()
    const results = await Promise.all(Array.from({ length: 300 }, () => iterator.next()))
    t.deepEqual(results.map(key), expected)
    // seek() comes after what was asked for before
    const pending = Array.from({ length: 100 }, () => iterator.next())
    demuxer.seek(0)
    const start = key(await iterator.next())
    await Promise.all(pending)
    t.is(start, expected[0])
    demuxer.close()
  }
})

test('an iterator that has ended takes no more chunks', async (t) => {
  const demuxer = new Mp4Demuxer({ error: () => {} })
  await demuxer.load(BUNNY)
  const chunks = () => demuxer[Symbol.asyncIterator]()
  const time = async () => (await chunks().next()).value?.videoChunk?.timestamp
  const end = { value: undefined, done: true }

  const returned = chunks()
  t.false((await returned.next()).done)
  t.deepEqual(await returned.return(), end)
  t.deepEqual(await returned.next(), end)
  const thrown = chunks()
  await t.throwsAsync(thrown.throw(new Error('no more')), { message: 'no more' })
  t.deepEqual(await thrown.next(), end)
  // Only the one before return() is gone
  const second = await time()
  demuxer.seek(0)
  await chunks().next()
  t.is(await time(), second)

  const finished = chunks()
  for await (const chunk of finished) t.truthy(chunk)
  demuxer.seek(0)
  t.deepEqual(await finished.next(), end)
  t.is(typeof (await time()), 'number')

  const failed = chunks()
  demuxer.close()
  await t.throwsAsync(failed.next())
  t.deepEqual(await failed.next(), end)
})

test('every chunk comes once, however a demuxer is asked for them', async (t) => {
  const { video } = await demuxAll(Mp4Demuxer, BUNNY)
  const expected = video.map((chunk) => chunk.timestamp)
  const seen: number[] = []
  let fails = false
  const demuxer = new Mp4Demuxer({
    videoOutput: ({ timestamp }) => {
      seen.push(timestamp)
      if (fails) return Promise.reject(new Error('disk full'))
    },
    error: () => {},
  })
  await demuxer.load(BUNNY)
  demuxer.selectAudioTrack(demuxer.tracks.find((track) => track.trackType === 'audio')!.index)
  const iterator = demuxer[Symbol.asyncIterator]()
  // Ends that leave the demuxer in the middle of what it read at once
  for (let round = 0; seen.length < 60; round++) {
    fails = round % 3 === 1
    await (fails ? t.throwsAsync(demuxer.demuxAsync()) : demuxer.demuxAsync(1 + round * 3))
    fails = false
    const { value } = await iterator.next()
    if (value?.videoChunk) seen.push(value.videoChunk.timestamp)
  }
  t.deepEqual(seen, expected.slice(0, seen.length))
  demuxer.seek(0)
  seen.length = 0
  await demuxer.demuxAsync()
  t.deepEqual(seen, expected)
  t.is(demuxer.state, 'ended')
  demuxer.close()
})

test('async iterator next() rejects while demux() is active instead of stealing chunks', async (t) => {
  const { video } = await demuxAll(Mp4Demuxer, BUNNY)
  const expected = video.map((chunk) => chunk.timestamp)
  const seen: number[] = []
  let resume!: () => void
  const gate = new Promise<void>((resolve) => (resume = resolve))
  let pausedAtLimit!: () => void
  const paused = new Promise<void>((resolve) => (pausedAtLimit = resolve))
  const captured: { inCallbackNext?: Promise<IteratorResult<unknown>> } = {}

  const demuxer: Mp4Demuxer = new Mp4Demuxer({
    videoOutput: (chunk) => {
      seen.push(chunk.timestamp)
      if (seen.length === 1) {
        const next = demuxer[Symbol.asyncIterator]().next()
        next.catch(() => {})
        captured.inCallbackNext = next
      }
      // Return a pending promise for the first 64 chunks so PendingOutputs hits MAX_PENDING_OUTPUTS (64)
      // and deterministically pauses demux() until resume() is called.
      if (seen.length <= 64) {
        if (seen.length === 64) pausedAtLimit()
        return gate
      }
    },
    error: (error) => t.fail(error.message),
  })
  await demuxer.load(BUNNY)
  demuxer.demux()

  await paused
  const activeMessage = 'Cannot iterate while a callback demux operation is in progress'
  t.truthy(captured.inCallbackNext)
  await t.throwsAsync(captured.inCallbackNext!, { message: activeMessage })
  await t.throwsAsync(demuxer[Symbol.asyncIterator]().next(), { message: activeMessage })

  resume()
  while (demuxer.state !== 'ended') {
    await new Promise((resolve) => setTimeout(resolve, 5))
  }
  t.deepEqual(seen, expected)
  demuxer.close()
})

test('iterator next() calls queued before demux() settle in order before callback delivery', async (t) => {
  const expected: number[] = []
  const reference = new Mp4Demuxer({
    videoOutput: (chunk) => expected.push(chunk.timestamp),
    error: (error) => t.fail(error.message),
  })
  await reference.load(BUNNY)
  await reference.demuxAsync()
  reference.close()
  t.true(expected.length > 10)

  const order: string[] = []
  const timestamps: number[] = []
  const demuxer = new Mp4Demuxer({
    videoOutput: (chunk) => {
      order.push('cb')
      timestamps.push(chunk.timestamp)
    },
    error: (error) => t.fail(error.message),
  })
  await demuxer.load(BUNNY)

  const iterator = demuxer[Symbol.asyncIterator]()
  const queued = Array.from({ length: 8 }, (_, idx) =>
    iterator.next().then((item) => {
      t.false(item.done)
      order.push(`iter:${idx}`)
      if (!item.done && item.value.chunkType === 'video') {
        timestamps.push(item.value.videoChunk.timestamp)
      }
    }),
  )
  const demuxDone = demuxer.demuxAsync()

  await Promise.all([...queued, demuxDone])

  // Every queued iterator handler must run before the first callback delivery.
  const firstCb = order.indexOf('cb')
  t.true(firstCb >= 8, `first callback ran at index ${firstCb}: ${order.slice(0, 12).join(', ')}`)
  t.deepEqual(
    order.slice(0, 8),
    Array.from({ length: 8 }, (_, idx) => `iter:${idx}`),
  )
  t.deepEqual(timestamps, expected)
  demuxer.close()
})

test('temporary demux busy error does not exhaust an active async iterator', async (t) => {
  let seen = 0
  let resume!: () => void
  const gate = new Promise<void>((resolve) => (resume = resolve))
  let atLimit!: () => void
  const reachedLimit = new Promise<void>((resolve) => (atLimit = resolve))
  const captured: { inCallbackNext?: Promise<IteratorResult<unknown>> } = {}
  let iterator!: AsyncIterator<unknown>

  const onChunk = () => {
    seen++
    if (seen === 1) {
      const next = iterator.next()
      next.catch(() => {})
      captured.inCallbackNext = next
    }
    // Fill MAX_PENDING_OUTPUTS (64) while demuxAsync(65) still has 1 chunk left, so the
    // callback demux session stays genuinely blocked until resume() is called.
    if (seen === 64) {
      atLimit()
    }
    return gate
  }

  const demuxer = new Mp4Demuxer({
    videoOutput: onChunk,
    audioOutput: onChunk,
    error: (error) => t.fail(error.message),
  })
  await demuxer.load(BUNNY)

  iterator = demuxer[Symbol.asyncIterator]()
  const firstFromIter = await iterator.next()
  t.false(firstFromIter.done)

  const batch = demuxer.demuxAsync(65)
  await reachedLimit
  const activeMessage = 'Cannot iterate while a callback demux operation is in progress'
  t.truthy(captured.inCallbackNext)
  await t.throwsAsync(captured.inCallbackNext!, { message: activeMessage })
  await t.throwsAsync(iterator.next(), { message: activeMessage })

  resume()
  await batch
  t.is(seen, 65)

  // Same iterator must stay open and yield the next chunk after the callback batch completes.
  const resumed = await iterator.next()
  t.false(resumed.done)
  demuxer.close()
})

test('pipelined iterator EOF settles strictly after all earlier queued chunks', async (t) => {
  const demuxer = new Mp4Demuxer({ error: (error) => t.fail(error.message) })
  await demuxer.load(BUNNY)

  const iterator = demuxer[Symbol.asyncIterator]()
  const seen: string[] = []
  let chunks = 0
  let sawDone = false

  // Queue well past EOF in a single turn (small_buck_bunny has ~1419 chunks).
  const calls = Array.from({ length: 1500 }, () =>
    iterator.next().then((item) => {
      if (item.done) {
        sawDone = true
        seen.push('done')
      } else {
        t.false(sawDone, `chunk arrived after done (after ${chunks} chunks)`)
        chunks++
        seen.push('chunk')
      }
    }),
  )
  await Promise.all(calls)
  t.true(chunks > 1000, `expected > 1000 chunks, got ${chunks}`)
  t.true(sawDone)
  t.is(seen.indexOf('done'), chunks)
  demuxer.close()
})

test('buffered iterator reads stay in order when async_hooks re-enters next()', (t) => {
  // Run in an isolated child process so the global async_hooks listener never interferes with sibling tests.
  const output = run(`
    const { createHook } = require('node:async_hooks')
    const keyOf = (item) => {
      if (item.done) return 'done'
      const c = item.value
      return c.chunkType === 'video' ? 'v:' + c.videoChunk.timestamp : 'a:' + c.audioChunk.timestamp
    }

    const ref = new lib.Mp4Demuxer({ error(error) { throw error } })
    await ref.load(${JSON.stringify(BUNNY)})
    const refIter = ref[Symbol.asyncIterator]()
    await refIter.next()
    const expectedKeys = [keyOf(await refIter.next()), keyOf(await refIter.next())]
    ref.close()

    const demuxer = new lib.Mp4Demuxer({ error(error) { throw error } })
    await demuxer.load(${JSON.stringify(BUNNY)})
    const iterator = demuxer[Symbol.asyncIterator]()
    // Warm up read-ahead so both calls take buffered chunks via take_chunk().
    await iterator.next()

    const seen = []
    const keys = []
    let inNext = false
    let promiseInits = 0
    let reentered = false
    let secondPromise

    const hook = createHook({
      init(_id, type) {
        if (!inNext || type !== 'PROMISE') return
        promiseInits++
        // 1st PROMISE init is async next()'s wrapper; 2nd is native env.spawn_future() inside next_chunk().
        if (promiseInits === 2 && !reentered) {
          reentered = true
          inNext = false
          secondPromise = iterator.next().then((item) => {
            seen.push(1)
            keys.push(keyOf(item))
          })
        }
      },
    })
    hook.enable()
    try {
      inNext = true
      const firstPromise = iterator.next().then((item) => {
        seen.push(0)
        keys.push(keyOf(item))
      })
      inNext = false
      await firstPromise
      await secondPromise
    } finally {
      hook.disable()
    }
    demuxer.close()
    console.log(JSON.stringify({ reentered, seen, keys, expectedKeys }))
  `)
  const parsed = JSON.parse(output) as {
    reentered: boolean
    seen: number[]
    keys: string[]
    expectedKeys: string[]
  }
  t.true(parsed.reentered)
  t.deepEqual(parsed.seen, [0, 1])
  t.deepEqual(parsed.keys, parsed.expectedKeys)
})

test('next() after close() in the same turn settles strictly after an earlier next()', async (t) => {
  // Buffered case: warm up read-ahead with one read so the first next() takes a buffered chunk,
  // then close() and queue two more next() calls in the same turn (tests Ok -> Err -> Err FIFO).
  {
    const demuxer = new Mp4Demuxer({ error: (error) => t.fail(error.message) })
    await demuxer.load(BUNNY)
    const iterator = demuxer[Symbol.asyncIterator]()
    const warmup = await iterator.next()
    t.false(warmup.done)

    const order: string[] = []
    const first = iterator.next().then(
      (item) => {
        t.false(item.done)
        order.push('chunk')
      },
      (error: Error) => {
        t.is(error.message, 'Demuxer is closed')
        order.push('first-err')
      },
    )
    demuxer.close()
    const second = iterator.next().then(
      () => order.push('second-ok'),
      (error: Error) => {
        t.is(error.message, 'Demuxer is closed')
        order.push('second-err')
      },
    )
    const third = iterator.next().then(
      () => order.push('third-ok'),
      (error: Error) => {
        t.is(error.message, 'Demuxer is closed')
        order.push('third-err')
      },
    )
    await Promise.all([first, second, third])
    t.deepEqual(order, ['chunk', 'second-err', 'third-err'])
  }

  // Unbuffered case: first next() runs on a blocking thread in parallel with close(), so it may
  // either deliver a chunk or reject on close; in either case second next() must settle after it.
  {
    const demuxer = new Mp4Demuxer({ error: (error) => t.fail(error.message) })
    await demuxer.load(BUNNY)
    const iterator = demuxer[Symbol.asyncIterator]()

    const order: string[] = []
    const first = iterator.next().then(
      (item) => {
        t.false(item.done)
        order.push('chunk')
      },
      (error: Error) => {
        t.is(error.message, 'Demuxer is closed')
        order.push('first-err')
      },
    )
    demuxer.close()
    const second = iterator.next().then(
      () => order.push('second-ok'),
      (error: Error) => {
        t.is(error.message, 'Demuxer is closed')
        order.push('closed-err')
      },
    )
    await Promise.all([first, second])
    t.is(order.length, 2)
    t.true(order[0] === 'chunk' || order[0] === 'first-err')
    t.is(order[1], 'closed-err')
  }

  // Same-turn handoff: buffered next(), demuxAsync(1), close(), next() still settles chunk first.
  {
    const demuxer = new Mp4Demuxer({ videoOutput: () => {}, error: () => {} })
    await demuxer.load(BUNNY)
    const iterator = demuxer[Symbol.asyncIterator]()
    const warmup = await iterator.next()
    t.false(warmup.done)

    const order: string[] = []
    const first = iterator.next().then(
      (item) => {
        t.false(item.done)
        order.push('chunk')
      },
      (error: Error) => {
        t.is(error.message, 'Demuxer is closed')
        order.push('first-err')
      },
    )
    const batch = demuxer.demuxAsync(1).catch(() => {})
    demuxer.close()
    const second = iterator.next().then(
      () => order.push('second-ok'),
      (error: Error) => {
        t.is(error.message, 'Demuxer is closed')
        order.push('closed-err')
      },
    )
    await Promise.all([first, batch, second])
    t.deepEqual(order, ['chunk', 'closed-err'])
  }
})

test('no chunk comes after close() in a callback', async (t) => {
  const muxer = new MkvMuxer()
  muxer.addVideoTrack({ codec: 'vp8', width: WIDTH, height: HEIGHT })
  muxer.addAudioTrack({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 1 })
  for (let i = 0; i < 20; i++) {
    const init = { type: 'key', timestamp: i * 20_000, data: new Uint8Array(10) } as const
    muxer.addVideoChunk(new EncodedVideoChunk(init))
    muxer.addAudioChunk(new EncodedAudioChunk(init))
  }
  const file = muxer.finalize()
  muxer.close()
  const seen: string[] = []
  const output = (kind: string) => () => {
    seen.push(kind)
    if (seen.length === 5) demuxer.close()
  }
  const demuxer: MkvDemuxer = new MkvDemuxer({
    videoOutput: output('video'),
    audioOutput: output('audio'),
    error: (error) => t.fail(error.message),
  })
  await demuxer.loadBuffer(file)
  await demuxer.demuxAsync()
  // close() in a callback is the last word, whatever was read already
  t.is(seen.length, 5)
})

// ============================================================================
// What keeps a demuxer alive
// ============================================================================

test('a demuxer and what its callbacks refer to are collected without close()', (t) => {
  const output = run(
    `
    const muxer = new lib.MkvMuxer()
    muxer.addVideoTrack({ codec: 'vp8', width: 16, height: 16 })
    for (let i = 0; i < 10; i++) {
      muxer.addVideoChunk(new lib.EncodedVideoChunk({ type: 'key', timestamp: i * 1000, data: new Uint8Array(10) }))
    }
    const file = muxer.finalize()
    const uses = {
      made: () => {},
      loaded: (d) => d.loadBuffer(file),
      ended: (d) => d.loadBuffer(file).then(() => d.demuxAsync()),
      iterated: (d) => d.loadBuffer(file).then(() => d[Symbol.asyncIterator]().next()),
      // Something that the demuxer keeps alive refers to its iterator.
      circular: (d) => d.loadBuffer(file).then(() => (d.iterator = d[Symbol.asyncIterator]()).next()),
      failed: (d) => d.loadBuffer(file.subarray(0, 100)).catch(() => {}),
      unsettled: (d, unsettled) => (unsettled.on = true, d.loadBuffer(file).then(() => d.demuxAsync())),
      // Nothing refers to it while it works, and all chunks come.
      dropped: (d, _, ended) => d.loadBuffer(file).then(() => { d.demux(); return ended }),
    }
    const left = {}
    for (const [name, use] of Object.entries(uses)) {
      const refs = []
      for (let i = 0; i < 10; i++) {
        await (() => {
          let count = 0
          let end
          const ended = new Promise((resolve) => (end = resolve))
          const unsettled = { on: false }
          const d = new lib.MkvDemuxer({
            videoOutput: () => {
              if (++count === 10) end(d.state)
              if (unsettled.on) return new Promise(() => {})
            },
            error: () => d.state,
          })
          refs.push(new WeakRef(d))
          return use(d, unsettled, ended)
        })()
      }
      const alive = () => refs.filter((ref) => ref.deref()).length
      for (let round = 0; round < 40 && alive(); round++) {
        await new Promise((resolve) => setTimeout(resolve, 5))
        global.gc()
      }
      left[name] = alive()
    }
    console.log(JSON.stringify(left))
    `,
    '--expose-gc',
  )
  const left = { made: 0, loaded: 0, ended: 0, iterated: 0, circular: 0, failed: 0, unsettled: 0, dropped: 0 }
  t.deepEqual(JSON.parse(output), left)
})

test('every function of an async iterator keeps its demuxer alive', (t) => {
  // They read the memory of a demuxer that had been collected.
  const output = run(
    `
    const muxer = new lib.WebMMuxer()
    muxer.addVideoTrack({ codec: 'vp8', width: 16, height: 16 })
    for (let i = 0; i < 10; i++) {
      muxer.addVideoChunk(new lib.EncodedVideoChunk({ type: 'key', timestamp: i * 1000, data: new Uint8Array(10) }))
    }
    const file = muxer.finalize()
    const collect = async () => {
      for (let round = 0; round < 10; round++) {
        await new Promise((resolve) => setTimeout(resolve, 5))
        global.gc()
      }
    }
    const load = async (take) => {
      const demuxer = new lib.WebMDemuxer({ error() {} })
      await demuxer.loadBuffer(file)
      return take(demuxer)
    }
    const all = (take) => Promise.all(Array.from({ length: 20 }, () => load(take)))
    const nexts = await all((demuxer) => demuxer[Symbol.asyncIterator]().next)
    const throws = await all((demuxer) => demuxer[Symbol.asyncIterator]().throw)
    const iterators = await all((demuxer) => demuxer[Symbol.asyncIterator]())
    const makers = await all((demuxer) => demuxer[Symbol.asyncIterator])
    await collect()
    let count = 0
    for (const next of [...nexts, ...iterators.map(({ next }) => next)]) {
      while (!(await next()).done) count++
    }
    const reasons = await Promise.all(throws.map((fail) => fail(1).catch((reason) => reason)))
    // Not the iterator of a demuxer that it once belonged to
    const refused = makers.map((make) => {
      try { return make.call({}) } catch (error) { return error.name }
    })
    console.log(JSON.stringify([count, ...new Set(reasons), ...new Set(refused)]))
    `,
    '--expose-gc',
  )
  t.deepEqual(JSON.parse(output), [400, 1, 'TypeError'])
})

// ============================================================================
// Slow callbacks
// ============================================================================

test('chunks stop coming while many output callbacks are not done', async (t) => {
  const total = (await demuxAll(Mp4Demuxer, BUNNY)).video.length
  t.true(total > 200)
  const waiting: (() => void)[] = []
  let calls = 0
  let release = false
  const demuxer = new Mp4Demuxer({
    videoOutput: () => {
      calls++
      if (!release) return new Promise<void>((resolve) => waiting.push(resolve))
    },
    error: (error) => t.fail(error.message),
  })
  await demuxer.load(BUNNY)
  const done = demuxer.demuxAsync()
  while (calls < 64) await new Promise((resolve) => setTimeout(resolve, 5))
  // Were there no limit, more would come now
  await new Promise((resolve) => setTimeout(resolve, 300))
  t.is(calls, 64)
  t.is(demuxer.state, 'demuxing')
  waiting.shift()!()
  while (calls < 65) await new Promise((resolve) => setTimeout(resolve, 5))
  release = true
  for (const resolve of waiting) resolve()
  await done
  t.is(calls, total)
  t.is(demuxer.state, 'ended')
  demuxer.close()
})

test('close() ends demuxing that waits for output callbacks', async (t) => {
  let calls = 0
  const demuxer = new Mp4Demuxer({
    videoOutput: () => {
      if (++calls === 64) setTimeout(() => demuxer.close(), 50)
      return new Promise<void>(() => {})
    },
    error: (error) => t.fail(error.message),
  })
  await demuxer.load(BUNNY)
  await demuxer.demuxAsync()
  t.is(calls, 64)
})

test('an output callback that rejects ends demuxing with an error', async (t) => {
  const errors: string[] = []
  let calls = 0
  const demuxer = new Mp4Demuxer({
    videoOutput: async () => {
      if (++calls === 5) throw new Error('disk full')
    },
    error: (error) => void errors.push(error.message),
  })
  await demuxer.load(BUNNY)
  const message = 'Video output callback failed: disk full'
  await t.throwsAsync(demuxer.demuxAsync(), { message })
  t.deepEqual(errors, [message])
  t.true(calls < 70, `${calls}`)

  // Also when the file ends first
  await demuxer.demuxAsync(5)
  demuxer.close()
  let reject: (reason: Error) => void
  const promise = new Promise<void>((_, rejects) => (reject = rejects))
  const last = new Mp4Demuxer({
    videoOutput: () => promise,
    error: (error) => void errors.push(error.message),
  })
  await last.load(BUNNY)
  await last.demuxAsync(1)
  reject!(new Error('too late'))
  while (errors.length < 2) await new Promise((resolve) => setTimeout(resolve, 5))
  t.is(errors[1], 'Video output callback failed: too late')
  last.close()
})

for (const [ends, printed] of [
  ['throw new Error("disk full")', 'Video output callback failed: disk full'],
  // Nobody can tell whether it is ever settled.
  ['await new Promise(() => {})', ''],
]) {
  test(`a process that has nothing else to do and an output callback that ends with ${ends}`, (t) => {
    const output = run(`
      const d = new lib.Mp4Demuxer({
        videoOutput: async () => {
          // Demuxing is over by then.
          await new Promise((resolve) => setTimeout(resolve, 50))
          ${ends}
        },
        error: (error) => console.log(error.message),
      })
      await d.load(${JSON.stringify(BUNNY)})
      d.demux(1)
    `)
    t.is(output.trim(), printed)
  })
}

// ============================================================================
// Open files
// ============================================================================

const testLinux = process.platform === 'linux' ? test : test.skip

/** How many handles of a file this process has */
function openHandles(file: string): number {
  return readdirSync('/proc/self/fd').filter((fd) => {
    try {
      return readlinkSync(`/proc/self/fd/${fd}`) === file
    } catch {
      return false
    }
  }).length
}

testLinux('a file is closed after every kind of end', async (t) => {
  const directory = mkdtempSync(path.join(tmpdir(), 'webcodecs-files-'))
  t.teardown(() => rmSync(directory, { recursive: true, force: true }))
  const file = path.join(directory, 'file.mkv')
  const open = () => openHandles(file)
  const whole = await longFile()
  const init = { videoOutput: () => {}, error: () => {} }
  const load = async (options: ConstructorParameters<typeof MkvDemuxer>[0] = init) => {
    const demuxer = new MkvDemuxer(options)
    await demuxer.load(file)
    return demuxer
  }

  for (const broken of [new Uint8Array(), new Uint8Array(1000), whole.subarray(0, 60), readFileSync(BUNNY)]) {
    writeFileSync(file, broken)
    await t.throwsAsync(load())
    t.is(open(), 0, 'a file that is none')
  }

  writeFileSync(file, whole)
  // A file of its own, because the thread may open it after the promise is settled
  const cancelled = path.join(directory, 'cancelled.mkv')
  writeFileSync(cancelled, whole)
  const loading = new MkvDemuxer(init)
  // It may be done already
  const loaded = loading.load(cancelled).catch(() => {})
  loading.close()
  await loaded
  while (openHandles(cancelled) > 0) await new Promise((resolve) => setTimeout(resolve, 5))

  const idle = await load()
  t.is(open(), 1)
  idle.close()
  t.is(open(), 0, 'close()')

  const ended = await load()
  await ended.demuxAsync()
  ended.close()
  t.is(open(), 0, 'close() at the end')

  const inside: MkvDemuxer = await load({ videoOutput: () => inside.close(), error: () => {} })
  await inside.demuxAsync()
  while (open() > 0) await new Promise((resolve) => setTimeout(resolve, 5))

  const reading = await load()
  const iterator = reading[Symbol.asyncIterator]()
  const pending = Array.from({ length: 10 }, () => iterator.next().catch(() => {}))
  reading.close()
  await Promise.all(pending)
  while (open() > 0) await new Promise((resolve) => setTimeout(resolve, 5))
  t.pass()
})

testLinux('a worker that ends while its output callbacks are not done leaves no file open', async (t) => {
  const directory = mkdtempSync(path.join(tmpdir(), 'webcodecs-files-'))
  t.teardown(() => rmSync(directory, { recursive: true, force: true }))
  const file = path.join(directory, 'file.mkv')
  writeFileSync(file, await longFile())
  const open = () => openHandles(file)

  // The package stays loaded in this thread. Without that nothing of it is left after the worker.
  const script = `
    const { parentPort, workerData } = require('node:worker_threads')
    const { MkvDemuxer } = require(workerData.root + '/index.js')
    globalThis.pending = []
    const videoOutput = () => {
      // The demuxer waits when so many are not done
      if (pending.length === 63) setImmediate(() => parentPort.postMessage('waiting'))
      return new Promise((resolve) => pending.push(resolve))
    }
    globalThis.demuxer = new MkvDemuxer({ videoOutput, error() {} })
    demuxer.load(workerData.file).then(() => demuxer.demuxAsync())
    parentPort.once('message', () => process.exit())
  `
  for (const end of ['terminate', 'exit']) {
    const worker = new Worker(script, { eval: true, workerData: { root: ROOT, file } })
    const exited = once(worker, 'exit')
    await once(worker, 'message')
    t.is(open(), 1)
    if (end === 'terminate') void worker.terminate()
    else worker.postMessage(end)
    await exited
    // The thread that has the file may take a moment
    for (let i = 0; i < 1000 && open() > 0; i++) await new Promise((resolve) => setTimeout(resolve, 10))
    t.is(open(), 0, end)
  }
})
