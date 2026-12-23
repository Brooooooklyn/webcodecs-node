/**
 * Demuxers and time: inputs that take long, callers that ask for several things at once, and
 * callbacks that are slower than the file.
 */

import { execFileSync } from 'node:child_process'
import { mkdtempSync, readdirSync, readFileSync, readlinkSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

import test from 'ava'

import { MkvDemuxer, MkvMuxer, Mp4Demuxer } from '../index.js'
import { demuxAll } from './helpers/containers.js'
import { encodeVideo, FRAME_DURATION, HEIGHT, WIDTH } from './helpers/media.js'

const BUNNY = path.join(import.meta.dirname, 'fixtures', 'small_buck_bunny.mp4')
const ROOT = path.join(import.meta.dirname, '..')

/** Run a script to its natural end and return what it printed. It fails when that takes too long. */
function run(script: string): string {
  const env = { ...process.env }
  delete env.WEBCODECS_LOG
  const source = `const lib = require('./index.js'); const fs = require('node:fs'); (async () => { ${script} })()`
  return execFileSync(process.execPath, ['-e', source], { cwd: ROOT, env, timeout: 90_000, encoding: 'utf8' })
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

// ============================================================================
// Several things at once
// ============================================================================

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
  const last = new Mp4Demuxer({
    videoOutput: () => new Promise((_, reject) => setTimeout(() => reject(new Error('too late')), 50)),
    error: (error) => void errors.push(error.message),
  })
  await last.load(BUNNY)
  await last.demuxAsync(1)
  while (errors.length < 2) await new Promise((resolve) => setTimeout(resolve, 5))
  t.is(errors[1], 'Video output callback failed: too late')
  last.close()
})

// ============================================================================
// Open files
// ============================================================================

const testLinux = process.platform === 'linux' ? test : test.skip

testLinux('a file is closed after every kind of end', async (t) => {
  const directory = mkdtempSync(path.join(tmpdir(), 'webcodecs-files-'))
  t.teardown(() => rmSync(directory, { recursive: true, force: true }))
  const file = path.join(directory, 'file.mkv')
  const open = () =>
    readdirSync('/proc/self/fd').filter((fd) => {
      try {
        return readlinkSync(`/proc/self/fd/${fd}`) === file
      } catch {
        return false
      }
    }).length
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
  const loading = new MkvDemuxer(init)
  // It may be done already
  const loaded = loading.load(file).catch(() => {})
  loading.close()
  await loaded
  // The thread that opened it may need a moment
  while (open() > 0) await new Promise((resolve) => setTimeout(resolve, 5))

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
