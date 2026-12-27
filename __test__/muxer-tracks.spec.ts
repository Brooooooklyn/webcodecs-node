/**
 * What the muxers make of a track: its timestamps, its codec description, its
 * colours and alpha, and what happens when something is missing or wrong.
 */

import { readFileSync } from 'node:fs'
import { join } from 'node:path'

import test, { type ExecutionContext } from 'ava'
import {
  ALL_FORMATS,
  BufferSource,
  BufferTarget,
  EncodedAudioPacketSource,
  EncodedPacket,
  EncodedPacketSink,
  Input,
  MovOutputFormat,
  Output,
} from 'mediabunny'

import {
  AudioDecoder,
  EncodedAudioChunk,
  EncodedVideoChunk,
  MkvDemuxer,
  MkvMuxer,
  Mp4Demuxer,
  Mp4Muxer,
  type VideoColorSpaceInit,
  type VideoDecoderConfig,
  WebMDemuxer,
  WebMMuxer,
} from '../index.js'
import { boxes, chunkData, demuxAll, element, findBox, matroska, uintElement } from './helpers/containers.js'
import { hasPatchedEncoders } from './helpers/ffmpeg-archive.js'
import { h264Stream } from './helpers/h264-stream.js'
import { decodeAudio, decodeVideo, encodeAudio, encodeVideo, FRAME_DURATION, HEIGHT, WIDTH } from './helpers/media.js'

const fixture = (name: string) => readFileSync(join(import.meta.dirname, 'fixtures', name))

const mp4 = { Muxer: Mp4Muxer, Demuxer: Mp4Demuxer }
const webm = { Muxer: WebMMuxer, Demuxer: WebMDemuxer }
const mkv = { Muxer: MkvMuxer, Demuxer: MkvDemuxer }

const H264 = 'avc1.42001E'
const HEVC = 'hvc1.1.6.L93.B0'
const VP9 = 'vp09.00.10.08'
const AV1 = 'av01.0.04M.08'
const AAC = 'mp4a.40.2'
const size = { width: WIDTH, height: HEIGHT }
const stereo = { sampleRate: 48_000, numberOfChannels: 2 }

/** The same chunk as an application makes it, with only what WebCodecs knows of. */
function plainVideo(chunk: EncodedVideoChunk): EncodedVideoChunk {
  const { type, timestamp, duration } = chunk
  return new EncodedVideoChunk({ type, timestamp, duration: duration ?? undefined, data: chunkData(chunk) })
}

function plainAudio(chunk: EncodedAudioChunk, data = chunkData(chunk)): EncodedAudioChunk {
  const { type, timestamp, duration } = chunk
  return new EncodedAudioChunk({ type, timestamp, duration: duration ?? undefined, data })
}

const timestamps = (chunks: { timestamp: number }[]) => chunks.map((chunk) => chunk.timestamp)

/** The same data at another time. */
function videoAt(chunk: EncodedVideoChunk, timestamp: number): EncodedVideoChunk {
  return new EncodedVideoChunk({ type: chunk.type, timestamp, data: chunkData(chunk) })
}

/** Milliseconds, which every container keeps. */
const milliseconds = (times: number[]) => times.map((time) => Math.round(time / 1000))

const sorted = (times: number[]) => times.toSorted((a, b) => a - b)
const isSorted = (times: number[]) => times.every((time, i) => i === 0 || time >= times[i - 1])

/** What another implementation reads from the file, in decode order. */
async function readWithMediabunny(file: Uint8Array) {
  const input = new Input({ source: new BufferSource(new Uint8Array(file)), formats: ALL_FORMATS })
  const track = (await input.getPrimaryVideoTrack())!
  const packets = []
  for await (const packet of new EncodedPacketSink(track).packets()) packets.push(packet)
  return { track, packets }
}

// ============================================================================
// Timestamps
// ============================================================================

const LAYOUTS = [
  { ...mp4, name: 'MP4', options: {} },
  { ...mp4, name: 'fast start MP4', options: { fastStart: true } },
  { ...mp4, name: 'fragmented MP4', options: { fragmented: true } },
  { ...mkv, name: 'MKV', options: {} },
  { ...mkv, name: 'live MKV', options: { live: true } },
]

for (const { name, Muxer, Demuxer, options } of LAYOUTS) {
  for (const kind of ['a demuxer', 'an application']) {
    test(`${name}: B-frames from ${kind} keep their presentation order`, async (t) => {
      // Decode order 0 4 2 1 3 ..., the deepest reordering of the fixtures
      const source = await demuxAll(Mp4Demuxer, fixture('wpt/h264_sei.mp4'))
      const { codec, codedWidth, codedHeight, description } = source.videoConfig!
      const muxer = new Muxer(options)
      muxer.addVideoTrack({ codec, width: codedWidth!, height: codedHeight!, description })
      for (const chunk of source.video) muxer.addVideoChunk(kind === 'a demuxer' ? chunk : plainVideo(chunk))
      const file = muxer.finalize()
      muxer.close()

      const result = await demuxAll(Demuxer, file)
      t.not(source.video[1].timestamp, sorted(timestamps(source.video))[1])
      t.deepEqual(milliseconds(timestamps(result.video)), milliseconds(timestamps(source.video)))
      const decoded = await decodeVideo(result.videoConfig!, result.video)
      t.deepEqual(milliseconds(decoded), milliseconds(sorted(timestamps(source.video))))

      const other = await readWithMediabunny(file)
      t.deepEqual(
        other.packets.map((packet) => Math.round(packet.timestamp * 1000)),
        milliseconds(timestamps(source.video)),
        'as another reader sees it',
      )
    })
  }

  test(`${name}: B-frames that start late, long after the first chunks are written`, async (t) => {
    const intra = 20
    const video = await encodeVideo(
      { codec: HEVC, latencyMode: 'quality' },
      {
        timestamps: Array.from({ length: 48 }, (_, i) => i * 40_000),
        keyFrames: Array.from({ length: intra }, (_, i) => i),
      },
    )
    const times = timestamps(video.map(({ chunk }) => chunk))
    t.deepEqual(times.slice(0, intra), sorted(times).slice(0, intra))
    t.notDeepEqual(times, sorted(times), 'the encoder makes B-frames')

    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec: HEVC, ...size, framerate: 25 })
    for (const { chunk, metadata } of video) muxer.addVideoChunk(plainVideo(chunk), metadata)
    const file = muxer.finalize()
    muxer.close()
    const result = await demuxAll(Demuxer, file)
    t.deepEqual(milliseconds(timestamps(result.video)), milliseconds(times))
    t.deepEqual(milliseconds(await decodeVideo(result.videoConfig!, result.video)), milliseconds(sorted(times)))
    const other = await readWithMediabunny(file)
    t.deepEqual(
      other.packets.map((packet) => Math.round(packet.timestamp * 1000)),
      milliseconds(times),
      'as another reader sees it',
    )
  })

  test(`${name}: a stream that starts later keeps its start, and its tracks stay in sync`, async (t) => {
    const start = 5_000_000
    const video = await encodeVideo({ codec: H264 }, { timestamps: [0, 1, 2, 3].map((i) => start + i * 40_000) })
    const audio = await encodeAudio({ codec: 'opus' }, start + 60_000)
    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec: H264, ...size })
    muxer.addAudioTrack({ codec: 'opus', ...stereo })
    for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
    for (const { chunk, metadata } of audio) muxer.addAudioChunk(chunk, metadata)
    const result = await demuxAll(Demuxer, muxer.finalize())
    muxer.close()
    t.deepEqual(milliseconds(timestamps(result.video)), milliseconds(timestamps(video.map((v) => v.chunk))))
    // The file has the time of the sound, which the Opus encoder delays by 6.5 ms
    const sound = audio.map(({ chunk }) => chunk.timestamp - 6500)
    t.true(timestamps(result.audio).every((time, i) => Math.abs(time - sound[i]) <= 500))
    t.is(result.audio.length, audio.length)
  })

  test(`${name}: audio that starts before zero stays in sync with the video`, async (t) => {
    // AAC encoders start one frame early
    const video = await encodeVideo({ codec: H264 })
    const audio = (await encodeAudio({ codec: AAC })).map(({ chunk, metadata }, i) => {
      const timestamp = Math.round(((i - 1) * 1024 * 1_000_000) / 48_000)
      return { chunk: new EncodedAudioChunk({ type: 'key', timestamp, data: chunkData(chunk) }), metadata }
    })
    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec: H264, ...size })
    muxer.addAudioTrack({ codec: AAC, ...stereo })
    for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
    for (const { chunk, metadata } of audio) muxer.addAudioChunk(chunk, metadata)
    const result = await demuxAll(Demuxer, muxer.finalize())
    muxer.close()
    // Matroska has no negative time: there both tracks move
    const offset = result.video[0].timestamp - result.audio[0].timestamp
    t.true(Math.abs(offset - 21_333) <= 500, `${offset}`)
    t.is(result.audio.length, audio.length)
    const steps = timestamps(result.audio).map((time) => time - result.audio[0].timestamp)
    t.true(steps.every((step, i) => Math.abs(step - (i * 1024 * 1_000_000) / 48_000) <= 1000))
  })
}

// CMAF files have no edit list: a frame shown before its decode time has a negative offset. FFmpeg
// reads the times of such fragments right only with one of the patches.
const testNegativeOffsets = hasPatchedEncoders() ? test : test.failing
testNegativeOffsets('Mp4Demuxer: fragments with negative composition offsets', async (t) => {
  const source = await demuxAll(Mp4Demuxer, fixture('wpt/h264_sei.mp4'))
  const { codec, codedWidth, codedHeight, description } = source.videoConfig!
  const muxer = new Mp4Muxer({ fragmented: true })
  muxer.addVideoTrack({ codec, width: codedWidth!, height: codedHeight!, description })
  for (const chunk of source.video) muxer.addVideoChunk(chunk)
  const file = Buffer.from(muxer.finalize())
  muxer.close()

  // The edit list skips the time by which every offset is too large. Take it from the offsets.
  const elst = findBox(file, 'moov/trak/edts/elst')!
  const start = file.readUInt32BE(elst.end - 8)
  t.true(start > 0)
  file.write('free', findBox(file, 'moov/trak/edts')!.start + 4, 'latin1')
  let negative = 0
  for (const moof of boxes(file).filter((box) => box.type === 'moof')) {
    const traf = boxes(file, moof.body, moof.end).find((box) => box.type === 'traf')!
    for (const trun of boxes(file, traf.body, traf.end).filter((box) => box.type === 'trun')) {
      const flags = file.readUInt32BE(trun.body) & 0xffffff
      t.true((flags & 0x800) !== 0, 'has composition offsets')
      file[trun.body] = 1
      const fields = [0x100, 0x200, 0x400, 0x800].filter((flag) => (flags & flag) !== 0).length
      for (let at = trun.end; at > trun.end - file.readUInt32BE(trun.body + 4) * fields * 4; at -= fields * 4) {
        const offset = file.readInt32BE(at - 4) - start
        if (offset < 0) negative++
        file.writeInt32BE(offset, at - 4)
      }
    }
  }
  t.true(negative > 0)

  const other = await readWithMediabunny(file)
  t.deepEqual(
    other.packets.map((packet) => Math.round(packet.timestamp * 1000)),
    milliseconds(timestamps(source.video)),
    'as another reader sees it',
  )
  const result = await demuxAll(Mp4Demuxer, file)
  t.deepEqual(milliseconds(timestamps(result.video)), milliseconds(timestamps(source.video)))
})

for (const { Muxer, Demuxer } of [mp4, mkv]) {
  test(`${Muxer.name}: uneven frame times stay uneven`, async (t) => {
    const times = [0, 40_000, 50_000, 450_000, 460_000, 900_000]
    const video = await encodeVideo({ codec: AV1 }, { timestamps: times })
    const muxer = new Muxer()
    muxer.addVideoTrack({ codec: AV1, ...size })
    for (const { chunk, metadata } of video) muxer.addVideoChunk(plainVideo(chunk), metadata)
    const result = await demuxAll(Demuxer, muxer.finalize())
    muxer.close()
    t.deepEqual(milliseconds(timestamps(result.video)), milliseconds(times))
  })
}

for (const options of [{}, { fragmented: true }]) {
  test(`Mp4Muxer ${JSON.stringify(options)}: timestamps are exact to the microsecond with framerate 0`, async (t) => {
    // 30 frames per second, and uneven ones
    const times = [0, 33_333, 66_667, 100_000, 100_001, 123_457, 1_000_003]
    const video = await encodeVideo({ codec: AV1 }, { timestamps: times })
    const muxer = new Mp4Muxer(options)
    muxer.addVideoTrack({ codec: AV1, ...size, framerate: 0 })
    for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
    const result = await demuxAll(Mp4Demuxer, muxer.finalize())
    muxer.close()
    t.deepEqual(timestamps(result.video), times)
  })

  test(`Mp4Muxer ${JSON.stringify(options)}: timestamps are exact to 6 microseconds without a framerate`, async (t) => {
    const times = [0, 33_333, 66_667, 100_000, 123_457, 1_000_003]
    const video = await encodeVideo({ codec: AV1 }, { timestamps: times })
    const remux = async (chunks: EncodedVideoChunk[]) => {
      const muxer = new Mp4Muxer(options)
      muxer.addVideoTrack({ codec: AV1, ...size })
      for (const [i, chunk] of chunks.entries()) muxer.addVideoChunk(chunk, i === 0 ? video[0].metadata : undefined)
      const result = await demuxAll(Mp4Demuxer, muxer.finalize())
      muxer.close()
      return result.video
    }
    // Half a tick of 1/90000 s, and the reader leaves out what is less than a microsecond
    let chunks = await remux(video.map(({ chunk }) => chunk))
    const found = timestamps(chunks)
    t.true(found.length === times.length && found.every((time, i) => Math.abs(time - times[i]) <= 6), found.join())
    // More rounds change nothing
    for (let round = 0; round < 3; round++) chunks = await remux(chunks)
    t.deepEqual(timestamps(chunks), found)
  })
}

test('Mp4Muxer: a known frame rate makes all frames equally long', async (t) => {
  for (const framerate of [25, 30, 60, 23.976, 29.97, 30_000 / 1001]) {
    const exact = Number.isInteger(framerate) ? framerate : (Math.round(framerate) * 1000) / 1001
    const times = Array.from({ length: 50 }, (_, i) => Math.round((i * 1_000_000) / exact))
    const video = await encodeVideo({ codec: AV1, framerate }, { timestamps: times })
    const muxer = new Mp4Muxer()
    muxer.addVideoTrack({ codec: AV1, ...size, framerate })
    for (const { chunk, metadata } of video) {
      const { type, timestamp } = chunk
      muxer.addVideoChunk(new EncodedVideoChunk({ type, timestamp, data: chunkData(chunk) }), metadata)
    }
    const file = muxer.finalize()
    muxer.close()
    const stts = findBox(file, 'moov/trak/mdia/minf/stbl/stts')!
    t.is(Buffer.from(file).readUInt32BE(stts.body + 4), 1, `${framerate}: entries of the time table`)
    const result = await demuxAll(Mp4Demuxer, file)
    t.true(
      timestamps(result.video).every((time, i) => Math.abs(time - times[i]) <= 3),
      `${framerate}`,
    )
  }
})

for (const { name, Muxer, Demuxer } of [
  { name: 'Mp4Muxer', Muxer: Mp4Muxer, Demuxer: Mp4Demuxer },
  { name: 'WebMMuxer', Muxer: WebMMuxer, Demuxer: WebMDemuxer },
  { name: 'MkvMuxer', Muxer: MkvMuxer, Demuxer: MkvDemuxer },
]) {
  test(`${name}: a chunk without a duration lasts as long as the one before`, async (t) => {
    for (const [starts, end] of [
      [[0], 33],
      [[0, 40, 80], 120],
      [[0, 1000, 2000, 3000], 4000],
      // A pause does not count twice
      [[0, 40, 80, 5000, 5040], 5080],
    ] as const) {
      const video = await encodeVideo({ codec: AV1 }, { timestamps: starts.map((time) => time * 1000) })
      const muxer = new Muxer()
      muxer.addVideoTrack({ codec: AV1, ...size })
      for (const { chunk, metadata } of video) {
        const { type, timestamp } = chunk
        muxer.addVideoChunk(new EncodedVideoChunk({ type, timestamp, data: chunkData(chunk) }), metadata)
      }
      const result = await demuxAll(Demuxer, muxer.finalize())
      muxer.close()
      t.is(Math.floor(result.duration! / 1000), end, `${starts.join()} ms`)
    }
  })
}

/** The pictures of a stream in decode order, by when they are shown. */
const DECODE_ORDERS = {
  'without B-frames': (count: number) => Array.from({ length: count }, (_, i) => i),
  'I P B B': (count: number) => bFrames(count, [3, 1, 2]),
  'with a pyramid': (count: number) => bFrames(count, [4, 2, 1, 3]),
  // An open GOP: the key frame comes first, and two pictures are shown before it
  'with leading pictures': (count: number) => {
    const [key, ...others] = bFrames(count - 2, [4, 2, 1, 3]).map((picture) => picture + 2)
    return [key, 0, 1, ...others]
  },
}

function bFrames(count: number, group: number[]): number[] {
  const order = [0]
  for (let start = 0; start + group.length < count; start += group.length) {
    order.push(...group.map((picture) => start + picture))
  }
  return order
}

test('Mp4Muxer: a video that starts before zero is not early without durations', async (t) => {
  // At 10 fps, in the order I P B b b
  const reordered = await demuxAll(Mp4Demuxer, fixture('wpt/h264_sei.mp4'))
  const { description } = reordered.videoConfig!
  const [key, delta] = reordered.video.map(chunkData)
  for (const [name, orderOf] of Object.entries(DECODE_ORDERS)) {
    for (const framesPerSecond of [5, 10, 15, 23.976, 24, 30, 50, 60, 120]) {
      for (const start of [-5_000, -20_000, -30_000, -90_000, -125_000, -167_000, -380_000, -503_000]) {
        // Matroska has whole milliseconds
        for (const unit of [1, 1000]) {
          const count = Math.ceil((framesPerSecond * 0.6) / 8) * 8 + 9
          const timeOf = (picture: number) => Math.round((start + (picture * 1e6) / framesPerSecond) / unit) * unit
          const muxer = new Mp4Muxer()
          muxer.addVideoTrack({ codec: H264, ...size, description })
          for (const [i, picture] of orderOf(count).entries()) {
            const [type, data] = i === 0 ? (['key', key] as const) : (['delta', delta] as const)
            muxer.addVideoChunk(new EncodedVideoChunk({ type, timestamp: timeOf(picture), data }))
          }
          const { video } = await demuxAll(Mp4Demuxer, muxer.finalize())
          muxer.close()
          // The picture that is on screen at zero starts there. Less than a millisecond is nothing.
          const expected = sorted(orderOf(count).map(timeOf)).map((time, i, all) => {
            const isOnScreen = time > -1000 || (all[i + 1] ?? Infinity) > 1000
            return time < 0 && isOnScreen ? 0 : time
          })
          const starts = sorted(timestamps(video))
          // Rounded times do not say exactly which picture is on screen at zero
          const isRight = (time: number, i: number) =>
            unit === 1 ? Math.abs(time - expected[i]) <= 1000 : time <= 0 || Math.abs(time - expected[i]) <= 2000
          t.true(
            starts.length === expected.length && starts.every(isRight),
            `${name}, ${framesPerSecond} fps from ${start} in units of ${unit}: ${starts.slice(0, 20).join()}`,
          )
        }
      }
    }
  }
})

test('Mp4Muxer: a pause at zero, or audio long before the video, does not make it early', async (t) => {
  const reordered = await demuxAll(Mp4Demuxer, fixture('wpt/h264_sei.mp4'))
  const { description } = reordered.videoConfig!
  const [key, delta] = reordered.video.map(chunkData)
  const [{ chunk: sound, metadata }] = await encodeAudio({ codec: AAC })
  // 11 seconds
  const audioTimes = Array.from({ length: 516 }, (_, i) => Math.round((i * 1024e6) / stereo.sampleRate))
  const count = 25
  for (const [name, orderOf] of Object.entries(DECODE_ORDERS)) {
    for (const [pause, withAudio, framesPerSecond, start] of [
      [460_000, false, 30, -40_000],
      [2_000_000, false, 60, -20_000],
      [0, true, 60, -100_000],
      [0, true, 10, -250_000],
      [0, false, 5, -200_000],
    ] as const) {
      // Encoders give every picture the usual duration, also before a pause
      for (const [duration, framerate] of [
        [undefined, undefined],
        [Math.round(1e6 / framesPerSecond), undefined],
        [undefined, framesPerSecond],
      ]) {
        const onScreen = Math.floor((-start * framesPerSecond) / 1e6)
        const timeOf = (picture: number) =>
          Math.round(start + (picture * 1e6) / framesPerSecond) + (picture > onScreen ? pause : 0)
        const muxer = new Mp4Muxer()
        muxer.addVideoTrack({ codec: H264, ...size, description, framerate })
        if (withAudio) {
          muxer.addAudioTrack({ codec: AAC, ...stereo })
          for (const timestamp of audioTimes) {
            muxer.addAudioChunk(new EncodedAudioChunk({ type: 'key', timestamp, data: chunkData(sound) }), metadata)
          }
        }
        for (const [i, picture] of orderOf(count).entries()) {
          const [type, data] = i === 0 ? (['key', key] as const) : (['delta', delta] as const)
          muxer.addVideoChunk(new EncodedVideoChunk({ type, timestamp: timeOf(picture), duration, data }))
        }
        const file = muxer.finalize()
        muxer.close()
        const { video } = await demuxAll(Mp4Demuxer, file)
        const message = `${name}, ${framesPerSecond} fps, pause ${pause}, duration ${duration}, framerate ${framerate}`
        const expected = sorted(orderOf(count).map(timeOf)).filter((time) => time > 1000)
        const starts = sorted(timestamps(video)).slice(-expected.length)
        t.true(
          starts.every((time, i) => Math.abs(time - expected[i]) <= 1000),
          `${message}: ${starts.join()}, not ${expected.join()}`,
        )
        if (withAudio) continue
        const demuxer = new Mp4Demuxer({ error: (error) => t.fail(error.message) })
        await demuxer.loadBuffer(file)
        const end = expected.at(-1)! + 1e6 / framesPerSecond
        t.true(Math.abs(demuxer.duration! - end) <= 2000, `${message}: ends at ${demuxer.duration}, not ${end}`)
        demuxer.close()
      }
    }
  }
})

test('Mp4Muxer: the chunks of an encoder with B-frames stay in time before zero, without durations', async (t) => {
  for (const framesPerSecond of [10, 50, 120]) {
    const times = Array.from({ length: 80 }, (_, i) => Math.round(-503_000 + (i * 1e6) / framesPerSecond))
    const video = await encodeVideo(
      { codec: HEVC, latencyMode: 'quality', framerate: undefined },
      { timestamps: times, frame: { duration: undefined } },
    )
    t.false(isSorted(timestamps(video.map(({ chunk }) => chunk))), 'there are B-frames')
    const muxer = new Mp4Muxer()
    muxer.addVideoTrack({ codec: HEVC, ...size })
    for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
    const result = await demuxAll(Mp4Demuxer, muxer.finalize())
    muxer.close()
    const starts = sorted(timestamps(result.video))
    const expected = times.map((time, i) => (time < 0 && times[i + 1] > 0 ? 0 : time))
    t.true(
      starts.every((time, i) => Math.abs(time - expected[i]) <= 1000),
      `${framesPerSecond} fps: ${starts.join()}`,
    )
  }
})

test('Mp4Muxer: flush() and finalize() write the first chunks of a video that starts before zero', async (t) => {
  const video = (await encodeVideo({ codec: H264 }, { timestamps: [-130_000, -90_000, -50_000, -10_000] })).map(
    ({ chunk, metadata }) => ({ metadata, chunk: plainVideo(chunk) }),
  )
  for (const flushAt of [undefined, 0, 1, 2]) {
    const muxer = new Mp4Muxer()
    muxer.addVideoTrack({ codec: H264, ...size })
    for (const [i, { chunk, metadata }] of video.entries()) {
      muxer.addVideoChunk(chunk, metadata)
      if (i === flushAt) muxer.flush()
    }
    const result = await demuxAll(Mp4Demuxer, muxer.finalize())
    muxer.close()
    t.deepEqual(milliseconds(timestamps(result.video)), [-130, -90, -50, 0], `flush after ${flushAt}`)
  }
})

/** Seek to each key frame of a file and to times around it. `fresh`: with a new demuxer each time */
async function checkSeeks(t: ExecutionContext, file: Uint8Array, fresh: boolean, message: string) {
  const load = async () => {
    const demuxer = new Mp4Demuxer({ error: (error) => t.fail(error.message) })
    await demuxer.loadBuffer(file)
    return demuxer
  }
  let demuxer = await load()
  const keys: number[] = []
  for await (const { videoChunk } of demuxer) if (videoChunk?.type === 'key') keys.push(videoChunk.timestamp)
  t.true(keys.length >= 4)
  const wrong: string[] = []
  for (const time of keys.flatMap((key) => [0, -1, -20_000, -60_000, 20_000, 60_000].map((after) => key + after))) {
    if (time < keys[0]) continue
    if (fresh) {
      demuxer.close()
      demuxer = await load()
    }
    demuxer.seek(time)
    let found: EncodedVideoChunk | undefined
    for await (const { videoChunk } of demuxer) {
      found = videoChunk ?? undefined
      if (found) break
    }
    const expected = keys.findLast((key) => key <= time)
    if (found?.type !== 'key' || found.timestamp !== expected) {
      wrong.push(`${time}: ${found?.type} ${found?.timestamp}, not ${expected}`)
    }
  }
  demuxer.close()
  t.deepEqual(wrong, [], message)
}

test('Mp4Demuxer: seek() goes to the last key frame at or before the time', async (t) => {
  const reordered = await demuxAll(Mp4Demuxer, fixture('wpt/h264_sei.mp4'))
  const { description } = reordered.videoConfig!
  const [key, delta] = reordered.video.map(chunkData)
  const orders = {
    // I P B B, and later I B B P B B, whose first B-frames are shown before the I
    'open GOPs': [0, 3, 1, 2, 6, 4, 5].concat(
      [12, 24, 36].flatMap((i) => [i, -2, -1, 3, 1, 2, 6, 4, 5, 9, 7, 8].map((k, j) => (j ? i + k : i))),
    ),
    'no B-frames': Array.from({ length: 48 }, (_, i) => i),
    // I B B
    'short open GOPs': [0].concat([3, 6, 9, 12, 15, 18, 21, 24].flatMap((i) => [i, i - 2, i - 1])),
  }
  for (const [name, order] of Object.entries(orders)) {
    const distance = name === 'short open GOPs' ? 3 : 12
    for (const framesPerSecond of [23.976, 25, 29.97]) {
      for (const start of [0, -400_000]) {
        const muxer = new Mp4Muxer()
        muxer.addVideoTrack({ codec: H264, ...size, description })
        for (const picture of order) {
          const timestamp = start + Math.round((picture * 1e6) / framesPerSecond)
          const [type, data] = picture % distance === 0 ? (['key', key] as const) : (['delta', delta] as const)
          muxer.addVideoChunk(new EncodedVideoChunk({ type, timestamp, data }))
        }
        await checkSeeks(t, muxer.finalize(), false, `${name}, ${framesPerSecond} fps from ${start}`)
        muxer.close()
      }
    }
  }
})

// Made with FFmpeg: a file that was cut without encoding, and two whose fragments a global index names. In
// the last one key frames are closer together than pictures are reordered.
for (const name of ['cut.mp4', 'global-sidx.mp4', 'short-fragments.mp4']) {
  test(`Mp4Demuxer: seek() finds the right key frame in ${name}`, async (t) => {
    for (const fresh of [false, true]) await checkSeeks(t, fixture(`seek/${name}`), fresh, `fresh: ${fresh}`)
  })
}

for (const { name, Muxer, Demuxer, options } of LAYOUTS) {
  test(`${name}: seek() goes back to a picture that decoding can start from`, async (t) => {
    // Containers call more pictures key frames, for example each refresh of an intra refresh stream. Here
    // only every tenth is an IDR picture, and every second is said to be a key frame.
    const clip = h264Stream([0, 1, 2, 3, 4, 5, 6, 7, 8, 9], { refs: 1 }).map(chunkData)
    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec: 'avc1.4d001e', width: 16, height: 16 })
    for (let i = 0; i < 40; i++) {
      const type = i % 2 === 0 ? 'key' : 'delta'
      muxer.addVideoChunk(new EncodedVideoChunk({ type, timestamp: i * 40_000, data: clip[i % 10] }))
    }
    const demuxer = new Demuxer({ error: (error) => t.fail(error.message) })
    await demuxer.loadBuffer(muxer.finalize())
    muxer.close()
    for (const [target, expected] of [
      [360_000, 0],
      [0, 0],
      [400_000, 400_000],
      [799_000, 400_000],
      [1_590_000, 1_200_000],
      [60_000_000, 1_200_000],
      [100_000, 0],
    ]) {
      demuxer.seek(target)
      const { value } = await demuxer[Symbol.asyncIterator]().next()
      t.deepEqual([value?.videoChunk?.timestamp, value?.videoChunk?.type], [expected, 'key'], `${target}`)
    }
    demuxer.close()
  })
}

for (const { name, Muxer, Demuxer, options } of LAYOUTS) {
  test(`${name}: seek() finds the last IDR picture of a long intra refresh stream`, async (t) => {
    // Every picture is said to be a key frame. The last IDR picture is far back, but not the first one.
    const clip = h264Stream([0, 1, 2, 3, 4, 5, 6, 7, 8, 9], { refs: 1 }).map(chunkData)
    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec: 'avc1.4d001e', width: 16, height: 16 })
    for (let i = 0; i < 1000; i++) {
      const data = i === 0 || i === 300 ? clip[0] : clip[1 + (i % 9)]
      muxer.addVideoChunk(new EncodedVideoChunk({ type: 'key', timestamp: i * 40_000, data }))
    }
    const demuxer = new Demuxer({ error: (error) => t.fail(error.message) })
    await demuxer.loadBuffer(muxer.finalize())
    muxer.close()
    demuxer.seek(35_000_000)
    const { value } = await demuxer[Symbol.asyncIterator]().next()
    t.deepEqual([value?.videoChunk?.timestamp, value?.videoChunk?.type], [12_000_000, 'key'])
    demuxer.close()
  })
}

test('MkvDemuxer: seek() does not read the same part of a file for minutes', async (t) => {
  // A second cluster of pictures that are no key frames, whatever it says. In front of them are 4 MB of
  // empty elements, which FFmpeg reads again for each.
  const clip = h264Stream([0, 1], { refs: 1 }).map(chunkData)
  const track = { number: 1, type: 'video', codec: 'V_MPEG4/ISO/AVC' } as const
  const extra = Buffer.alloc(4_000_000, Buffer.from([0xec, 0x80]))
  const first = { time: 0, blocks: [{ track: 1, data: clip[0] }] }
  const seek = async (pictures: number) => {
    const blocks = Array.from({ length: pictures }, (_, time) => ({ track: 1, time, data: clip[1] }))
    const demuxer = new MkvDemuxer({ error: (error) => t.fail(error.message) })
    await demuxer.loadBuffer(matroska([track], [first, { time: 100, extra, blocks }]))
    const start = performance.now()
    demuxer.seek((100 + pictures) * 1000 - 1000)
    const seconds = (performance.now() - start) / 1000
    const { value } = await demuxer[Symbol.asyncIterator]().next()
    t.deepEqual([value?.videoChunk?.timestamp, value?.videoChunk?.type], [0, 'key'])
    demuxer.close()
    return seconds
  }
  // It gives up after 256 MiB, which is 64 times that part. Seconds alone would tell how slow the machine is
  const [few, many] = [await seek(6), await seek(1000)]
  t.true(many < few * 50, `${many} s for 1000 pictures, ${few} s for 6`)
})

test('Mp4Demuxer: a key frame has the same time after any seeks before', async (t) => {
  // FFmpeg reads the parts of the index in another order each time
  for (const times of [
    [2_926_948, 1_721_339, 2_960_000],
    [2_893_112, 1_705_171, 2_960_000],
    [2_888_873, 2_596_378, 2_960_000],
  ]) {
    const demuxer = new Mp4Demuxer({ error: (error) => t.fail(error.message) })
    await demuxer.loadBuffer(fixture('seek/short-fragments.mp4'))
    const found: (number | undefined)[] = []
    for (const time of times) {
      demuxer.seek(time)
      for await (const { videoChunk } of demuxer) {
        found.push(videoChunk?.timestamp)
        break
      }
    }
    demuxer.close()
    t.is(found.at(-1), 2_960_000, times.join())
  }
})

for (const { name, Muxer, Demuxer, options } of LAYOUTS) {
  test(`${name}: a chunk that comes too late for its timestamp is an error, not another time`, async (t) => {
    // Baseline: the description says that pictures are shown in the order they come
    const video = await encodeVideo({ codec: H264 }, { timestamps: [0, 40_000, 80_000, 120_000] })
    const [first, second, third, fourth] = video.map(({ chunk }) => plainVideo(chunk))
    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec: H264, ...size })
    muxer.addVideoChunk(first, video[0].metadata)
    muxer.addVideoChunk(third)
    t.throws(() => muxer.addVideoChunk(second), {
      message: /video chunk with timestamp 40000 is shown before others that were written already/,
    })
    muxer.addVideoChunk(fourth)
    const result = await demuxAll(Demuxer, muxer.finalize())
    muxer.close()
    t.deepEqual(milliseconds(timestamps(result.video)), [0, 80, 120])
  })
}

for (const { name, Muxer, Demuxer, options, codec } of [
  ...LAYOUTS.filter(({ options }) => !('live' in options)).map((layout) => ({ ...layout, codec: H264 })),
  { ...webm, name: 'WebM', options: {}, codec: VP9 },
]) {
  test(`${name}: a finished file knows its duration, and where its key frames are`, async (t) => {
    // 4 seconds, with a key frame at each
    const times = Array.from({ length: 100 }, (_, i) => i * 40_000)
    const video = await encodeVideo({ codec }, { timestamps: times, keyFrames: [0, 25, 50, 75] })
    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec, ...size, framerate: 25 })
    for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
    const file = muxer.finalize()
    muxer.close()
    const demuxer = new Demuxer({ error: (error) => t.fail(error.message) })
    await demuxer.loadBuffer(file)
    t.true(Math.abs(demuxer.duration! - 4_000_000) <= 1000, `${demuxer.duration}`)
    for (const [target, expected] of [
      [3_500_000, 3_000_000],
      [1_000_000, 1_000_000],
      [999_000, 0],
      [2_960_000, 2_000_000],
      [60_000_000, 3_000_000],
    ]) {
      demuxer.seek(target)
      const { value } = await demuxer[Symbol.asyncIterator]().next()
      t.deepEqual([value?.videoChunk?.timestamp, value?.videoChunk?.type], [expected, 'key'], `${target}`)
    }
    demuxer.close()
    // Cues are the index of Matroska
    if (Demuxer !== Mp4Demuxer) t.true(Buffer.from(file).includes(Buffer.from([0x1c, 0x53, 0xbb, 0x6b])))
  })
}

for (const { name, Muxer, Demuxer, options } of LAYOUTS) {
  test(`${name}: H.264 pictures of intra slices alone are no key frames`, async (t) => {
    // As x264 makes them at a scene cut. The first of the pictures is an IDR picture.
    const chunks = h264Stream([0, 2, 4, 6], { refs: 1 })
    let decoderConfig: VideoDecoderConfig | undefined
    // The second time from the chunks of the first file
    for (let round = 0; round < 2; round++) {
      const muxer = new Muxer(options)
      muxer.addVideoTrack({ codec: 'avc1.4d001e', width: 16, height: 16 })
      for (const chunk of chunks) muxer.addVideoChunk(chunk, { decoderConfig })
      const { video, videoConfig } = await demuxAll(Demuxer, muxer.finalize())
      decoderConfig = videoConfig!
      muxer.close()
      t.deepEqual(
        video.map((chunk) => chunk.type),
        ['key', 'delta', 'delta', 'delta'],
      )
      t.is((await decodeVideo(videoConfig!, video)).length, 4)
      chunks.splice(0, 4, ...video)
    }
  })

  test(`${name}: the duration of a video that starts late ends with its last picture`, async (t) => {
    if ('live' in options) return t.pass('Has no duration')
    for (const start of [0, 20_000, 3_000_000, 3_600_000_000]) {
      const times = Array.from({ length: 10 }, (_, i) => start + i * 40_000)
      const muxer = new Muxer(options)
      muxer.addVideoTrack({ codec: H264, ...size })
      for (const { chunk, metadata } of await encodeVideo({ codec: H264 }, { timestamps: times })) {
        muxer.addVideoChunk(chunk, metadata)
      }
      const { duration, tracks } = await demuxAll(Demuxer, muxer.finalize())
      muxer.close()
      const end = start / 1000 + 400
      t.is(Math.round(duration! / 1000), end)
      // Matroska has only one for the whole file
      if (Muxer === Mp4Muxer) t.is(Math.round(tracks[0].duration! / 1000), end)
    }
  })
}

for (const { name, Demuxer, options } of LAYOUTS.filter(({ Muxer }) => Muxer === Mp4Muxer)) {
  test(`${name}: a video that starts before zero is not early`, async (t) => {
    // With B-frames, and without
    const reordered = await demuxAll(Mp4Demuxer, fixture('wpt/h264_sei.mp4'))
    const plain = (await encodeVideo({ codec: H264 })).map(({ chunk }) => chunk)
    const { description } = (await encodeVideo({ codec: H264 }, { timestamps: [0] }))[0].metadata!.decoderConfig!
    for (const [chunks, given] of [
      [reordered.video, reordered.videoConfig!.description],
      [plain, description],
    ] as const) {
      const start = sorted(timestamps(chunks))[0]
      const duration = sorted(timestamps(chunks))[1] - start
      for (const [shift, known] of [
        [-300, false],
        [-300, true],
        [-Math.round(duration / 2), true],
        [-2 * duration, true],
      ] as const) {
        const muxer = new Mp4Muxer(options)
        muxer.addVideoTrack({ codec: H264, ...size, description: given })
        const times = timestamps(chunks).map((time) => time - start + shift)
        for (const [i, chunk] of chunks.entries()) {
          const init = { timestamp: times[i], duration: known ? duration : undefined }
          muxer.addVideoChunk(new EncodedVideoChunk({ type: chunk.type, data: chunkData(chunk), ...init }))
        }
        const file = muxer.finalize()
        muxer.close()
        const { video } = await demuxAll(Demuxer, file)
        // The picture on screen at zero starts there. Those before it are never shown. Fragments keep all times.
        const isOnScreen = (time: number) => time < 0 && time + duration > 1000
        const expected = times.map((time) => (isOnScreen(time) && !('fragmented' in options) ? 0 : time))
        const found = timestamps(video)
        const largest = Math.max(...found.map((time, i) => Math.abs(time - expected[i])))
        t.true(largest <= 1, `${shift}: ${found.slice(0, 6).join()} not ${expected.slice(0, 6).join()}`)
      }
    }
  })
}

test('Mp4Muxer: a gap that is too long for the time scale is an error', async (t) => {
  const hours = (count: number) => count * 3_600_000_000
  const [first, second] = await encodeVideo({ codec: AV1 }, { timestamps: [0, 40_000] })
  for (const options of [{}, { fragmented: true }]) {
    // 2^31 ticks are 6.6 hours without a framerate, at least 3 with one that is usual, and 35 minutes
    // where every microsecond counts
    for (const [framerate, longest, message] of [
      [0, 0.5, /which goes up to 2147 s$/],
      [
        undefined,
        6,
        /comes too long after the last one for the time scale of the MP4 track, which goes up to 23860 s$/,
      ],
      [30, 4, /which goes up to 17476 s$/],
      [24_000 / 1001, 3, /which goes up to 11184 s$/],
    ] as const) {
      const muxer = new Mp4Muxer(options)
      muxer.addVideoTrack({ codec: AV1, ...size, framerate })
      muxer.addVideoChunk(first.chunk, first.metadata)
      muxer.addVideoChunk(videoAt(second.chunk, hours(longest)))
      const tooLate = videoAt(second.chunk, hours(2 * longest + 1))
      t.throws(() => muxer.addVideoChunk(tooLate), { message })
      const { video } = await demuxAll(Mp4Demuxer, muxer.finalize())
      t.deepEqual(timestamps(video), [0, hours(longest)])
      muxer.close()
    }
  }
})

test('Mp4Muxer: a pause among reordered pictures stays in reach of older versions of FFmpeg', async (t) => {
  // They take a composition offset only up to 2^28 ticks, and drop those of the whole track otherwise.
  const { video, videoConfig } = await demuxAll(Mp4Demuxer, fixture('wpt/h264_sei.mp4'))
  t.not(timestamps(video).join(), sorted(timestamps(video)).join())
  for (const framerate of [undefined, 30]) {
    const pause = 1_200_000_000
    const muxer = new Mp4Muxer()
    muxer.addVideoTrack({ codec: H264, ...size, description: videoConfig!.description, framerate })
    const times = timestamps(video).map((time) => time + (time > 100_000 ? pause : 0))
    for (const [i, chunk] of video.entries()) muxer.addVideoChunk(videoAt(chunk, times[i]))
    const file = Buffer.from(muxer.finalize())
    muxer.close()
    const found = timestamps((await demuxAll(Mp4Demuxer, file)).video)
    t.true(found.length === times.length && found.every((time, i) => Math.abs(time - times[i]) <= 6))

    const { body } = findBox(file, 'moov/trak/mdia/minf/stbl/ctts')!
    const offsets = Array.from({ length: file.readUInt32BE(body + 4) }, (_, i) => file.readInt32BE(body + 12 + 8 * i))
    const largest = Math.max(...offsets)
    t.true(largest > 2 ** 26 && largest < 2 ** 28, `${largest}`)
  }
})

test('chunks of a video in Matroska without a frame rate have no duration', async (t) => {
  const [{ chunk }] = await encodeVideo({ codec: 'vp8' }, { timestamps: [0] })
  const data = chunkData(chunk)
  const mux = (Muxer: typeof WebMMuxer | typeof MkvMuxer, times: number[], duration?: number) => {
    const muxer = new Muxer()
    muxer.addVideoTrack({ codec: 'vp8', ...size })
    for (const timestamp of times) {
      muxer.addVideoChunk(new EncodedVideoChunk({ type: 'key', timestamp, duration, data }))
    }
    const file = muxer.finalize()
    muxer.close()
    return file
  }
  const even = Array.from({ length: 60 }, (_, i) => i * FRAME_DURATION)
  const durations = (chunks: EncodedVideoChunk[]) => [...new Set(chunks.map(({ duration }) => duration))]
  for (const { Muxer, Demuxer } of [webm, mkv]) {
    // FFmpeg finds no frame rate for the first ones, and 200 pictures per second for the second ones
    for (const step of [3_000, 5_000]) {
      const times = even.map((time, i) => time + (i % 7) * step)
      const file = mux(Muxer, times)
      const { video } = await demuxAll(Demuxer, file)
      t.deepEqual(timestamps(video), times)
      t.deepEqual(durations(video), [null])

      const after: EncodedVideoChunk[] = []
      const demuxer = new Demuxer({
        videoOutput: (chunk) => void after.push(chunk),
        error: (error) => t.fail(error.message),
      })
      await demuxer.loadBuffer(file)
      demuxer.seek(times[30])
      await demuxer.demuxAsync()
      demuxer.close()
      t.deepEqual(timestamps(after), times.slice(30))
      t.deepEqual(durations(after), [null])
    }
    const stated = await demuxAll(Demuxer, mux(Muxer, even, FRAME_DURATION))
    t.deepEqual(durations(stated.video), [FRAME_DURATION])
  }
})

// ============================================================================
// Descriptions
// ============================================================================

/** The Matroska element BitDepth, or undefined */
function bitDepth(file: Uint8Array): number | undefined {
  const at = Buffer.from(file).indexOf(Buffer.from([0x62, 0x64, 0x81]))
  return at < 0 ? undefined : file[at + 3]
}

test('The sample size of FLAC is in the sample entry and in Matroska', async (t) => {
  // Chrome refuses an MP4 file where STREAMINFO says something else
  const audio = await encodeAudio({ codec: 'flac' })
  const description = audio[0].metadata!.decoderConfig!.description as Uint8Array
  const info = Buffer.from(description).subarray(description.length - 34)
  const bits = (((info[12] & 1) << 4) | (info[13] >> 4)) + 1
  t.true([16, 24].includes(bits), `${bits}`)
  const mux = (muxer: Mp4Muxer | MkvMuxer) => {
    muxer.addAudioTrack({ codec: 'flac', ...stereo })
    for (const { chunk, metadata } of audio) muxer.addAudioChunk(chunk, metadata)
    const file = muxer.finalize()
    muxer.close()
    return file
  }
  for (const options of [{}, { fragmented: true }]) {
    const file = Buffer.from(mux(new Mp4Muxer(options)))
    t.is(file.readUInt16BE(findBox(file, 'moov/trak/mdia/minf/stbl/stsd/fLaC')!.body + 18), bits)
  }
  t.is(bitDepth(mux(new MkvMuxer())), bits)
})

test('MkvMuxer: FLAC keeps its own order of channels', async (t) => {
  // The order that a file names replaces that of FLAC, which has left and right first in front of the
  // center or the back
  for (let numberOfChannels = 1; numberOfChannels <= 8; numberOfChannels++) {
    const muxer = new MkvMuxer()
    muxer.addAudioTrack({ codec: 'flac', sampleRate: 48_000, numberOfChannels })
    for (const { chunk, metadata } of await encodeAudio({ codec: 'flac', numberOfChannels })) {
      muxer.addAudioChunk(chunk, metadata)
    }
    const file = Buffer.from(muxer.finalize())
    muxer.close()
    t.false(file.includes('WAVEFORMATEXTENSIBLE_CHANNEL_MASK'), `${numberOfChannels} channels`)
    const { audioConfig } = await demuxAll(MkvDemuxer, file)
    t.is(audioConfig!.numberOfChannels, numberOfChannels)
  }
})

test('MkvMuxer: the sample size of ALAC is that of its description', async (t) => {
  // Frames of 4096 samples, 20 bits, 2 channels, 48 kHz: bare, and in the box that FFmpeg gives
  const cookie = Buffer.from('000010000014280a0e0200ff00000000000000000000bb80', 'hex')
  const boxed = Buffer.concat([Buffer.from('00000024616c616300000000', 'hex'), cookie])
  for (const description of [cookie, boxed]) {
    const muxer = new MkvMuxer()
    muxer.addAudioTrack({ codec: 'alac', ...stereo, description })
    muxer.addAudioChunk(new EncodedAudioChunk({ type: 'key', timestamp: 0, data: new Uint8Array(20) }))
    const file = muxer.finalize()
    muxer.close()
    t.is(bitDepth(file), 20)
    const { audioConfig } = await demuxAll(MkvDemuxer, file)
    t.deepEqual(Buffer.from(audioConfig!.description!), boxed)
  }
})

for (const { Muxer, Demuxer } of [mp4, mkv]) {
  for (const [codec, format] of [
    [H264, { avc: { format: 'annexb' } }],
    ['hev1.1.6.L93.B0', { hevc: { format: 'annexb' } }],
  ] as const) {
    test(`${Muxer.name}: Annex B ${codec} needs no description`, async (t) => {
      const video = await encodeVideo({ codec, ...format } as Parameters<typeof encodeVideo>[0])
      t.is(video[0].metadata?.decoderConfig?.description, undefined)
      for (const options of Muxer === Mp4Muxer ? [{}, { fragmented: true }] : [{}]) {
        const muxer = new Muxer(options)
        muxer.addVideoTrack({ codec, ...size })
        for (const { chunk } of video) muxer.addVideoChunk(plainVideo(chunk))
        const result = await demuxAll(Demuxer, muxer.finalize())
        muxer.close()
        t.is(result.videoConfig!.description![0], 1, 'an avcC or hvcC record')
        t.is((await decodeVideo(result.videoConfig!, result.video)).length, video.length)
      }
    })
  }

  test(`${Muxer.name}: AV1 needs no description, and a wrong one is put right`, async (t) => {
    const video = await encodeVideo({ codec: AV1 })
    const wrong = new Uint8Array([0x81, 0x1f, 0x7c, 0])
    const plain = video.map(({ chunk }) => plainVideo(chunk))
    const own = video.map(({ chunk }) => chunk)
    const records = []
    for (const [chunks, description] of [[plain], [plain, wrong], [own]] as const) {
      const muxer = new Muxer()
      muxer.addVideoTrack({ codec: AV1, ...size, description })
      for (const chunk of chunks) muxer.addVideoChunk(chunk)
      const result = await demuxAll(Demuxer, muxer.finalize())
      muxer.close()
      t.is((await decodeVideo(result.videoConfig!, result.video)).length, video.length)
      const record = result.videoConfig!.description!
      t.is(record[0], 0x81)
      // Profile 0, a level below 5, main tier, 8 bits, 4:2:0
      t.true(record[1] < 12, `level ${record[1]}`)
      t.is(record[2] & 0b1111_1100, 0b0000_1100)
      records.push(Buffer.from(record).toString('hex'))
    }
    t.is(new Set(records).size, 1)
  })

  test(`${Muxer.name}: AAC from ADTS frames and from raw frames without a description`, async (t) => {
    const raw = await encodeAudio({ codec: AAC })
    const adts = await encodeAudio({ codec: AAC, aac: { format: 'adts' } })
    t.is(chunkData(adts[0].chunk)[0], 0xff)
    for (const audio of [raw, adts]) {
      const muxer = new Muxer()
      muxer.addAudioTrack({ codec: AAC, ...stereo })
      for (const { chunk } of audio) muxer.addAudioChunk(plainAudio(chunk))
      const result = await demuxAll(Demuxer, muxer.finalize())
      muxer.close()
      // AAC-LC, 48 kHz, stereo
      t.deepEqual([...result.audioConfig!.description!.subarray(0, 2)], [0x11, 0x90])
      t.not(chunkData(result.audio[0])[0], 0xff)
      const expected = await decodeAudio(
        { codec: AAC, ...stereo, description: raw[0].metadata!.decoderConfig!.description },
        raw.map((a) => a.chunk),
      )
      t.is(await decodeAudio(result.audioConfig!, result.audio), expected)
    }
  })

  test(`${Muxer.name}: Opus without a description`, async (t) => {
    const audio = await encodeAudio({ codec: 'opus' })
    const muxer = new Muxer()
    muxer.addAudioTrack({ codec: 'opus', ...stereo })
    for (const { chunk } of audio) muxer.addAudioChunk(plainAudio(chunk))
    const result = await demuxAll(Demuxer, muxer.finalize())
    muxer.close()
    t.is(Buffer.from(result.audioConfig!.description!).subarray(0, 8).toString(), 'OpusHead')
    t.is(result.audio.length, audio.length)
    t.true((await decodeAudio(result.audioConfig!, result.audio)) > 20_000)
  })

  test(`${Muxer.name}: a description that cannot be made up is an error, before anything is written`, (t) => {
    const muxer = new Muxer()
    muxer.addVideoTrack({ codec: H264, ...size })
    muxer.addAudioTrack({ codec: 'flac', ...stereo })
    const video = (...data: number[]) =>
      muxer.addVideoChunk(new EncodedVideoChunk({ type: 'key', timestamp: 0, data: Uint8Array.from(data) }))
    const audio = (description?: Uint8Array) => {
      const chunk = new EncodedAudioChunk({ type: 'key', timestamp: 0, data: new Uint8Array(8) })
      muxer.addAudioChunk(chunk, description && { decoderConfig: { codec: 'flac', description } })
    }
    t.throws(() => video(0, 0, 0, 2, 0x65, 0x88), { message: /H\.264 track has no description/ })
    t.throws(() => video(0, 0, 0, 1, 0x41, 0x9a), { message: /H\.264 track has no description/ })
    t.throws(() => audio(), { message: /FLAC track needs a description/ })
    t.throws(() => audio(new Uint8Array(20)), { message: /no STREAMINFO/ })
    t.is(muxer.state, 'configuring')
    // The muxer is still good
    t.notThrows(() => video(0, 0, 0, 1, 0x67, 0x42, 0, 0x1e, 1, 0, 0, 0, 1, 0x68, 0xce, 0, 0, 1, 0x65, 0x88))
    t.is(muxer.state, 'muxing')
    muxer.close()
  })
}

test('The codec string of H.265 and H.264 has the name of the sample entry', async (t) => {
  // It says whether parameter sets can be in the chunks. Matroska does not say, so they may be there.
  const video = await encodeVideo({ codec: HEVC })
  const mux = (muxer: Mp4Muxer | MkvMuxer, sampleEntry?: 'hev1' | 'hvc1') => {
    muxer.addVideoTrack({ codec: HEVC, ...size, sampleEntry })
    for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
    const file = muxer.finalize()
    muxer.close()
    return Buffer.from(file)
  }
  const codec = async (Demuxer: typeof Mp4Demuxer | typeof MkvDemuxer, file: Uint8Array) => {
    const { tracks, videoConfig } = await demuxAll(Demuxer, file)
    t.is(tracks[0].codec, videoConfig!.codec)
    return videoConfig!.codec
  }
  const named = (sampleEntry: string) => `${sampleEntry}.1.6.L93.90`
  for (const options of [{}, { fragmented: true }]) {
    t.is(await codec(Mp4Demuxer, mux(new Mp4Muxer(options))), named('hvc1'))
    t.is(await codec(Mp4Demuxer, mux(new Mp4Muxer(options), 'hev1')), named('hev1'))
  }
  t.is(await codec(MkvDemuxer, mux(new MkvMuxer())), named('hev1'))

  const avc = Buffer.from(fixture('wpt/h264_sei.mp4'))
  const before = await codec(Mp4Demuxer, avc)
  avc.write('avc3', findBox(avc, 'moov/trak/mdia/minf/stbl/stsd/avc1')!.start + 4, 'latin1')
  t.is(await codec(Mp4Demuxer, avc), before.replace('avc1', 'avc3'))
})

test('Annex B chunks do not fit a track with length-prefixed NAL units', async (t) => {
  const [{ metadata }] = await encodeVideo({ codec: H264, avc: { format: 'avc' } }, { timestamps: [0] })
  const [{ chunk }] = await encodeVideo({ codec: H264, avc: { format: 'annexb' } }, { timestamps: [0] })
  for (const muxer of [new Mp4Muxer(), new MkvMuxer()]) {
    muxer.addVideoTrack({ codec: H264, ...size, description: metadata!.decoderConfig!.description })
    t.throws(() => muxer.addVideoChunk(plainVideo(chunk)), { message: /looks like Annex B/ })
    muxer.close()
  }
})

test('Vorbis needs its three headers', (t) => {
  for (const muxer of [new WebMMuxer(), new MkvMuxer()]) {
    muxer.addAudioTrack({ codec: 'vorbis', ...stereo })
    const chunk = new EncodedAudioChunk({ type: 'key', timestamp: 0, data: new Uint8Array(8) })
    t.throws(() => muxer.addAudioChunk(chunk), { message: /Vorbis track needs a description/ })
    muxer.close()
  }
})

test('A stream that changes its description: MP4 holds both, the others say no', async (t) => {
  const first = await encodeVideo({ codec: H264, avc: { format: 'avc' } }, { timestamps: [0, 40_000] })
  const second = await encodeVideo(
    { codec: H264, avc: { format: 'avc' }, width: 320, height: 240 },
    { timestamps: [80_000, 120_000] },
  )
  const fill = (muxer: Mp4Muxer | MkvMuxer) => {
    muxer.addVideoTrack({ codec: H264, ...size })
    for (const { chunk, metadata } of first) muxer.addVideoChunk(chunk, metadata)
    for (const { chunk, metadata } of second) muxer.addVideoChunk(chunk, metadata)
    return muxer.finalize()
  }

  const result = await demuxAll(Mp4Demuxer, fill(new Mp4Muxer()))
  t.is((await decodeVideo(result.videoConfig!, result.video)).length, 4)

  t.throws(() => fill(new Mp4Muxer({ fragmented: true })), { message: /changed mid-stream.*fragmented MP4/ })
  t.throws(() => fill(new MkvMuxer()), { message: /changed mid-stream.*Matroska/ })
})

test('The same description again is no change', async (t) => {
  const audio = await encodeAudio({ codec: 'flac' })
  const { decoderConfig } = audio[0].metadata!
  const muxer = new MkvMuxer()
  muxer.addAudioTrack({ codec: 'flac', ...stereo })
  for (const { chunk } of audio) muxer.addAudioChunk(chunk, { decoderConfig })
  const result = await demuxAll(MkvDemuxer, muxer.finalize())
  muxer.close()
  t.is(result.audio.length, audio.filter(({ chunk }) => chunk.byteLength > 0).length)
})

for (const [codec, bytes] of [
  ['pcm-u8', 1],
  ['pcm-s16', 2],
  ['pcm-s24', 3],
  ['pcm-s32', 4],
  ['pcm-f32', 4],
  ['ulaw', 1],
  ['alaw', 1],
] as const) {
  test(`MkvMuxer: ${codec} keeps its sample format`, async (t) => {
    const data = Uint8Array.from({ length: 480 * 2 * bytes }, (_, i) => i)
    const muxer = new MkvMuxer()
    muxer.addAudioTrack({ codec, ...stereo })
    for (const timestamp of [0, 10_000]) {
      muxer.addAudioChunk(new EncodedAudioChunk({ type: 'key', timestamp, duration: 10_000, data }))
    }
    const result = await demuxAll(MkvDemuxer, muxer.finalize())
    muxer.close()
    t.is(result.audioConfig!.codec, codec)
    t.deepEqual(chunkData(result.audio[1]), data)
    if ((await AudioDecoder.isConfigSupported(result.audioConfig!)).supported) {
      t.is(await decodeAudio(result.audioConfig!, result.audio), 960)
    }
  })
}

test('G.711 of other programs has a codec name that AudioDecoder takes', async (t) => {
  const data = Uint8Array.from({ length: 960 }, (_, i) => i)
  for (const [codec, waveFormat] of [
    ['ulaw', 7],
    ['alaw', 6],
  ] as const) {
    const target = new BufferTarget()
    const output = new Output({ format: new MovOutputFormat(), target })
    const source = new EncodedAudioPacketSource(codec)
    output.addAudioTrack(source)
    await output.start()
    await source.add(new EncodedPacket(data, 'key', 0, 0.01), { decoderConfig: { codec, ...stereo } })
    await output.finalize()

    // WAVEFORMATEX with 8 bits per sample
    const codecPrivate = Buffer.alloc(18)
    ;[waveFormat, 2].forEach((value, i) => codecPrivate.writeUInt16LE(value, i * 2))
    ;[48_000, 96_000].forEach((value, i) => codecPrivate.writeUInt32LE(value, 4 + i * 4))
    ;[2, 8].forEach((value, i) => codecPrivate.writeUInt16LE(value, 12 + i * 2))
    const rate = Buffer.alloc(4)
    rate.writeFloatBE(48_000)
    const extra = [element(0xe1, element(0xb5, rate), uintElement(0x9f, 2))]
    const mkv = matroska(
      [{ number: 1, type: 'audio', codec: 'A_MS/ACM', private: codecPrivate, extra }],
      [{ time: 0, blocks: [{ track: 1, data }] }],
    )

    for (const [Demuxer, file] of [
      [Mp4Demuxer, new Uint8Array(target.buffer!)],
      [MkvDemuxer, mkv],
    ] as const) {
      const { audioConfig, audio, tracks } = await demuxAll(Demuxer, file)
      t.like(audioConfig, { codec, ...stereo }, Demuxer.name)
      t.is(tracks[0].codec, codec)
      t.true((await AudioDecoder.isConfigSupported(audioConfig!)).supported)
      t.is(await decodeAudio(audioConfig!, audio), 480, `${Demuxer.name} ${codec}`)
    }
  }
})

test('mp4a.6B and mp4a.69 are MP3', async (t) => {
  const audio = await encodeAudio({ codec: 'mp3' })
  for (const codec of ['mp4a.6B', 'mp4a.69']) {
    const muxer = new Mp4Muxer()
    muxer.addAudioTrack({ codec, ...stereo })
    for (const { chunk } of audio) muxer.addAudioChunk(chunk)
    const result = await demuxAll(Mp4Demuxer, muxer.finalize())
    muxer.close()
    t.is(result.audioConfig!.codec, 'mp3')
    t.is(result.audio.length, audio.length)
  }
})

// ============================================================================
// Colours and alpha
// ============================================================================

const HDR: VideoColorSpaceInit = { primaries: 'bt2020', transfer: 'pq', matrix: 'bt2020-ncl', fullRange: false }

for (const { Muxer, Demuxer, codec } of [
  { ...mp4, codec: AV1 },
  { ...webm, codec: VP9 },
  { ...mkv, codec: H264 },
]) {
  test(`${Muxer.name}: the colour space of the first chunk is in the container`, async (t) => {
    const video = await encodeVideo({ codec }, { timestamps: [0, 40_000] })
    const muxer = new Muxer()
    muxer.addVideoTrack({ codec, ...size })
    for (const { chunk, metadata } of video) {
      const decoderConfig = metadata?.decoderConfig && { ...metadata.decoderConfig, colorSpace: HDR }
      muxer.addVideoChunk(chunk, { decoderConfig })
    }
    const file = muxer.finalize()
    muxer.close()
    t.like((await demuxAll(Demuxer, file)).videoConfig!.colorSpace, HDR)
    const { track } = await readWithMediabunny(file)
    t.like(await track.getColorSpace(), HDR, 'as another reader sees it')
  })
}

for (const { Muxer } of [webm, mkv]) {
  for (const codec of ['vp8', VP9]) {
    test(`${Muxer.name}: the alpha channel of ${codec} is in the file`, async (t) => {
      const timestamps = [0, 40_000, 80_000]
      const video = await encodeVideo({ codec }, { timestamps })
      const alpha = await encodeVideo({ codec }, { timestamps: timestamps.map((time) => time + 1) })
      const pictures = alpha.map(({ chunk }) => chunkData(chunk))
      // The picture alone, as browsers have it, and with the BlockAddID that FFmpeg puts before it
      const withId = pictures.map(
        (data) => new Uint8Array(Buffer.concat([Buffer.from([0, 0, 0, 0, 0, 0, 0, 1]), data])),
      )
      for (const sideData of [pictures, withId]) {
        for (const alpha of [undefined, true]) {
          const muxer = new Muxer()
          muxer.addVideoTrack({ codec, ...size, alpha })
          for (const [i, { chunk, metadata }] of video.entries()) {
            muxer.addVideoChunk(chunk, { ...metadata, alphaSideData: sideData[i] })
          }
          const { track, packets } = await readWithMediabunny(muxer.finalize())
          muxer.close()
          t.true(await track.canBeTransparent())
          t.deepEqual(
            packets.map((packet) => packet.sideData.alpha),
            pictures,
          )
        }
      }
    })
  }

  test(`${Muxer.name}: what a VideoEncoder with alpha makes`, async (t) => {
    const video = await encodeVideo({ codec: VP9, alpha: 'keep' }, { timestamps: [0, 40_000] })
    const muxer = new Muxer()
    muxer.addVideoTrack({ codec: VP9, ...size })
    for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
    const { track, packets } = await readWithMediabunny(muxer.finalize())
    muxer.close()
    t.true(await track.canBeTransparent())
    // Each is a VP9 frame, which starts with the bits 10
    t.deepEqual(
      packets.map((packet) => packet.sideData.alpha![0] >> 6),
      [2, 2],
    )
  })
}

test('Mp4Muxer: alphaSideData is an error, since MP4 has no place for it', async (t) => {
  const [{ chunk, metadata }] = await encodeVideo({ codec: AV1 }, { timestamps: [0] })
  const muxer = new Mp4Muxer()
  muxer.addVideoTrack({ codec: AV1, ...size })
  t.throws(() => muxer.addVideoChunk(chunk, { ...metadata, alphaSideData: new Uint8Array(4) }), {
    message: /cannot hold alphaSideData/,
  })
  t.is(muxer.state, 'configuring')
  muxer.close()
})

// ============================================================================
// Files and states
// ============================================================================

test('Mp4Muxer: fastStart puts the moov box first and changes nothing else', async (t) => {
  const video = await encodeVideo({ codec: 'hev1.1.6.L93.B0' })
  const audio = await encodeAudio({ codec: AAC })
  const write = (fastStart: boolean) => {
    const muxer = new Mp4Muxer({ fastStart })
    muxer.addVideoTrack({ codec: 'hev1.1.6.L93.B0', ...size })
    muxer.addAudioTrack({ codec: AAC, ...stereo })
    for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
    for (const { chunk, metadata } of audio) muxer.addAudioChunk(chunk, metadata)
    const file = muxer.finalize()
    muxer.close()
    return file
  }
  const [plain, fast] = [write(false), write(true)]
  const order = (file: Uint8Array) =>
    boxes(file)
      .map((box) => box.type)
      .filter((type) => type !== 'free')
  t.deepEqual(order(plain), ['ftyp', 'mdat', 'moov'])
  t.deepEqual(order(fast), ['ftyp', 'moov', 'mdat'])
  t.truthy(findBox(fast, 'moov/trak/mdia/minf/stbl/stsd/hvc1'))
  const [before, after] = [await demuxAll(Mp4Demuxer, plain), await demuxAll(Mp4Demuxer, fast)]
  for (const kind of ['video', 'audio'] as const) {
    t.deepEqual(after[kind].map(chunkData), before[kind].map(chunkData))
    t.deepEqual(timestamps(after[kind]), timestamps(before[kind]))
  }
})

test('Mp4Muxer: an audio file in fragments has more than one', async (t) => {
  const audio = await encodeAudio({ codec: AAC })
  const muxer = new Mp4Muxer({ fragmented: true, streaming: {} })
  muxer.addAudioTrack({ codec: AAC, ...stereo })
  let read = 0
  for (let i = 0; i < 6; i++) {
    for (const [k, { chunk, metadata }] of audio.entries()) {
      const timestamp = Math.round(((i * audio.length + k) * 1024 * 1_000_000) / 48_000)
      muxer.addAudioChunk(
        new EncodedAudioChunk({ type: 'key', timestamp, duration: 21_333, data: chunkData(chunk) }),
        metadata,
      )
    }
    read += muxer.read()?.length ?? 0
  }
  // Three seconds of audio went in, so most of it can be read before the end
  t.true(read > 6 * audio.reduce((bytes, { chunk }) => bytes + chunk.byteLength, 0) * 0.5, `${read}`)
  muxer.finalize()
  muxer.close()
})

test('Mp4Muxer: streaming without fragments is an error from the start', (t) => {
  t.throws(() => new Mp4Muxer({ streaming: {} }), { message: /Use fragmented: true/ })
})

test('Tracks with impossible numbers are refused', (t) => {
  const muxer = new MkvMuxer()
  t.throws(() => muxer.addVideoTrack({ codec: 'vp8', width: 0, height: 96 }), { message: /Invalid video track size/ })
  t.throws(() => muxer.addVideoTrack({ codec: 'vp8', width: 96, height: 2 ** 31 }), {
    message: /Invalid video track size/,
  })
  t.throws(() => muxer.addAudioTrack({ codec: 'opus', sampleRate: 0, numberOfChannels: 2 }), {
    message: /Invalid sample rate/,
  })
  t.throws(() => muxer.addAudioTrack({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 0 }), {
    message: /Invalid number of channels/,
  })
  t.throws(() => muxer.finalize(), { message: 'No tracks added to muxer' })
  t.notThrows(() => muxer.addVideoTrack({ codec: 'vp8', ...size }))
  muxer.close()
})

test('A track whose first chunk comes very late', async (t) => {
  const audio = await encodeAudio({ codec: 'opus' })
  const late = 20_000_000
  const [{ chunk, metadata }] = await encodeVideo({ codec: H264, avc: { format: 'avc' } }, { timestamps: [late] })
  const { description } = metadata!.decoderConfig!
  const start = (muxer: Mp4Muxer | MkvMuxer, trackDescription?: typeof description) => {
    muxer.addVideoTrack({ codec: H264, ...size, description: trackDescription })
    muxer.addAudioTrack({ codec: 'opus', ...stereo })
    for (let second = 0; second < 40; second++) {
      const data = chunkData(audio[0].chunk)
      muxer.addAudioChunk(new EncodedAudioChunk({ type: 'key', timestamp: second * 500_000, data }))
    }
    return muxer
  }

  for (const [Demuxer, muxer] of [
    [Mp4Demuxer, start(new Mp4Muxer())],
    [Mp4Demuxer, start(new Mp4Muxer({ fragmented: true }), description)],
    [MkvDemuxer, start(new MkvMuxer(), description)],
  ] as const) {
    muxer.addVideoChunk(chunk, metadata)
    const result = await demuxAll(Demuxer, muxer.finalize())
    muxer.close()
    t.deepEqual(milliseconds(timestamps(result.video)), [late / 1000])
    t.is((await decodeVideo(result.videoConfig!, result.video)).length, 1)
    t.is(result.audio.length, 40)
  }

  // Their header has to have the description, so it waits
  for (const [Demuxer, options, muxer] of [
    [Mp4Demuxer, 'fragmented', start(new Mp4Muxer({ fragmented: true }))],
    [MkvDemuxer, 'MKV', start(new MkvMuxer())],
  ] as const) {
    t.throws(() => muxer.flush(), { message: /video track has neither a chunk nor a description/ })
    muxer.addVideoChunk(chunk, metadata)
    const result = await demuxAll(Demuxer, muxer.finalize())
    muxer.close()
    t.is((await decodeVideo(result.videoConfig!, result.video)).length, 1, options)
  }

  // It never came: the audio is still a file
  for (const [Demuxer, muxer] of [
    [Mp4Demuxer, start(new Mp4Muxer())],
    [Mp4Demuxer, start(new Mp4Muxer({ fragmented: true }))],
    [MkvDemuxer, start(new MkvMuxer())],
  ] as const) {
    const result = await demuxAll(Demuxer, muxer.finalize())
    muxer.close()
    t.is(result.audio.length, 40)
    t.is(result.tracks.length, 1)
  }
})

test('A file with a track that never gets a chunk, and one without any chunk', async (t) => {
  const audio = await encodeAudio({ codec: AAC })
  const [{ metadata }] = await encodeVideo({ codec: H264, avc: { format: 'avc' } }, { timestamps: [0] })
  for (const { name, Muxer, Demuxer, options } of LAYOUTS) {
    for (const start of [0, -21_333]) {
      const muxer = new Muxer(options)
      muxer.addVideoTrack({ codec: H264, ...size, description: metadata!.decoderConfig!.description })
      muxer.addAudioTrack({ codec: AAC, ...stereo })
      for (const { chunk, metadata } of audio) {
        const data = chunkData(chunk)
        const timestamp = chunk.timestamp + start
        muxer.addAudioChunk(new EncodedAudioChunk({ type: 'key', timestamp, duration: 21_333, data }), metadata)
      }
      const result = await demuxAll(Demuxer, muxer.finalize())
      muxer.close()
      t.is(result.audio.length, audio.length, `${name} from ${start}`)
    }

    const empty = new Muxer(options)
    empty.addAudioTrack({ codec: 'opus', ...stereo })
    // A file, or an error that says why
    if (name.includes('MKV') || name.includes('fragmented')) {
      t.throws(() => empty.finalize(), { message: 'Cannot finalize: no chunk was added' }, name)
    } else {
      t.true(empty.finalize().length > 0, name)
    }
    empty.close()
  }
})

test('A description that comes after flush() wrote the header', async (t) => {
  const audio = await encodeAudio({ codec: 'opus' })
  const muxer = new MkvMuxer({ live: true, streaming: {} })
  const other = Uint8Array.from(audio[0].metadata!.decoderConfig!.description!)
  other[10] ^= 1
  muxer.addVideoTrack({ codec: 'vp8', ...size })
  muxer.addAudioTrack({ codec: 'opus', ...stereo, description: other })
  muxer.addVideoChunk(new EncodedVideoChunk({ type: 'key', timestamp: 0, data: new Uint8Array(20) }))
  muxer.flush()
  t.true(muxer.read()!.length > 0)
  // The track config had one, which is in use
  t.notThrows(() => muxer.addAudioChunk(audio[0].chunk, audio[0].metadata))
  muxer.close()
})

test('flush() in streaming mode makes what was added readable', async (t) => {
  const video = await encodeVideo({ codec: VP9 }, { timestamps: [0, 40_000] })
  const audio = await encodeAudio({ codec: 'opus' })
  const muxer = new WebMMuxer({ live: true, streaming: {} })
  muxer.addVideoTrack({ codec: VP9, ...size })
  muxer.addAudioTrack({ codec: 'opus', ...stereo, description: audio[0].metadata!.decoderConfig!.description })
  muxer.flush()
  t.is(muxer.state, 'configuring')
  muxer.addVideoChunk(video[0].chunk, video[0].metadata)
  // Still waiting for the audio track
  t.falsy(muxer.read())
  muxer.flush()
  t.true(muxer.read()!.length > 0)
  muxer.addVideoChunk(video[1].chunk, video[1].metadata)
  muxer.finalize()
  t.throws(() => muxer.finalize(), { message: 'Muxer already finalized' })
  t.throws(() => muxer.addVideoChunk(video[1].chunk), { message: 'Muxer is not in muxing state' })
  muxer.close()
})
