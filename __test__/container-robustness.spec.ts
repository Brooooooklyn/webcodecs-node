/**
 * Demuxers given broken and hostile files, and callbacks that misbehave.
 *
 * The first test mutates small files with a fixed seed. To run it longer:
 * MUTATION_ROUNDS=20000 MUTATION_SEED=7 npx ava __test__/container-robustness.spec.ts --match='mutated*'
 */

import { execFileSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import { MkvDemuxer, MkvMuxer, Mp4Demuxer, Mp4Muxer, VideoDecoder, WebMDemuxer, WebMMuxer } from '../index.js'
import {
  type Demuxed,
  type DemuxerClass,
  box,
  boxes,
  chunkData,
  demuxAll,
  element,
  findBox,
  matroska,
  type MatroskaTrack,
  replaceBox,
  uintElement,
} from './helpers/containers.js'
import { underAsan } from './helpers/asan.js'
import { limitsMatroska } from './helpers/ffmpeg-archive.js'
import { encodeAudio, encodeVideo, FRAME_DURATION, HEIGHT, WIDTH } from './helpers/media.js'

const FIXTURES = path.join(path.dirname(fileURLToPath(import.meta.url)), 'fixtures')
const fixture = (name: string) => readFileSync(path.join(FIXTURES, name))

type MuxerClass = typeof Mp4Muxer | typeof WebMMuxer | typeof MkvMuxer

/** Put the tracks of demuxed files into a new file, as they are. */
function remux(Muxer: MuxerClass, options: object, video: Demuxed | undefined, audio: Demuxed | undefined): Uint8Array {
  const muxer = new Muxer(options)
  try {
    if (video?.videoConfig) {
      const { codec, codedWidth, codedHeight, description } = video.videoConfig
      muxer.addVideoTrack({ codec, width: codedWidth ?? 0, height: codedHeight ?? 0, description })
    }
    if (audio?.audioConfig) muxer.addAudioTrack(audio.audioConfig)
    const decoderConfig = video?.videoConfig ?? undefined
    for (const chunk of video?.video ?? []) muxer.addVideoChunk(chunk, { decoderConfig })
    for (const chunk of audio?.audio ?? []) muxer.addAudioChunk(chunk)
    return muxer.finalize()
  } finally {
    muxer.close()
  }
}

interface Sample {
  name: string
  Demuxer: DemuxerClass
  Muxer: MuxerClass
  data: Uint8Array
}

/** Small files of every container and layout, none of them made by an encoder. */
async function samples(): Promise<Sample[]> {
  const mp4 = { Demuxer: Mp4Demuxer, Muxer: MkvMuxer }
  const h264 = await demuxAll(Mp4Demuxer, fixture('wpt/h264.mp4'))
  const hevc = await demuxAll(Mp4Demuxer, fixture('wpt/h265.mp4'))
  const av1 = await demuxAll(Mp4Demuxer, fixture('wpt/av1.mp4'))
  const aac = await demuxAll(Mp4Demuxer, fixture('wpt/sfx-aac.mp4'))
  const matroska = { Demuxer: MkvDemuxer, Muxer: Mp4Muxer }
  const files = [
    'hevc-trimmed-head',
    'seek/cut',
    'seek/global-sidx',
    'seek/short-fragments',
    'wpt/h264',
    'wpt/av1',
    'wpt/sfx-aac',
  ]
  return [
    ...files.map((name) => ({ name, ...mp4, data: fixture(`${name}.mp4`) })),
    {
      ...mp4,
      name: 'MP4 with two descriptions',
      Muxer: Mp4Muxer,
      data: fixture('hevc-midstream-description-change.mp4'),
    },
    { name: 'fragmented MP4', ...mp4, data: remux(Mp4Muxer, { fragmented: true }, h264, aac) },
    { name: 'MKV', ...matroska, data: remux(MkvMuxer, {}, h264, aac) },
    { name: 'MKV with HEVC', ...matroska, data: remux(MkvMuxer, {}, hevc, undefined) },
    {
      name: 'live WebM',
      Demuxer: WebMDemuxer,
      Muxer: WebMMuxer,
      data: remux(WebMMuxer, { live: true }, av1, undefined),
    },
  ]
}

/** mulberry32, a small random number generator */
function random(seed: number): (below: number) => number {
  return (below) => {
    seed = (seed + 0x6d2b79f5) | 0
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return Math.floor((((t ^ (t >>> 14)) >>> 0) / 2 ** 32) * below)
  }
}

/** The parts of a file that say how to read it, rather than media data. */
function structure(data: Uint8Array): [start: number, end: number][] {
  if (data[0] === 0x1a)
    return [
      [0, 700],
      [data.length - 300, data.length],
    ]
  return boxes(data)
    .filter(({ type }) => type !== 'mdat' && type !== 'free')
    .map(({ start, end }) => [start, end])
}

const NUMBERS = [0, 1, 2, 0x7f, 0xff, 0xffff, 0x10000, 0x7fffffff, 0x80000000, 0xfffffff0, 0xffffffff]

function mutate(source: Uint8Array, ranges: [number, number][], below: (n: number) => number): Uint8Array {
  let data = Buffer.from(source)
  const position = () => {
    if (below(4) === 0) return below(data.length)
    const [start, end] = ranges[below(ranges.length)]
    return Math.min(start + below(end - start), data.length - 1)
  }
  for (let left = 1 + below(4); left > 0 && data.length > 16; left--) {
    const at = position()
    const length = Math.min(1 + below(32), data.length - at)
    switch (below(8)) {
      case 0:
        data = data.subarray(0, at + 1)
        break
      case 1:
        data = Buffer.concat([data.subarray(0, at), data.subarray(at + length)])
        break
      case 2: {
        const copy = data.subarray(at, at + length)
        data = Buffer.concat([data.subarray(0, at), copy, data.subarray(at)])
        break
      }
      case 3:
        data.copyWithin(at, position(), position())
        break
      case 4:
      case 5:
        if (at + 4 <= data.length) data.writeUInt32BE(NUMBERS[below(NUMBERS.length)], at)
        break
      default:
        data[at] = below(256)
    }
  }
  return data
}

/** Do everything a program may do with a file. Returns the first error. */
async function use({ Demuxer, Muxer }: Sample, data: Uint8Array): Promise<Error | undefined> {
  const demuxer = new Demuxer({ error: () => {} })
  const read: Demuxed = { tracks: [], duration: null, videoConfig: null, audioConfig: null, video: [], audio: [] }
  let failure: Error | undefined
  const attempt = async (action: () => void | Promise<void>) => {
    try {
      await action()
    } catch (error) {
      failure ??= error as Error
    }
  }
  const iterate = async () => {
    let count = 0
    for await (const { videoChunk, audioChunk } of demuxer) {
      if (videoChunk) read.video.push(videoChunk)
      if (audioChunk) read.audio.push(audioChunk)
      if (++count === 200) break
    }
  }
  try {
    await demuxer.loadBuffer(data)
  } catch (error) {
    demuxer.close()
    return error as Error
  }
  read.tracks = demuxer.tracks
  read.duration = demuxer.duration
  read.videoConfig = demuxer.videoDecoderConfig
  read.audioConfig = demuxer.audioDecoderConfig
  await attempt(iterate)
  // Damaged files can claim a duration that no integer holds exactly, and seek() refuses it
  const middle = Math.min((read.duration ?? 0) / 2, Number.MAX_SAFE_INTEGER)
  for (const time of [0, middle, Number.MAX_SAFE_INTEGER, -1]) {
    await attempt(async () => {
      demuxer.seek(Math.trunc(time))
      await iterate()
    })
  }
  demuxer.close()
  for (const chunk of [...read.video, ...read.audio]) {
    if (!Number.isFinite(chunk.timestamp) || chunk.byteLength > data.length) {
      throw new RangeError(`Chunk at ${chunk.timestamp} of ${chunk.byteLength} bytes`)
    }
  }
  await attempt(() => void remux(Muxer, {}, read, read))
  return failure
}

test('mutated files give chunks or an error', async (t) => {
  const rounds = Number(process.env.MUTATION_ROUNDS ?? 150)
  const below = random(Number(process.env.MUTATION_SEED ?? 1))
  const errors = new Map<string, number>()
  for (const sample of await samples()) {
    const { video, audio } = await demuxAll(sample.Demuxer, sample.data)
    t.true(video.length + audio.length > 1, sample.name)
    const ranges = structure(sample.data)
    for (let i = 0; i < rounds; i++) {
      const error = await use(sample, mutate(sample.data, ranges, below))
      if (!error) continue
      t.is((error as Error & { code?: string }).code, 'GenericFailure', `${sample.name} #${i}: ${error.stack}`)
      errors.set(error.message, (errors.get(error.message) ?? 0) + 1)
    }
  }
  if (process.env.MUTATION_ROUNDS)
    t.log(
      [...errors]
        .sort((a, b) => b[1] - a[1])
        .map(([m, n]) => `${n}x ${m}`)
        .join('\n'),
    )
  t.true(errors.size > 5)
})

test('files cut short give chunks or an error', async (t) => {
  for (const { name, Demuxer, data } of await samples()) {
    const whole = await demuxAll(Demuxer, data)
    const known = new Set(
      [...whole.video, ...whole.audio].map((chunk) => Buffer.from(chunkData(chunk)).toString('latin1')),
    )
    for (let i = 0; i < 40; i++) {
      const cut = data.subarray(0, Math.floor((data.length * i) / 40))
      const demuxer = new Demuxer({ error: () => {} })
      let count = 0
      try {
        await demuxer.loadBuffer(cut)
        for await (const { videoChunk, audioChunk } of demuxer) {
          const chunk = (videoChunk ?? audioChunk)!
          count++
          // None with its end missing
          t.true(
            known.has(Buffer.from(chunkData(chunk)).toString('latin1')),
            `${name} at ${cut.length}: chunk ${count}`,
          )
        }
      } catch (error) {
        t.is((error as Error & { code?: string }).code, 'GenericFailure', `${name} at ${cut.length}`)
      }
      demuxer.close()
      t.true(count <= whole.video.length + whole.audio.length, `${name} at ${cut.length}`)
    }
  }
})

// Matroska made by hand

const VIDEO_SIZE = element(0xe0, uintElement(0xb0, 64, 2), uintElement(0xba, 48, 2))
const VP8: MatroskaTrack = { number: 1, type: 'video', codec: 'V_VP8', extra: [VIDEO_SIZE] }
/** The start of a VP8 key frame of 64x48 */
const VP8_KEY = Buffer.from([0x10, 0, 0, 0x9d, 1, 0x2a, 64, 0, 48, 0, 0, 0, 0, 0])

test('times beyond 64 bits saturate', async (t) => {
  const times = [
    [0x7fff_ffff_ffff_ffffn, 32_767, 1_000_000],
    [0xffff_ffff_ffff_ffffn, 0, 1_000_000],
    [0x7fff_ffff_ffff_ffffn, 0, 0xffff_ffff],
    [0x0fff_ffff_ffff_ffffn, 0, 0xffff_ffff],
    [1n, -32_768, 0xffff_ffff],
  ] as const
  for (const [cluster, time, scale] of times) {
    const blocks = [{ track: 1, time, data: VP8_KEY }]
    const { video } = await demuxAll(MkvDemuxer, matroska([VP8], [{ time: cluster, blocks }], scale))
    t.is(video.length, 1)
    t.true(Math.abs(video[0].timestamp) <= 2 ** 63, `${cluster} + ${time} at ${scale}`)
  }

  // Ten samples of 2^32 seconds each
  const source = fixture('wpt/h264.mp4')
  const duration = box('stts', Buffer.from([0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 10, 0xff, 0xff, 0xff, 0xff]))
  const mp4 = replaceBox(source, 'moov/trak/mdia/minf/stbl/stts', duration)
  mp4.writeUInt32BE(1, findBox(mp4, 'moov/trak/mdia/mdhd')!.body + 12)
  const { video } = await demuxAll(Mp4Demuxer, mp4)
  t.true(video.length > 0)
  t.true(video.every((chunk) => Number.isFinite(chunk.timestamp)))
})

test('a packet of a track that the file does not declare is skipped', async (t) => {
  const clusters = [1, 9, 1].map((track, i) => ({ time: i * 40, blocks: [{ track, data: VP8_KEY }] }))
  const { tracks, video, audio } = await demuxAll(MkvDemuxer, matroska([VP8], clusters))
  t.is(tracks.length, 1)
  t.deepEqual(
    video.map((chunk) => chunk.timestamp),
    [0, 80_000],
  )
  t.is(audio.length, 0)
})

test('tracks without parameters', async (t) => {
  const file = (track: MatroskaTrack) => matroska([track], [{ time: 0, blocks: [{ track: 1, data: VP8_KEY }] }])

  // The bitstream has the size
  const { videoConfig } = await demuxAll(MkvDemuxer, file({ ...VP8, extra: [] }))
  t.like(videoConfig, { codec: 'vp8', codedWidth: 64, codedHeight: 48 })

  const audio = await demuxAll(MkvDemuxer, file({ number: 1, type: 'audio', codec: 'A_AAC' }))
  t.like(audio.audioConfig, { sampleRate: 0, numberOfChannels: 0 })
  t.is(audio.audio.length, 1)

  const unknown = await demuxAll(MkvDemuxer, file({ number: 1, type: 'video', codec: 'V_NOTHING' }))
  t.deepEqual(unknown.videoConfig, { codec: 'none' })
  t.deepEqual(unknown.tracks, [{ index: 0, trackType: 'video', codec: 'none' }])

  for (const [id, codec] of [
    ['A_AC3', 'ac-3'],
    ['A_EAC3', 'ec-3'],
  ]) {
    const { tracks } = await demuxAll(MkvDemuxer, file({ number: 1, type: 'audio', codec: id }))
    t.like(tracks[0], { trackType: 'audio', codec })
  }

  // Without its avcC, the length of the NAL unit lengths is not known
  const h264: MatroskaTrack = { ...VP8, codec: 'V_MPEG4/ISO/AVC' }
  await t.throwsAsync(demuxAll(MkvDemuxer, file(h264)), { message: /^Failed to open buffer: .*Invalid data/ })

  const mp4 = fixture('wpt/h264.mp4')
  const noTrack = await demuxAll(Mp4Demuxer, replaceBox(mp4, 'moov/trak', box('free')))
  t.deepEqual([noTrack.tracks, noTrack.videoConfig, noTrack.audioConfig, noTrack.video], [[], null, null, []])
  const noEntry = replaceBox(mp4, 'moov/trak/mdia/minf/stbl/stsd', box('stsd', Buffer.alloc(8)))
  await t.throwsAsync(demuxAll(Mp4Demuxer, noEntry), { message: /^Failed to open buffer: .*Invalid data/ })
})

test('MP4 video of a codec that is not supported is no config that throws', async (t) => {
  // FFmpeg leaves the size of MPEG-4 Part 2 to its decoder, which is not asked
  const file = Buffer.from(fixture('wpt/h264.mp4'))
  file.write('mp4v', file.indexOf('avc1', findBox(file, 'moov')!.start), 'latin1')
  const { videoConfig, tracks } = await demuxAll(Mp4Demuxer, file)
  t.deepEqual(Object.keys(videoConfig!), ['codec', 'description'])
  t.deepEqual(Object.keys(tracks[0]).sort(), ['codec', 'duration', 'index', 'trackType'])
  t.false((await VideoDecoder.isConfigSupported(videoConfig!)).supported)
  const error = await new Promise<Error>((resolve) => {
    const decoder = new VideoDecoder({ output: () => t.fail(), error: resolve })
    decoder.configure(videoConfig!)
  })
  t.is(error.name, 'NotSupportedError')
})

test('seek() past the end goes to the last key frame, and back again', async (t) => {
  const start = 5_000_000
  const timestamps = Array.from({ length: 12 }, (_, i) => start + i * FRAME_DURATION)
  const video = await encodeVideo({ codec: 'vp8' }, { timestamps, keyFrames: [0, 4, 8] })
  const audio = await encodeAudio({ codec: 'opus' }, start)
  for (const Muxer of [WebMMuxer, MkvMuxer]) {
    const muxer = new Muxer()
    muxer.addVideoTrack({ codec: 'vp8', width: WIDTH, height: HEIGHT })
    muxer.addAudioTrack({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 2 })
    for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
    for (const { chunk, metadata } of audio) muxer.addAudioChunk(chunk, metadata)
    const demuxer = new MkvDemuxer({ error: () => {} })
    await demuxer.loadBuffer(muxer.finalize())
    muxer.close()
    const found: number[] = []
    // The second one reads what is left in FFmpeg's buffer
    for (const time of [60_000_000, 5_330_000, 0, Number.MAX_SAFE_INTEGER, 5_200_000]) {
      demuxer.seek(time)
      for await (const { videoChunk } of demuxer) {
        if (videoChunk) {
          found.push(videoChunk.timestamp - start)
          break
        }
      }
      // To the end
      for await (const _ of demuxer);
    }
    demuxer.close()
    t.deepEqual(found, [320_000, 320_000, 0, 320_000, 160_000], Muxer.name)
  }
})

test('a stream without packets has nothing to seek to', async (t) => {
  const demuxer = new MkvDemuxer({ error: () => {} })
  await demuxer.loadBuffer(matroska([VP8], [{ time: 0, blocks: [{ track: 9, data: VP8_KEY }] }]))
  t.throws(() => demuxer.seek(0), { message: 'Seek failed: the stream has no key frame to seek to' })
  for await (const _ of demuxer) t.fail()
  demuxer.close()
})

test('close() ends reading, and says so', async (t) => {
  const demuxer = new Mp4Demuxer({ error: () => {} })
  await demuxer.loadBuffer(fixture('wpt/h264.mp4'))
  let count = 0
  const error = await t.throwsAsync(async () => {
    for await (const _ of demuxer) if (++count === 2) demuxer.close()
  })
  t.is(count, 2)
  t.is(error?.message, 'Demuxer is closed')
  await t.throwsAsync(demuxer.demuxAsync(), { message: 'Demuxer is closed' })
})

/**
 * Run a script in a child process, with `demuxer(init)`, a loaded Mp4Demuxer of
 * ten chunks. Returns what the script returns, and all that reached
 * 'uncaughtException', where Node.js reports a callback that throws.
 */
function inChild(script: string): { result: unknown; uncaught: string[]; peakMiB: number } {
  // Under Rosetta, macOS keeps freed blocks of 32 KiB to 8 MiB resident if its medium zone is on.
  const env: NodeJS.ProcessEnv = { ...process.env, MallocMediumZone: '0' }
  // CI sets WEBCODECS_LOG. The child runs without it: execFile() ends a child whose log is above 1 MiB.
  delete env.WEBCODECS_LOG
  const source = `
    const { readFileSync } = require('node:fs')
    const lib = require('./index.js')
    const uncaught = []
    process.on('uncaughtException', (error) => uncaught.push(error.message))
    const file = readFileSync('__test__/fixtures/wpt/h264.mp4')
    const demuxer = async (init) => {
      const demuxer = new lib.Mp4Demuxer({ error() {}, ...init })
      await demuxer.loadBuffer(file)
      return demuxer
    }
    const messageOf = (promise) => promise.then(() => 'resolved', (error) => error.message)
    ;(async () => {
      const result = await (async () => { ${script} })()
      await new Promise((resolve) => setImmediate(resolve))
      const peakMiB = process.resourceUsage().maxRSS / 1024
      process.stdout.write(JSON.stringify({ result, uncaught, peakMiB }))
    })()`
  return JSON.parse(
    execFileSync(process.execPath, ['--expose-gc', '-e', source], { env, timeout: 240_000, encoding: 'utf8' }),
  )
}

test('an output callback that throws stops demuxing with an error', (t) => {
  const { result, uncaught } = inChild(`
    let calls = 0
    const errors = []
    const d = await demuxer({
      videoOutput() { calls++; if (calls === 3) throw new Error('mine') },
      error(error) { errors.push(error.message); throw new Error('also mine') },
    })
    const first = await messageOf(d.demuxAsync())
    const state = d.state
    const second = await messageOf(d.demuxAsync())
    d.close()
    return { first, state, second, errors, calls }
  `)
  const message = 'Video output callback failed: it threw an exception'
  // The chunk that the callback was given is gone, the others are not
  t.deepEqual(result, { first: message, state: 'ready', second: 'resolved', errors: [message], calls: 10 })
  t.deepEqual(uncaught, ['mine', 'also mine'])
})

// A named pipe holds the load back for as long as the test wants
const testPipe = process.platform === 'win32' ? test.skip : test
testPipe('a slow load does not block the JS thread, and close() cancels it', (t) => {
  const directory = mkdtempSync(path.join(tmpdir(), 'webcodecs-pipe-'))
  const [pipe, file] = ['pipe.mkv', 'file.mkv'].map((name) => path.join(directory, name))
  writeFileSync(file, matroska([VP8], [{ time: 0, blocks: [{ track: 1, data: VP8_KEY }] }]))
  execFileSync('mkfifo', [pipe])
  try {
    const { result } = inChild(`
      const { spawn } = require('node:child_process')
      const outcomes = []
      for (const cancel of [false, true]) {
        const d = new lib.MkvDemuxer({ error() {} })
        const loading = messageOf(d.load(${JSON.stringify(pipe)}))
        const seen = [d.state, d.tracks.length]
        if (cancel) d.close()
        spawn('sh', ['-c', 'cat "$0" > "$1"', ${JSON.stringify(file)}, ${JSON.stringify(pipe)}])
        seen.push(await loading, d.state, d.tracks.length)
        outcomes.push(seen)
        d.close()
      }
      return outcomes
    `)
    t.deepEqual(result, [
      ['unloaded', 0, 'resolved', 'ready', 1],
      ['unloaded', 0, 'Demuxer was closed before it finished loading', 'closed', 0],
    ])
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
})

test('callbacks may call any method of their demuxer', (t) => {
  const { result, uncaught } = inChild(`
    const outcomes = {}
    const call = (d, name, ...args) => { try { d[name](...args); return 'done' } catch (error) { return error.message } }
    for (const [name, ...args] of [['seek', 0], ['demux', 1], ['selectVideoTrack', 0], ['close']]) {
      const seen = []
      const d = await demuxer({ videoOutput() { seen.push(call(d, name, ...args)) } })
      seen.push(await messageOf(d.demuxAsync(2)), d.state)
      outcomes[name] = seen
      d.close()
    }
    return outcomes
  `)
  const seek = 'Cannot seek while a callback demux operation is in progress'
  const demux = 'A demux operation is already in progress'
  t.deepEqual(result, {
    seek: [seek, seek, 'resolved', 'ready'],
    demux: [demux, demux, 'resolved', 'ready'],
    selectVideoTrack: ['done', 'done', 'resolved', 'ready'],
    close: ['done', 'resolved', 'closed'],
  })
  t.deepEqual(uncaught, [])
})

test('a closed demuxer leaves no memory behind', (t) => {
  const { result } = inChild(`
    const rss = async () => {
      // Finalizers run between tasks
      for (let i = 0; i < 4; i++) { gc(); await new Promise((resolve) => setTimeout(resolve, 10)) }
      return process.memoryUsage().rss / 1024 / 1024
    }
    // A callback that holds its demuxer, and 100 KiB more
    const one = async () => {
      const held = [new Uint8Array(100 * 1024).fill(1)]
      const init = { error: () => held }
      held.push(init, await demuxer(init))
      held[2].close()
    }
    const load = async (count) => { for (let i = 0; i < count; i++) await one() }
    // As many as below, or a heap that is still growing to its working size counts as a leak
    await load(3000)
    const before = await rss()
    await load(3000)
    return await rss() - before
  `)
  // The read buffers alone are 94 MiB, and what the callbacks hold 290 MiB
  // AddressSanitizer keeps freed blocks for some time, so there the process grows less evenly
  t.true((result as number) < (underAsan ? 90 : 47), `${String(result)} MiB`)
})

test('a file of many tracks needs no decoder for each', async (t) => {
  const directory = mkdtempSync(path.join(tmpdir(), 'webcodecs-tracks-'))
  const size = { width: 1920, height: 1080 }
  try {
    for (const codec of ['avc1.640028', 'av01.0.08M.08']) {
      const muxer = new Mp4Muxer()
      muxer.addVideoTrack({ codec, ...size })
      const video = await encodeVideo({ codec, ...size, latencyMode: 'realtime' }, { timestamps: [0] })
      for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
      const source = Buffer.from(muxer.finalize())
      muxer.close()

      // The same track, a hundred times
      const [track, header] = ['moov/trak', 'moov/mvhd'].map((name) => {
        const { start, end } = findBox(source, name)!
        return source.subarray(start, end)
      })
      const file = path.join(directory, 'tracks.mp4')
      writeFileSync(file, replaceBox(source, 'moov', box('moov', header, ...Array(100).fill(track))))
      const { result, peakMiB } = inChild(`
        const before = process.resourceUsage().maxRSS / 1024
        const d = new lib.Mp4Demuxer({ error() {} })
        await d.load(${JSON.stringify(file)})
        const { tracks, videoDecoderConfig: { codec, codedWidth, codedHeight, description } } = d
        let chunks = 0
        for await (const _ of d) chunks++
        return { before, seen: [tracks.length, codec, codedWidth, codedHeight, description.length > 0, chunks] }
      `)
      const { before, seen } = result as { before: number; seen: unknown[] }
      t.deepEqual(seen, [100, codec, 1920, 1080, true, 1])
      // Several times that with a decoder for each track
      t.true(peakMiB - before < 200, `${codec}: ${peakMiB - before} MiB`)
    }
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
})

// Without the patches, FFmpeg takes a minute or more for each of these, or a gigabyte
const testSmallMatroska = limitsMatroska() ? test : test.skip
testSmallMatroska('a small Matroska file does not take minutes or gigabytes', (t) => {
  // Tags in each other. All that is in one with a language and TagDefault was kept twice.
  let tag: Buffer = Buffer.alloc(0)
  for (let i = 0; i < 12; i++) {
    const [name, language, value] = [`${i}`, 'eng', 'value'].map((text) => Buffer.from(text))
    const own = [element(0x45a3, name), element(0x447a, language), uintElement(0x4484, 1), element(0x4487, value)]
    tag = element(0x67c8, ...own, tag)
  }
  // From the end of the file to its start
  const cue = Buffer.from([0xbb, 0x8e, 0xb3, 0x84, 0, 0, 0, 0, 0xb7, 0x86, 0xf7, 0x81, 1, 0xf1, 0x81, 0])
  const cues = Buffer.alloc(500_000 * cue.length, cue)
  for (let i = 0; i < 500_000; i++) cues.writeUInt32BE(500_000 - i, i * cue.length + 4)
  // Each of the 256 laces gets the 4 MB that are added to their block
  const laces = element(0xa1, Buffer.from([0x81, 0, 0, 0x04, 255]), Buffer.alloc(256))
  const addition = element(0x75a1, element(0xa6, element(0xa5, Buffer.alloc(4 << 20))))

  const video: MatroskaTrack = { number: 1, type: 'video', codec: 'V_VP8' }
  const blocks = [{ track: 1, data: Buffer.from([0x10, 2, 0, 0x9d, 1, 0x2a, 64, 0, 64, 0, 0, 0, 0, 0]) }]
  const withHeader = (extra: Buffer) => matroska([video], [{ time: 0, blocks }], undefined, extra)
  const files = {
    tags: withHeader(element(0x1254c367, element(0x7373, tag))),
    cues: withHeader(element(0x1c53bb6b, cues)),
    laces: matroska(
      [video],
      [
        { time: 0, blocks },
        { time: 1, extra: element(0xa0, laces, addition), blocks: [] },
        { time: 2, blocks },
      ],
    ),
  }

  const directory = mkdtempSync(path.join(tmpdir(), 'webcodecs-small-'))
  try {
    for (const [name, data] of Object.entries(files)) {
      const file = path.join(directory, `${name}.mkv`)
      writeFileSync(file, data)
      const { result, peakMiB } = inChild(`
        const before = process.resourceUsage().maxRSS / 1024
        const start = performance.now()
        const d = new lib.MkvDemuxer({ error() {} })
        await d.load(${JSON.stringify(file)})
        let chunks = 0
        const ended = await messageOf((async () => { for await (const _ of d) chunks++ })())
        return { before, seconds: (performance.now() - start) / 1000, chunks, ended }
      `)
      const { before, seconds, chunks, ended } = result as Record<string, unknown>
      // FFmpeg gives up on a block after 16 MB. That costs the rest of its cluster, not of the file.
      t.deepEqual([chunks, ended], [name === 'laces' ? 6 : 1, 'resolved'], name)
      t.true((seconds as number) < 20, `${name}: ${String(seconds)} s`)
      t.true(peakMiB - (before as number) < 400, `${name}: ${peakMiB - (before as number)} MiB`)
    }
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
})
