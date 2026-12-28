/**
 * When a file, its tracks and its chunks end, as the demuxers tell it.
 */

import { execFileSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { open, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { setTimeout } from 'node:timers/promises'

import test, { type ExecutionContext } from 'ava'

import { EncodedAudioChunk, EncodedVideoChunk, MkvDemuxer, MkvMuxer, Mp4Demuxer, Mp4Muxer } from '../index.js'
import {
  box,
  boxes,
  chunkData,
  type Demuxed,
  demuxAll,
  element,
  findBox,
  matroska,
  type MatroskaTrack,
  replaceBox,
  uintElement,
} from './helpers/containers.js'
import { underAsan } from './helpers/asan.js'
import { splitNalUnits } from './helpers/bitstream.js'
import { h264Stream, silentAvcc } from './helpers/h264-stream.js'
import { type EncodedAudio, encodeAudio, type EncodedVideo, encodeVideo, HEIGHT, WIDTH } from './helpers/media.js'

const fixture = (name: string) => readFileSync(join(import.meta.dirname, 'fixtures', name))

const H264 = 'avc1.42001E'
const HEVC = 'hvc1.1.6.L93.B0'
const AAC = 'mp4a.40.2'
const MP4_LAYOUTS = { plain: {}, 'fast start': { fastStart: true }, fragmented: { fragmented: true } }

/** Give the chunks other times. The last one lasts until `end`. */
function retimed(video: EncodedVideo, times: number[], end?: number): EncodedVideo {
  return times.map((timestamp, i) => {
    const { chunk, metadata } = video[i]
    const next = times[i + 1] ?? end
    const duration = end === undefined ? undefined : next - timestamp
    const data = chunkData(chunk)
    return { chunk: new EncodedVideoChunk({ type: chunk.type, timestamp, duration, data }), metadata }
  })
}

/** Audio of a duration, made of the same chunks again and again. */
function repeated(audio: EncodedAudio, start: number, duration: number): EncodedAudio {
  const each = audio[0].chunk.duration!
  return Array.from({ length: Math.round(duration / each) }, (_, i) => {
    const { chunk } = audio[i % audio.length]
    const timestamp = start + i * each
    const data = chunkData(chunk)
    return {
      chunk: new EncodedAudioChunk({ type: 'key', timestamp, duration: each, data }),
      metadata: audio[i % audio.length].metadata,
    }
  })
}

function mux(muxer: Mp4Muxer | MkvMuxer, { video, audio }: { video?: EncodedVideo; audio?: EncodedAudio }): Uint8Array {
  if (video) {
    muxer.addVideoTrack({ codec: video[0].metadata!.decoderConfig!.codec, width: WIDTH, height: HEIGHT })
  }
  if (audio) {
    const { codec, sampleRate, numberOfChannels } = audio[0].metadata!.decoderConfig!
    muxer.addAudioTrack({ codec, sampleRate, numberOfChannels })
  }
  // The chunks come in the order of time
  let next = 0
  for (const { chunk, metadata } of video ?? []) {
    for (; audio && next < audio.length && audio[next].chunk.timestamp < chunk.timestamp; next++) {
      muxer.addAudioChunk(audio[next].chunk, audio[next].metadata)
    }
    muxer.addVideoChunk(chunk, metadata)
  }
  for (const { chunk, metadata } of audio?.slice(next) ?? []) muxer.addAudioChunk(chunk, metadata)
  const file = muxer.finalize()
  muxer.close()
  return file
}

const trackEnd = ({ tracks }: Demuxed, type: string) => tracks.find(({ trackType }) => trackType === type)!.duration
const lastEnd = (chunks: { timestamp: number; duration: number | null }[]) =>
  Math.max(...chunks.map(({ timestamp, duration }) => timestamp + duration!))
const isClose = (found: number | null | undefined, expected: number, within = 1100) =>
  typeof found === 'number' && Math.abs(found - expected) <= within

for (const [name, options] of Object.entries(MP4_LAYOUTS)) {
  test(`${name} MP4: a track ends when its last picture does, however long that one is`, async (t) => {
    const video = await encodeVideo({ codec: H264 })
    const audio = await encodeAudio({ codec: 'opus' })
    for (const start of [0, 50_000, 2_500_000]) {
      for (const last of [10_000, 40_000, 100_000, 5_000_000]) {
        const times = video.map((_, i) => start + i * 40_000)
        const end = times.at(-1)! + last
        const pictures = retimed(video, times, end)
        for (const sound of [undefined, repeated(audio, 0, 1_000_000)]) {
          const result = await demuxAll(Mp4Demuxer, mux(new Mp4Muxer(options), { video: pictures, audio: sound }))
          const message = `from ${start}, last ${last}, ${sound ? 'with' : 'without'} audio`
          t.true(isClose(trackEnd(result, 'video'), end), `${message}: ${trackEnd(result, 'video')}, not ${end}`)
          const longest = Math.max(end, sound ? lastEnd(result.audio) : 0)
          t.true(isClose(result.duration, longest), `${message}: file ${result.duration}, not ${longest}`)
        }
      }
    }
  })

  test(`${name} MP4: the tracks and the file end with their chunks, whatever starts first`, async (t) => {
    const pictures = await encodeVideo(
      { codec: H264 },
      { timestamps: Array.from({ length: 50 }, (_, i) => i * 40_000) },
    )
    const video = (start: number) =>
      retimed(
        pictures,
        pictures.map((_, i) => start + i * 40_000),
        start + 2_000_000,
      )
    const [aac, opus] = await Promise.all([encodeAudio({ codec: AAC }), encodeAudio({ codec: 'opus' })])
    for (const [message, media] of Object.entries({
      'both from zero': { video: video(0), audio: repeated(aac, 0, 2_000_000) },
      'late audio': { video: video(0), audio: repeated(aac, 1_500_000, 2_000_000) },
      'late video': { video: video(1_500_000), audio: repeated(aac, 0, 2_000_000) },
      // To learn about the tracks, FFmpeg reads 5 s of the file
      'much later audio': { video: video(0), audio: repeated(aac, 30_000_000, 2_000_000) },
      'much later video': { video: video(8_000_000), audio: repeated(aac, 0, 9_000_000) },
      'only late audio': { audio: repeated(opus, 1_500_000, 2_000_000) },
      // As an encoder gives it, whose first samples are not to be heard
      'audio with a delay': { audio: aac },
      'audio with a delay and video': { video: video(0), audio: repeated(aac, -21_333, 3_000_000) },
    })) {
      const file = mux(new Mp4Muxer(options), media)
      checkEnds(t, await demuxAll(Mp4Demuxer, file), message)
      if (name === 'fragmented') checkEnds(t, await demuxAll(Mp4Demuxer, withIndex(file)), `${message}, with an index`)
    }
  })
}

/** The tracks and the file have to end with their last chunk. */
function checkEnds(t: ExecutionContext, result: Demuxed, message: string): void {
  const ends = (['video', 'audio'] as const).map((type) => {
    if (result[type].length === 0) return 0
    const end = lastEnd(result[type])
    t.true(isClose(trackEnd(result, type), end), `${message}: ${type} ${trackEnd(result, type)}, not ${end}`)
    return end
  })
  const end = Math.max(...ends)
  t.true(isClose(result.duration, end), `${message}: file ${result.duration}, not ${end}`)
}

/** The start and the fragments of a file */
function fragmentsOf(file: Uint8Array): [Uint8Array, Uint8Array[]] {
  const starts = boxes(file)
    .filter(({ type }) => type === 'moof')
    .map(({ start }) => start)
  return [file.subarray(0, starts[0]), starts.map((start, i) => file.subarray(start, starts[i + 1]))]
}

/** An index of these fragments, for the first track. The times are in milliseconds. */
function indexOf(fragments: Uint8Array[], { distance = 0n, start = 0n, duration = 400 } = {}): Buffer {
  const index = Buffer.alloc(32 + 12 * fragments.length)
  index[0] = 1
  index.writeUInt32BE(1, 4)
  index.writeUInt32BE(1000, 8)
  index.writeBigUInt64BE(start, 12)
  index.writeBigUInt64BE(distance, 20)
  index.writeUInt16BE(fragments.length, 30)
  for (const [i, { length }] of fragments.entries()) {
    index.writeUInt32BE(length, 32 + 12 * i)
    index.writeUInt32BE(duration, 36 + 12 * i)
  }
  return box('sidx', index)
}

function withIndex(file: Uint8Array, distance = 0n): Buffer {
  const [start, fragments] = fragmentsOf(file)
  return Buffer.concat([start, indexOf(fragments, { distance }), ...fragments])
}

test('MP4: a damaged index does not keep a file from being read', async (t) => {
  const file = mux(new Mp4Muxer({ fragmented: true }), {
    video: await encodeVideo({ codec: H264 }),
    audio: await encodeAudio({ codec: 'opus' }),
  })
  const directory = mkdtempSync(join(tmpdir(), 'webcodecs-'))
  try {
    const path = join(directory, 'index.mp4')
    for (const distance of [100n, 1n << 40n, 1n << 61n, (1n << 64n) - 1n]) {
      const damaged = withIndex(file, distance)
      writeFileSync(path, damaged)
      // An operating system refuses positions that a buffer does not mind
      for (const source of [path, damaged]) checkEnds(t, await demuxAll(Mp4Demuxer, source), `${distance}`)
    }
  } finally {
    rmSync(directory, { recursive: true })
  }
})

test('MP4: damage in the header does not hide what is right', async (t) => {
  const video = await encodeVideo({ codec: H264 })
  const file = mux(new Mp4Muxer(), {
    video: retimed(
      video,
      video.map((_, i) => 80_000 + i * 40_000),
      80_000 + video.length * 40_000,
    ),
    audio: repeated(await encodeAudio({ codec: 'opus' }), 0, 1_000_000),
  })
  // Bytes that belong to nothing, at the end of the first track or of its edit list
  for (const path of ['moov/trak', 'moov/trak/edts']) {
    const size = readBox(file, path)
    const longer = box(path.split('/').at(-1)!, size.subarray(8), Buffer.alloc(4))
    checkEnds(t, await demuxAll(Mp4Demuxer, replaceBox(file, path, longer)), path)
  }
  // An edit of 200 s in 1 s of pictures that are reordered
  const long = Buffer.from(fixture('wpt/h264_sei.mp4'))
  const { body } = findBox(long, 'moov/trak/edts/elst')!
  t.is(long.readUInt32BE(body + 8), 1000)
  long.writeUInt32BE(200_000, body + 8)
  checkEnds(t, await demuxAll(Mp4Demuxer, long), 'a long edit')
})

test('MP4: pictures that are shown before the first key frame do not make the track longer', async (t) => {
  const video = await encodeVideo({ codec: H264 })
  // The start of an open GOP
  const times = [66_733, 0, 33_366, 166_833, 100_100, 133_466]
  // It announces how far they are reordered
  const { description } = (await demuxAll(Mp4Demuxer, fixture('wpt/h264_sei.mp4'))).videoConfig!
  const muxer = new Mp4Muxer()
  muxer.addVideoTrack({ codec: H264, width: WIDTH, height: HEIGHT, description })
  for (const [i, timestamp] of times.entries()) {
    const { type } = video[i].chunk
    const data = chunkData(video[i].chunk)
    muxer.addVideoChunk(new EncodedVideoChunk({ type, timestamp, duration: 33_367, data }))
  }
  const result = await demuxAll(Mp4Demuxer, muxer.finalize())
  muxer.close()
  t.true(result.video.every(({ timestamp }, i) => Math.abs(timestamp - times[i]) <= 100))
  t.true(isClose(trackEnd(result, 'video'), 200_200), `${trackEnd(result, 'video')}`)
  t.true(isClose(result.duration, 200_200), `${result.duration}`)
})

test('MP4: a track that an edit list cuts ends there', async (t) => {
  const video = retimed(
    await encodeVideo({ codec: H264 }),
    Array.from({ length: 12 }, (_, i) => i * 40_000),
    480_000,
  )
  const file = mux(new Mp4Muxer(), { video })
  const { body } = findBox(file, 'moov/mvhd')!
  const perSecond = Buffer.from(file).readUInt32BE(body + 12)
  // Nothing for 2 s, and then the first 0.2 s
  const edits = Buffer.alloc(8 + 2 * 12)
  edits.writeUInt32BE(2, 4)
  for (const [i, [seconds, start]] of [
    [2, -1],
    [0.2, 0],
  ].entries()) {
    edits.writeUInt32BE(seconds * perSecond, 8 + 12 * i)
    edits.writeInt32BE(start, 12 + 12 * i)
    edits.writeUInt32BE(0x1_0000, 16 + 12 * i)
  }
  const list = box('edts', box('elst', edits))
  const cut = findBox(file, 'moov/trak/edts')
    ? replaceBox(file, 'moov/trak/edts', list)
    : replaceBox(file, 'moov/trak/mdia', Buffer.concat([list, readBox(file, 'moov/trak/mdia')]))
  const result = await demuxAll(Mp4Demuxer, cut)
  t.true(isClose(result.video[0].timestamp, 2_000_000), `${result.video[0].timestamp}`)
  t.true(isClose(trackEnd(result, 'video'), 2_200_000), `${trackEnd(result, 'video')}`)
  t.true(isClose(result.duration, 2_200_000), `${result.duration}`)
})

function readBox(file: Uint8Array, path: string): Uint8Array {
  const { start, end } = findBox(file, path)!
  return file.subarray(start, end)
}

const testPipe = process.platform === 'win32' ? test.skip : test

testPipe('MP4: the duration from a pipe is that of the header, and that of fragments is left out', async (t) => {
  const pictures = await encodeVideo({ codec: H264 })
  const video = (start: number) =>
    retimed(
      pictures,
      pictures.map((_, i) => start + i * 40_000),
      start + 480_000,
    )
  const directory = mkdtempSync(join(tmpdir(), 'webcodecs-'))
  try {
    const whole = mux(new Mp4Muxer({ fastStart: true }), { video: video(0) })
    // Says that there can be fragments after the samples of the header
    const { start, end } = findBox(whole, 'moov/udta')!
    const goesOn = replaceBox(whole, 'moov/udta', box('mvex', box('free', Buffer.alloc(end - start - 16))))
    for (const [name, file, expected] of [
      ['whole', whole, 480_000],
      ['late', mux(new Mp4Muxer({ fastStart: true }), { video: video(2_500_000) }), 2_980_000],
      ['fragmented', mux(new Mp4Muxer({ fragmented: true }), { video: video(0) }), null],
      ['maybe more', goesOn, null],
    ] as const) {
      const pipe = join(directory, name)
      execFileSync('mkfifo', [pipe])
      const writing = writeFile(pipe, file)
      const result = await demuxAll(Mp4Demuxer, pipe)
      await writing
      t.is(result.video.length, 12, name)
      t.is(result.duration, expected, name)
      t.is(trackEnd(result, 'video') ?? null, expected, name)
    }
  } finally {
    rmSync(directory, { recursive: true })
  }
})

test('MP4: subtitles and chapters that go on after the media do not count', async (t) => {
  // 1 s of video from FFmpeg, with subtitles until 30 s and chapters until 20 s, as when a file was cut
  const { duration, video } = await demuxAll(Mp4Demuxer, fixture('duration/chapters.mp4'))
  t.is(lastEnd(video), 1_000_000)
  t.is(duration, 1_000_000)
})

test('MP4: chunks of VP9 have the durations of the file', async (t) => {
  // Made with FFmpeg from uneven pictures. It has only the average of their rate for this codec.
  const file = fixture('duration/vp9-uneven.mp4')
  const { body } = findBox(file, 'moov/trak/mdia/minf/stbl/stts')!
  const expected: number[] = []
  for (let i = 0; i < file.readUInt32BE(body + 4); i++) {
    const [count, duration] = [8, 12].map((at) => file.readUInt32BE(body + at + 8 * i))
    // In milliseconds
    expected.push(...Array.from({ length: count }, () => duration * 1000))
  }
  t.true(new Set(expected).size > 3)
  // The same pictures in three fragments, each with an index of its own
  const segments = fixture('duration/vp9-dash.mp4')
  // With something at the end, no index ends where the file does. FFmpeg reads all fragments first then.
  const goesOn = Buffer.concat([segments, box('free', Buffer.alloc(8))])
  for (const [name, source] of Object.entries({ file, segments, goesOn })) {
    const { video } = await demuxAll(Mp4Demuxer, source)
    t.deepEqual(
      video.map(({ duration }) => duration),
      expected,
      name,
    )
  }
})

test('MP4: chunks of VP9 have the same durations after a seek', async (t) => {
  // Made with FFmpeg: 2 pictures per second in fragments of 2 s, with an index. FFmpeg reads a fragment when
  // it gets there, so the next picture that it knows can be that of a later one.
  const chunks: EncodedVideoChunk[] = []
  const demuxer = new Mp4Demuxer({ videoOutput: (chunk) => void chunks.push(chunk), error: (e) => t.fail(e.message) })
  await demuxer.loadBuffer(fixture('duration/vp9-index.mp4'))
  t.is(demuxer.duration, 30_000_000)
  for (const time of [20_000_000, 9_000_000]) {
    demuxer.seek(time)
    await demuxer.demuxAsync(3)
  }
  demuxer.seek(0)
  chunks.length = 0
  await demuxer.demuxAsync()
  t.is(chunks.length, 60)
  t.deepEqual([...new Set(chunks.map(({ duration }) => duration))], [500_000])
  demuxer.close()
})

test('MP4: chunks of VP9 have the durations of the file when each fragment has an index', async (t) => {
  // As the segments of DASH, one after the other
  const file = fixture('duration/vp9-index.mp4')
  const [start, fragments] = fragmentsOf(file.subarray(0, findBox(file, 'mfra')!.start))
  const header = start.subarray(0, findBox(file, 'sidx')!.start)
  const segments = fragments.flatMap((fragment, i) => [
    indexOf([fragment], { start: BigInt(i) * 2000n, duration: 2000 }),
    fragment,
  ])
  const { video, duration } = await demuxAll(Mp4Demuxer, Buffer.concat([header, ...segments]))
  t.is(duration, 30_000_000)
  t.is(video.length, 60)
  t.deepEqual([...new Set(video.map(({ duration }) => duration))], [500_000])
})

test('Matroska: the file has a duration, and a track none', async (t) => {
  const video = await encodeVideo({ codec: H264 }, { timestamps: [0, 40_000], keyFrames: [0, 1] })
  const audio = await encodeAudio({ codec: 'opus' })
  // Too few pictures for FFmpeg to learn when the track starts
  for (const [times, end, audioStart] of [
    [[500_000, 5_500_000], 6_000_000, 500_000],
    [[0], 33_000, 0],
  ] as const) {
    const pictures = retimed(video, [...times], end)
    const sound = repeated(audio, audioStart, Math.max(end - audioStart, 1_000_000))
    const result = await demuxAll(MkvDemuxer, mux(new MkvMuxer(), { video: pictures, audio: sound }))
    t.deepEqual(
      result.tracks.map(({ duration }) => duration ?? null),
      [null, null],
    )
    // It counts the delay of Opus of 6.5 ms, which the timestamps leave out
    const longest = Math.max(end, lastEnd(result.audio))
    t.true(isClose(result.duration, longest, 7600), `${result.duration}, not ${longest}`)
  }
})

for (const codec of [H264, 'hvc1.1.6.L93.B0']) {
  test(`Matroska: chunks of ${codec} without durations only get them if they come at an even rate`, async (t) => {
    // It names 25 pictures per second. The pictures come at that rate, and then at any.
    const even = Array.from({ length: 30 }, (_, i) => i * 40_000)
    const uneven = even.map((time, i) => time + Math.floor(i / 3) * 160_000)
    const video = await encodeVideo({ codec, framerate: 25, latencyMode: 'realtime' }, { timestamps: even })
    for (const [times, expected] of [
      [even, 40_000],
      [uneven, null],
    ] as const) {
      const file = mux(new MkvMuxer(), { video: retimed(video, [...times]) })
      const { video: found } = await demuxAll(MkvDemuxer, file)
      t.deepEqual(
        found.map(({ timestamp }) => timestamp),
        times,
      )
      const durations = new Set(found.map(({ duration }) => duration))
      t.deepEqual([...durations], [expected])
    }
  })
}

// The bitstream of VP8 names no rate
for (const codec of [H264, 'vp8']) {
  test(`Matroska: a chunk of ${codec} has the same duration however it is read`, async (t) => {
    // One picture is missing near the end
    const times = Array.from({ length: 80 }, (_, i) => (i < 70 ? i : i + 1) * 40_000)
    const even = times.map((_, i) => i * 40_000)
    const video = await encodeVideo(
      { codec, framerate: 25, latencyMode: 'realtime' },
      { timestamps: even, keyFrames: [0, 40] },
    )
    let durations: (number | null)[] = []
    const demuxer = new MkvDemuxer({
      videoOutput: ({ duration }) => void durations.push(duration),
      error: (e) => t.fail(e.message),
    })
    await demuxer.loadBuffer(mux(new MkvMuxer(), { video: retimed(video, times) }))
    await demuxer.demuxAsync()
    t.deepEqual(
      durations,
      times.map(() => 40_000),
    )
    for (const count of [undefined, 1, 7]) {
      durations = []
      demuxer.seek(0)
      while (demuxer.state !== 'ended') await demuxer.demuxAsync(count)
      t.deepEqual(
        durations,
        times.map(() => 40_000),
        `${count} at once`,
      )
    }
    demuxer.close()
  })
}

for (const codec of [H264, HEVC]) {
  testPipe(`Matroska: chunks of ${codec} have durations if they come at an even rate`, async (t) => {
    const video = await encodeVideo(
      { codec, framerate: 25, latencyMode: 'realtime' },
      { timestamps: Array.from({ length: 60 }, (_, i) => i * 40_000) },
    )
    const opus = await encodeAudio({ codec: 'opus' })
    const audio = repeated(opus, 0, 1_500_000)
    const speech = repeated(opus, 0, 10_000_000)
    const at = (time: (i: number) => number) =>
      retimed(
        video,
        video.map((_, i) => time(i)),
      )
    const directory = mkdtempSync(join(tmpdir(), 'webcodecs-'))
    try {
      for (const [name, media, expected] of [
        ['even', { video: at((i) => i * 40_000) }, 40_000],
        ['slower', { video: at((i) => i * 100_000) }, 100_000],
        ['uneven', { video: at((i) => i * 70_000 + ((i * 7) % 5) * 10_000) }, null],
        // More packets of audio than are needed of the video
        ['late', { video: at((i) => 1_000_000 + i * 40_000), audio }, 40_000],
        ['late and slower', { video: at((i) => 1_000_000 + i * 100_000), audio }, 100_000],
        // FFmpeg stops to look after 5 s, with only a few pictures or without any
        ['slides', { video: at((i) => i * 1_000_000 + (i % 3) * 200_000), audio: speech }, null],
        ['much later', { video: at((i) => 6_000_000 + i * 100_000), audio: speech }, 100_000],
      ] as const) {
        const file = mux(new MkvMuxer(), media)
        const pipe = join(directory, name)
        execFileSync('mkfifo', [pipe])
        const writing = writeFile(pipe, file)
        for (const source of [pipe, file]) {
          const result = await demuxAll(MkvDemuxer, source)
          const durations = new Set(result.video.map(({ duration }) => duration))
          t.is(result.video.length, 60)
          // More is not read of a pipe, which can pause there
          const isUnknown = source === pipe && name === 'much later'
          t.deepEqual([...durations], [isUnknown ? null : expected], `${name}, ${source === pipe ? 'pipe' : 'buffer'}`)
        }
        await writing
      }
    } finally {
      rmSync(directory, { recursive: true })
    }
  })
}

testPipe('Matroska: load() does not wait for more of a pipe than FFmpeg needs', async (t) => {
  // One picture per second, as in a recording of slides
  const times = Array.from({ length: 70 }, (_, i) => i * 1_000_000)
  const video = await encodeVideo({ codec: H264, framerate: 25, latencyMode: 'realtime' }, { timestamps: times })
  const slides = pictures({ codec: 'V_MPEG4/ISO/AVC', video }, every(1000, 70))
  await loadsBefore(t, video, 7, matroskaOf([slides, silence(70_000)]))
  // The other track never comes. FFmpeg waits for 5 s of it, and at least 20 pictures show their distance.
  await loadsBefore(t, video, 21, matroskaOf([slides, silence(0)]))
  const faster = pictures({ codec: 'V_MPEG4/ISO/AVC', video }, every(100, 70))
  await loadsBefore(t, video, 52, matroskaOf([faster, silence(0)]))
  // Nor of a file with other units, where FFmpeg measures the time of all tracks wrong
  await loadsBefore(t, video, 7, matroskaOf([slides, silence(70_000, 100)], 1000))
  await loadsBefore(t, video, 21, matroskaOf([slides, silence(0)], 1000))
})

testPipe('Matroska: load() measures how much HEVC it has seen, and has a limit of packets', async (t) => {
  const times = Array.from({ length: 70 }, (_, i) => i * 200_000)
  const hevc = await encodeVideo({ codec: HEVC, framerate: 5, latencyMode: 'realtime' }, { timestamps: times })
  const slow = pictures({ codec: 'V_MPEGH/ISO/HEVC', video: hevc }, every(200, 70))
  await loadsBefore(t, hevc, 34, matroskaOf([slow, silence(0)]))

  // Of a damaged file, where time does not go on
  const [first, second, third] = await encodedH264
  const still = [first, ...Array.from({ length: 1100 }, () => second), third]
  const track = pictures({ codec: 'V_MPEG4/ISO/AVC', video: still }, every(0, still.length))
  await loadsBefore(t, still, still.length - 1, matroskaOf([track, silence(0)]))

  // One wrong time, or a stream that starts again, only costs the pictures around it
  const long = [first, ...Array.from({ length: 150 }, () => second), third]
  for (const jump of [
    (time: number, i: number) => (i === 30 ? 1_800_000 : time),
    (time: number, i: number) => (i < 30 ? time + 1_800_000 : time),
  ]) {
    const times = long.map((_, i) => ({ time: jump(i * 40, i) }))
    const damaged = { ...pictures({ codec: 'V_MPEG4/ISO/AVC', video: long }, times), keepsOrder: true }
    await loadsBefore(t, long, long.length - 1, matroskaOf([damaged, silence(0)]))
  }
})

/** Load `file` from a pipe that pauses before a picture */
async function loadsBefore(t: ExecutionContext, video: EncodedVideo, picture: number, file: Buffer): Promise<void> {
  const pause = file.indexOf(chunkData(video[picture].chunk))
  t.true(pause > 0)
  const directory = mkdtempSync(join(tmpdir(), 'webcodecs-'))
  try {
    const path = join(directory, 'pipe')
    execFileSync('mkfifo', [path])
    let count = 0
    const demuxer = new MkvDemuxer({ videoOutput: () => void count++, error: (e) => t.fail(e.message) })
    const loading = demuxer.load(path)
    const pipe = await open(path, 'w')
    // Not awaited: load() can end before it has read all of this, and macOS keeps little of the rest
    const start = pipe.writeFile(file.subarray(0, pause))
    const stop = new AbortController()
    const late = setTimeout(20_000, 'waits', { signal: stop.signal }).catch(() => {})
    t.is(await Promise.race([loading, late]), undefined)
    stop.abort()
    const writing = start.then(() => pipe.writeFile(file.subarray(pause))).then(() => pipe.close())
    await loading
    await demuxer.demuxAsync()
    await writing
    t.is(count, video.length)
    demuxer.close()
  } finally {
    rmSync(directory, { recursive: true })
  }
}

interface Track {
  codec: string
  /** Width and height of a video. Without it, this is audio. */
  size?: [number, number]
  description?: Uint8Array
  /** Times and durations are in milliseconds */
  frames: { time: number; duration?: number; data: Uint8Array; isDelta?: boolean }[]
  /** Elements to put into the track entry */
  extra?: Uint8Array[]
  /** The frames are not sorted by time */
  keepsOrder?: boolean
}

/** The first chunks of a video, shown at other times */
function pictures(
  { codec, video, description }: EncodedTrack,
  times: readonly { time: number; duration?: number }[],
): Track {
  const config = video[0].metadata!.decoderConfig!
  description ??= config.description as Uint8Array | undefined
  const frames = times.map((time, i) => {
    const { chunk } = video[i]
    return { ...time, data: chunkData(chunk), isDelta: chunk.type === 'delta' }
  })
  return { codec, size: [config.codedWidth!, config.codedHeight!], description, frames }
}

interface EncodedTrack {
  codec: string
  video: EncodedVideo
  /** Instead of the one of the encoder */
  description?: Uint8Array
}

/** Packets of Opus, which hold nothing */
function silence(until: number, distance = 20): Track {
  const description = Buffer.from('OpusHead\x01\x01\0\0\x80\xbb\0\0\0\0\0', 'latin1')
  // The first byte tells how long the packet is: 2.5 or 20 ms
  const data = Buffer.from([distance < 20 ? 0xe0 : 0xf8, 0xff, 0xfe])
  const frames = every(distance, until / distance).map((time) => ({ ...time, data }))
  return { codec: 'A_OPUS', description, frames }
}

/** A file with a cluster for each frame. FFmpeg's muxer writes no durations without a rate. */
function matroskaOf(tracks: Track[], unitsPerMs = 1): Buffer {
  const entries = tracks.map(({ codec, size, description, extra = [] }, i): MatroskaTrack => ({
    number: i + 1,
    type: size ? 'video' : 'audio',
    codec,
    private: description,
    extra: size ? [...extra, element(0xe0, uintElement(0xb0, size[0]), uintElement(0xba, size[1]))] : extra,
  }))
  const inUnits = (time: number) => Math.round(time * unitsPerMs)
  const clusters = tracks.flatMap(({ frames }, i) =>
    frames.map(({ time, duration, data, isDelta }) => ({
      time: inUnits(time),
      blocks: [{ track: i + 1, data, isDelta, duration: duration && inUnits(duration) }],
    })),
  )
  if (!tracks.some(({ keepsOrder }) => keepsOrder)) clusters.sort((a, b) => a.time - b.time)
  return matroska(entries, clusters, 1_000_000 / unitsPerMs)
}

const every = (distance: number, count: number, start = 0) =>
  Array.from({ length: count }, (_, i) => ({ time: start + i * distance }))

const pictureCount = 90
const encodedH264 = encodeVideo(
  { codec: H264, framerate: 25, latencyMode: 'realtime' },
  { timestamps: Array.from({ length: pictureCount }, (_, i) => i * 40_000), keyFrames: [0, 60] },
)
const encodedVp9 = encodeVideo(
  { codec: 'vp09.00.10.08', framerate: 25, latencyMode: 'realtime' },
  { timestamps: Array.from({ length: pictureCount }, (_, i) => i * 40_000), keyFrames: [0, 60] },
)
/** Every third picture lasts longer than one at the rate that the bitstream names */
const uneven = (start: number) => {
  let time = start
  return Array.from({ length: pictureCount }, (_, i) => {
    const picture = { time, duration: i % 3 === 0 ? 200 : 40 }
    time += picture.duration
    return picture
  })
}

test('Matroska: the durations of the file stay', async (t) => {
  const video = { codec: 'V_MPEG4/ISO/AVC', video: await encodedH264 }
  // FFmpeg has seen no picture after load() when 7 s of audio come first, and load() reads up to 10 s ahead
  for (const start of [0, 7000, 30_000]) {
    const audio = start ? [silence(start)] : []
    const all = uneven(start)
    // The recordings of browsers have only the durations of the last pictures in their clusters
    const some = all.map(({ time, duration }, i) => (i % 5 === 4 ? { time, duration } : { time }))
    for (const [name, times] of Object.entries({ all, some })) {
      for (const unitsPerMs of [1, 1000]) {
        const message = `${name} from ${start} ms, ${unitsPerMs} units`
        const expected = new Map(times.map(({ time, duration = null }) => [time * 1000, duration && duration * 1000]))
        const file = matroskaOf([pictures(video, times), ...audio], unitsPerMs)
        const { video: found } = await demuxAll(MkvDemuxer, file)
        t.deepEqual(new Map(found.map(({ timestamp, duration }) => [timestamp, duration])), expected, message)

        const later: EncodedVideoChunk[] = []
        const demuxer = new MkvDemuxer({
          videoOutput: (chunk) => void later.push(chunk),
          error: (e) => t.fail(e.message),
        })
        await demuxer.loadBuffer(file)
        demuxer.seek(times[60].time * 1000)
        await demuxer.demuxAsync()
        t.is(later.length, 30, message)
        for (const { timestamp, duration } of later) t.is(duration, expected.get(timestamp)!, message)
        demuxer.close()
      }
    }
  }
})

testPipe('Matroska: the durations of the file stay when it comes through a pipe', async (t) => {
  const video = { codec: 'V_MPEG4/ISO/AVC', video: await encodedH264 }
  const directory = mkdtempSync(join(tmpdir(), 'webcodecs-'))
  try {
    for (const start of [0, 7000]) {
      const times = uneven(start)
      const pipe = join(directory, `${start}`)
      execFileSync('mkfifo', [pipe])
      const writing = writeFile(pipe, matroskaOf([pictures(video, times), ...(start ? [silence(start)] : [])]))
      const { video: found } = await demuxAll(MkvDemuxer, pipe)
      await writing
      t.deepEqual(
        found.map(({ duration }) => duration),
        times.map(({ duration }) => duration * 1000),
        `from ${start} ms`,
      )
    }
  } finally {
    rmSync(directory, { recursive: true })
  }
})

test('Matroska: a few pictures only have durations if all of them come at an even rate', async (t) => {
  // Neither bitstream names the rate of these pictures
  for (const [codec, video] of [
    ['V_MPEG4/ISO/AVC', await encodedH264],
    ['V_VP9', await encodedVp9],
  ] as const) {
    for (const [distances, expected] of [
      [Array.from({ length: 4 }, () => 100), 100_000],
      [[42, 41, 42, 42, 41, 42], 42_000],
      [[97, 102, 79, 122, 87, 83, 104, 120, 92], null],
      [[100, 100, 100, 100, 100, 500, 500], null],
      [[2000, ...Array.from({ length: 60 }, () => 100)], null],
      // FFmpeg has read them all
      [[...Array.from({ length: 33 }, () => 100), ...Array.from({ length: 7 }, () => 500)], null],
    ] as const) {
      let time = 0
      const times = [0, ...distances].map((distance) => ({ time: (time += distance) }))
      const { video: found } = await demuxAll(MkvDemuxer, matroskaOf([pictures({ codec, video }, times)]))
      t.is(found.length, times.length)
      t.deepEqual([...new Set(found.map(({ duration }) => duration))], [expected], `${codec}: ${distances.join()}`)
    }
  }
})

test('Matroska: the durations that a file leaves out follow from the others and from the times', async (t) => {
  // Such a track, with the header of Video for Windows, has the times at which its pictures are decoded
  const header = Buffer.alloc(40)
  header.writeUInt32LE(header.length)
  header.writeInt32LE(WIDTH, 4)
  header.writeInt32LE(HEIGHT, 8)
  header.write('VP90', 16, 'latin1')
  const tracks = [
    { codec: 'V_MPEG4/ISO/AVC', video: await encodedH264 },
    { codec: 'V_VP9', video: await encodedVp9 },
    { codec: 'V_MS/VFW/FOURCC', video: await encodedVp9, description: header },
  ]
  for (const start of [0, 7000, 30_000]) {
    const even = every(40, pictureCount, start)
    for (const [name, times] of Object.entries({
      none: even,
      first: even.map((picture, i) => (i < 3 ? { ...picture, duration: 40 } : picture)),
      'last of each cluster': even.map((picture, i) => (i % 5 === 4 ? { ...picture, duration: 40 } : picture)),
    })) {
      for (const track of tracks) {
        for (const unitsPerMs of [1, 1000]) {
          // More packets of audio than FFmpeg looks at
          const file = matroskaOf([pictures(track, times), silence(start), silence(start)], unitsPerMs)
          const { video: found } = await demuxAll(MkvDemuxer, file)
          t.is(found.length, pictureCount)
          t.deepEqual(
            [...new Set(found.map(({ duration }) => duration))],
            [40_000],
            `${track.codec} from ${start} ms, ${unitsPerMs} units, durations: ${name}`,
          )
        }
      }
    }
  }
})

test('Matroska: pictures of VP8 that are not shown have no duration, and the others keep theirs', async (t) => {
  const config = { codec: 'vp8', framerate: 25, latencyMode: 'realtime' } as const
  const video = await encodeVideo(config, { timestamps: Array.from({ length: 40 }, (_, i) => i * 40_000) })
  const track = pictures({ codec: 'V_VP8', video }, every(40, video.length))
  // Encoders with two passes put a reference for later pictures before some of them
  const hidden = [1, 9, 23].map((i) => {
    const data = track.frames[i].data.slice()
    data[0] &= ~0x10
    return { time: i * 40 - 1, data, isDelta: true }
  })
  const { video: found } = await demuxAll(
    MkvDemuxer,
    matroskaOf([{ ...track, frames: [...track.frames, ...hidden] }, silence(0)]),
  )
  t.is(found.length, video.length + hidden.length)
  for (const { timestamp, duration } of found) t.is(duration, timestamp % 40_000 === 0 ? 40_000 : null, `${timestamp}`)
})

test('Matroska: encrypted pictures of VP8 have durations', async (t) => {
  const video = await encodeVideo(
    { codec: 'vp8', framerate: 25, latencyMode: 'realtime' },
    { timestamps: Array.from({ length: 40 }, (_, i) => i * 40_000) },
  )
  const track = pictures({ codec: 'V_VP8', video }, every(40, video.length))
  // As in the WebM specification: a byte that says so, and a counter, are in front of the data
  const frames = track.frames.map((frame, i) => ({ ...frame, data: Buffer.from([1, 0, 0, 0, 0, 0, 0, 0, i, 7, 7]) }))
  const key = element(0x47e2, Buffer.from('0123456789abcdef'))
  const encryption = element(0x5035, uintElement(0x47e1, 5, 1), key)
  const extra = [element(0x6d80, element(0x6240, uintElement(0x5033, 1, 1), encryption))]
  const { video: found } = await demuxAll(MkvDemuxer, matroskaOf([{ ...track, frames, extra }]))
  t.deepEqual(
    found.map(({ duration }) => duration),
    frames.map(() => 40_000),
  )
})

test('Matroska: large pictures have durations if they come at an even rate', async (t) => {
  // Nothing says that these are not reordered, so that 20 of them are needed. They have 600 KB each.
  const filler = Buffer.alloc(600_000, 0xff)
  filler[0] = 12
  filler[filler.length - 1] = 0x80
  const withLength = (nal: Uint8Array) => {
    const length = Buffer.alloc(4)
    length.writeUInt32BE(nal.length)
    return [length, nal]
  }
  const pocs = Array.from({ length: 30 }, (_, i) => i)
  const frames = h264Stream(pocs, { refs: 1 }).map((chunk, i) => ({
    time: i * 40,
    data: Buffer.concat([...splitNalUnits(chunkData(chunk)), filler].flatMap(withLength)),
  }))
  const track: Track = { codec: 'V_MPEG4/ISO/AVC', size: [16, 16], description: silentAvcc(), frames }
  const { video } = await demuxAll(MkvDemuxer, matroskaOf([track]))
  t.is(video.length, frames.length)
  t.deepEqual([...new Set(video.map(({ duration }) => duration))], [40_000])
})

testPipe('Matroska: long units and a rate in the bitstream do not hide from a pipe that a video is even', async (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'webcodecs-'))
  try {
    for (const unitsPerMs of [1 / 10, 1 / 20, 1 / 40]) {
      const pipe = join(directory, `${unitsPerMs}`)
      execFileSync('mkfifo', [pipe])
      const track = pictures({ codec: 'V_VP9', video: await encodedVp9 }, every(40, pictureCount))
      const writing = writeFile(pipe, matroskaOf([track], unitsPerMs))
      const { video } = await demuxAll(MkvDemuxer, pipe)
      await writing
      t.is(video.length, pictureCount)
      t.deepEqual([...new Set(video.map(({ duration }) => duration))], [40_000], `${1 / unitsPerMs} ms`)
    }
  } finally {
    rmSync(directory, { recursive: true })
  }
})

test('Matroska: many short packets of audio do not hide a track that starts late', async (t) => {
  const first = pictures({ codec: 'V_MPEG4/ISO/AVC', video: await encodedH264 }, every(40, pictureCount))
  const deep = await encodeVideo({ codec: 'vp09.02.10.10' }, { timestamps: [0, 40_000, 80_000] })
  const late = pictures({ codec: 'V_VP9', video: deep }, every(40, 3, 3400))
  for (const unitsPerMs of [1, 2, 1000]) {
    const demuxer = new MkvDemuxer({ error: (e) => t.fail(e.message) })
    // 400 per second
    await demuxer.loadBuffer(matroskaOf([first, silence(3600, 2.5), late], unitsPerMs))
    t.regex(demuxer.tracks[2].codec, /^vp09\.02\.\d\d\.10$/, `${unitsPerMs} units`)
    demuxer.close()
  }
})

test('Matroska: many tracks of huge pictures keep their size', async (t) => {
  // load() does not decode so many samples. The header of a key frame has the size after 36 bits.
  const { data } = pictures({ codec: 'V_VP9', video: await encodedVp9 }, every(40, 1)).frames[0]
  const bits = [...data.subarray(0, 9)].map((byte) => byte.toString(2).padStart(8, '0')).join('')
  t.is(parseInt(bits.slice(36, 52), 2) + 1, WIDTH)
  const huge = bits.slice(0, 36) + (8191).toString(2).padStart(16, '0').repeat(2) + bits.slice(68)
  const start = Buffer.from(huge.match(/.{8}/g)!.map((byte) => parseInt(byte, 2)))
  const track: Track = {
    codec: 'V_VP9',
    size: [8192, 8192],
    frames: [{ time: 0, data: Buffer.concat([start, data.subarray(9)]) }],
  }
  const before = process.memoryUsage.rss()
  const demuxer = new MkvDemuxer({ error: (e) => t.fail(e.message) })
  await demuxer.loadBuffer(matroskaOf(Array.from({ length: 16 }, () => track)))
  t.true(underAsan || process.memoryUsage.rss() - before < 500 * 2 ** 20)
  t.deepEqual(
    demuxer.tracks.map(({ codedWidth, codedHeight }) => [codedWidth, codedHeight]),
    Array.from({ length: 16 }, () => [8192, 8192]),
  )
  demuxer.close()
})

test('Matroska: a track that starts late has its durations and its profile', async (t) => {
  const first = { codec: 'V_VP9', video: await encodedVp9 }
  const manyTimes = Array.from({ length: 200 }, (_, i) => i * 16_000)
  const fast = {
    codec: 'V_MPEGH/ISO/HEVC',
    video: await encodeVideo({ codec: HEVC, framerate: 60, latencyMode: 'realtime' }, { timestamps: manyTimes }),
  }
  const aac = await encodeAudio({ codec: AAC, aac: { format: 'aac' } })
  // The file has no description of VP9: the pictures tell that these have 10 bits
  const deep = {
    codec: 'V_VP9',
    video: await encodeVideo({ codec: 'vp09.02.10.10' }, { timestamps: [0, 40_000, 80_000] }),
  }
  for (const [name, track, times, start] of [
    ['a picture each 16 ms', first, every(16, pictureCount), 1000],
    ['a picture each 40 ms', first, every(40, pictureCount), 2500],
    ['a picture each 40 ms', first, every(40, pictureCount), 3400],
    ['a pause after 5 pictures', first, [...every(40, 5), ...every(40, 80, 4200)], 5700],
    ['a picture of HEVC each 16 ms', fast, every(16, 200), 2900],
  ] as const) {
    for (const [unitsPerMs, expected] of [
      [1, 21_000],
      [1000, 21_333],
    ]) {
      const message = `from ${start} ms, ${name}, ${unitsPerMs} units`
      const video = pictures(track, times)
      const frames = aac.map(({ chunk }, i) => ({ time: start + (i * 1024) / 48, data: chunkData(chunk) }))
      const description = aac[0].metadata!.decoderConfig!.description as Uint8Array
      const audio: Track = { codec: 'A_AAC', description, frames }
      const { audio: found } = await demuxAll(MkvDemuxer, matroskaOf([video, audio], unitsPerMs))
      t.is(found.length, aac.length)
      t.deepEqual([...new Set(found.map(({ duration }) => duration))], [expected], message)

      const demuxer = new MkvDemuxer({ error: (e) => t.fail(e.message) })
      await demuxer.loadBuffer(matroskaOf([video, pictures(deep, every(40, 3, start))], unitsPerMs))
      const codecs = demuxer.tracks.map(({ codec }) => codec)
      t.regex(codecs[0], track === first ? /^vp09\.00\.\d\d\.08$/ : /^hev1\.1\./, message)
      t.regex(codecs[1], /^vp09\.02\.\d\d\.10$/, message)
      demuxer.close()
    }
  }
})

test('Matroska: the level of VP9 follows the times of the pictures', async (t) => {
  // At 30 pictures per second, these are exactly the most samples of the lowest level
  const config = { codec: 'vp09.00.10.08', width: 192, height: 144, latencyMode: 'realtime' } as const
  const timestamps = Array.from({ length: 24 }, (_, i) => i * 40_000)
  const track = { codec: 'V_VP9', video: await encodeVideo(config, { timestamps }) }
  for (const [rate, level] of [
    [30, '10'],
    [60, '11'],
  ] as const) {
    const times = timestamps.map((_, i) => ({ time: Math.round((i * 1000) / rate) }))
    for (const [name, shown] of Object.entries({
      'without a pause': times,
      'a pause after the first': times.map(({ time }, i) => ({ time: time + (i > 0 ? 2000 : 0) })),
      'a pause later': times.map(({ time }, i) => ({ time: time + (i > 15 ? 2000 : 0) })),
    })) {
      const demuxer = new MkvDemuxer({ error: (e) => t.fail(e.message) })
      await demuxer.loadBuffer(matroskaOf([pictures(track, shown)]))
      t.is(demuxer.videoDecoderConfig?.codec, `vp09.00.${level}.08`, `${rate} pictures per second, ${name}`)
      demuxer.close()
    }
  }
})
