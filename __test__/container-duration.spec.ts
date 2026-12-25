/**
 * When a file, its tracks and its chunks end, as the demuxers tell it.
 */

import { execFileSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import test from 'ava'

import { EncodedAudioChunk, EncodedVideoChunk, MkvDemuxer, MkvMuxer, Mp4Demuxer, Mp4Muxer } from '../index.js'
import { box, chunkData, type Demuxed, demuxAll, findBox, replaceBox } from './helpers/containers.js'
import { type EncodedAudio, encodeAudio, type EncodedVideo, encodeVideo, HEIGHT, WIDTH } from './helpers/media.js'

const fixture = (name: string) => readFileSync(join(import.meta.dirname, 'fixtures', name))

const H264 = 'avc1.42001E'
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
  for (const { chunk, metadata } of video ?? []) muxer.addVideoChunk(chunk, metadata)
  for (const { chunk, metadata } of audio ?? []) muxer.addAudioChunk(chunk, metadata)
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
      'only late audio': { audio: repeated(opus, 1_500_000, 2_000_000) },
      // As an encoder gives it, whose first samples are not to be heard
      'audio with a delay': { audio: aac },
      'audio with a delay and video': { video: video(0), audio: repeated(aac, -21_333, 3_000_000) },
    })) {
      const result = await demuxAll(Mp4Demuxer, mux(new Mp4Muxer(options), media))
      const ends: number[] = []
      for (const type of ['video', 'audio'] as const) {
        if (!('video' in media) && type === 'video') continue
        const end = lastEnd(result[type])
        ends.push(end)
        t.true(isClose(trackEnd(result, type), end), `${message}: ${type} ${trackEnd(result, type)}, not ${end}`)
      }
      const end = Math.max(...ends)
      t.true(isClose(result.duration, end), `${message}: file ${result.duration}, not ${end}`)
    }
  })
}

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

testPipe('MP4: a duration that is not known from the start of a pipe is left out', async (t) => {
  const pictures = await encodeVideo({ codec: H264 })
  const video = (start: number) =>
    retimed(
      pictures,
      pictures.map((_, i) => start + i * 40_000),
      start + 480_000,
    )
  const directory = mkdtempSync(join(tmpdir(), 'webcodecs-'))
  try {
    for (const [name, options, start, expected] of [
      ['whole', { fastStart: true }, 0, 480_000],
      // An edit list says when it starts, and FFmpeg does not tell what is in it
      ['late', { fastStart: true }, 2_500_000, null],
      // Each fragment says when it ends
      ['fragmented', { fragmented: true }, 0, null],
    ] as const) {
      const pipe = join(directory, name)
      execFileSync('mkfifo', [pipe])
      const writing = writeFile(pipe, mux(new Mp4Muxer(options), { video: video(start) }))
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
  const { video } = await demuxAll(Mp4Demuxer, file)
  t.deepEqual(
    video.map(({ duration }) => duration),
    expected,
  )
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
  test(`Matroska: chunks of ${codec} without durations do not get them from the bitstream`, async (t) => {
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
