/**
 * Output that is read while it is made: it has to come out in time, on request, and must not pile
 * up in the muxer.
 */

import test from 'ava'

import {
  AudioDecoder,
  EncodedAudioChunk,
  EncodedVideoChunk,
  MkvDemuxer,
  MkvMuxer,
  Mp4Demuxer,
  Mp4Muxer,
  WebMDemuxer,
  WebMMuxer,
} from '../index.js'
import { boxes, chunkData, type Demuxed, demuxAll } from './helpers/containers.js'
import { hasPatchesAfterWebcodecs2 } from './helpers/ffmpeg-archive.js'
import { silentAvcc } from './helpers/h264-stream.js'
import { encodeAudio, encodeVideo, FRAME_DURATION, HEIGHT, WIDTH } from './helpers/media.js'

const streaming = { bufferCapacity: 10_000 }
const LAYOUTS = [
  {
    name: 'fragmented MP4',
    Muxer: Mp4Muxer,
    Demuxer: Mp4Demuxer,
    options: { fragmented: true, streaming },
    codecs: ['avc1.42001E', 'hev1.1.6.L93.B0', 'av01.0.04M.08'],
  },
  {
    name: 'WebM',
    Muxer: WebMMuxer,
    Demuxer: WebMDemuxer,
    options: { streaming },
    codecs: ['vp8', 'vp09.00.10.08'],
  },
  {
    name: 'live WebM',
    Muxer: WebMMuxer,
    Demuxer: WebMDemuxer,
    options: { live: true, streaming },
    codecs: ['vp8'],
  },
  {
    name: 'live MKV',
    Muxer: MkvMuxer,
    Demuxer: MkvDemuxer,
    options: { live: true, streaming },
    codecs: ['avc1.42001E'],
  },
] as const

for (const [Muxer, Demuxer] of [
  [MkvMuxer, MkvDemuxer],
  [WebMMuxer, WebMDemuxer],
] as const) {
  test(`${Muxer.name}: a live file has no duration, not one that is guessed`, async (t) => {
    // FFmpeg would compute it from the size and the bit rate of the audio
    const muxer = new Muxer({ live: true })
    muxer.addVideoTrack({ codec: 'vp8', ...size })
    muxer.addAudioTrack({ codec: 'vorbis', ...stereo })
    for (const { chunk, metadata } of await encodeVideo({ codec: 'vp8' })) muxer.addVideoChunk(chunk, metadata)
    for (const { chunk, metadata } of await encodeAudio({ codec: 'vorbis' })) muxer.addAudioChunk(chunk, metadata)
    const { duration, tracks } = await demuxAll(Demuxer, muxer.finalize())
    muxer.close()
    t.is(duration, null)
    t.deepEqual(
      tracks.map((track) => track.duration),
      [undefined, undefined],
    )
  })
}

// The header comes before the chunks, and cannot be changed at the end. Readers may ignore
// BlockAdditions that it does not announce.
const testLiveAlpha = hasPatchesAfterWebcodecs2() ? test : test.failing
for (const Muxer of [MkvMuxer, WebMMuxer]) {
  for (const codec of ['vp8', 'vp09.00.10.08']) {
    testLiveAlpha(`${Muxer.name}: the header of a live file with ${codec} announces the alpha`, async (t) => {
      const video = await encodeVideo({ codec, alpha: 'keep' })
      for (const alpha of [undefined, true]) {
        const muxer = new Muxer({ live: true })
        muxer.addVideoTrack({ codec, ...size, alpha })
        for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
        const file = Buffer.from(muxer.finalize())
        muxer.close()
        t.true(file.includes(Buffer.from([0x53, 0xc0, 0x81, 1])), 'AlphaMode')
        t.true(file.includes(Buffer.from([0x55, 0xee, 0x81, 1])), 'MaxBlockAdditionID')
      }
    })
  }
}

type AnyMuxer = Mp4Muxer | WebMMuxer | MkvMuxer

const size = { width: WIDTH, height: HEIGHT }
const stereo = { sampleRate: 48_000, numberOfChannels: 2 }

/** Everything that can be read at the moment. */
function readAll(muxer: AnyMuxer): Buffer {
  const parts: Uint8Array[] = []
  for (let part = muxer.read(); part?.length; part = muxer.read()) parts.push(part)
  return Buffer.concat(parts)
}

/** A chunk that no one would play, with only what WebCodecs knows of. */
function videoChunk(index: number, bytes = 100, duration = FRAME_DURATION): EncodedVideoChunk {
  const data = new Uint8Array(bytes).fill(1)
  // One NAL unit with a length of 4 bytes, a slice of the kind of frame it is
  new DataView(data.buffer).setUint32(0, bytes - 4)
  data[4] = index === 0 ? 0x65 : 0x41
  return new EncodedVideoChunk({ type: index === 0 ? 'key' : 'delta', timestamp: index * duration, duration, data })
}

/** An Opus packet of 20 ms */
function audioChunk(index: number): EncodedAudioChunk {
  return new EncodedAudioChunk({
    type: 'key',
    timestamp: index * 20_000,
    duration: 20_000,
    data: Uint8Array.of(0xfc, 0xff, 0xfe),
  })
}

/** An avcC with SPS and PPS of a Baseline stream, which never reorders pictures */
async function avcDescription(): Promise<Uint8Array> {
  const [{ metadata }] = await encodeVideo({ codec: 'avc1.42001E' }, { timestamps: [0] })
  return metadata!.decoderConfig!.description as Uint8Array
}

const frameTimes = (count: number) => Array.from({ length: count }, (_, i) => i * FRAME_DURATION)

for (const { name, Muxer, Demuxer, options, codecs } of LAYOUTS) {
  for (const codec of codecs) {
    test(`${name}: ${codec} without key frames can be read about a second after it was added`, async (t) => {
      const chunks = await encodeVideo({ codec, latencyMode: 'realtime' }, { timestamps: frameTimes(100) })
      t.deepEqual(
        chunks.flatMap(({ chunk }, i) => (chunk.type === 'key' ? [i] : [])),
        [0],
      )
      const muxer = new Muxer(options)
      muxer.addVideoTrack({ codec, ...size, framerate: 25 })
      const parts: Buffer[] = []
      for (const [i, { chunk, metadata }] of chunks.entries()) {
        muxer.addVideoChunk(chunk, metadata)
        parts.push(readAll(muxer))
        if (i === 40 || i === 99) {
          const { video } = await demuxAll(Demuxer, Buffer.concat(parts))
          // 25 frames of a second, and the one that shows that it is over
          t.true(video.length >= i + 1 - 27, `${video.length} of ${i + 1}`)
        }
      }
      muxer.finalize()
      parts.push(readAll(muxer))
      muxer.close()
      const { video } = await demuxAll(Demuxer, Buffer.concat(parts))
      t.deepEqual(
        video.map((chunk) => chunk.timestamp),
        chunks.map(({ chunk }) => chunk.timestamp),
      )
    })
  }

  test(`${name}: flush() makes everything readable that was added`, async (t) => {
    const codec = codecs[0]
    const video = await encodeVideo({ codec, latencyMode: 'realtime' })
    const audio = await encodeAudio({ codec: 'opus' })
    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec, ...size, framerate: 25 })
    muxer.addAudioTrack({ codec: 'opus', ...stereo })
    const parts: Buffer[] = []
    const counts = (file: Demuxed) => [file.video.length, file.audio.length]
    for (const [i, { chunk, metadata }] of video.entries()) {
      muxer.addVideoChunk(chunk, metadata)
      for (const sound of audio.slice(i * 2, i * 2 + 2)) muxer.addAudioChunk(sound.chunk, sound.metadata)
      muxer.flush()
      parts.push(readAll(muxer))
      t.deepEqual(counts(await demuxAll(Demuxer, Buffer.concat(parts))), [i + 1, i * 2 + 2])
      // Nothing more to write
      muxer.flush()
      t.is(readAll(muxer).length, 0)
    }
    muxer.finalize()
    parts.push(readAll(muxer))
    muxer.close()
    const file = await demuxAll(Demuxer, Buffer.concat(parts))
    t.deepEqual(counts(file), [video.length, video.length * 2])
    t.deepEqual(
      file.video.map((chunk) => chunk.timestamp),
      video.map(({ chunk }) => chunk.timestamp),
    )
    t.true(file.video.every((chunk, i) => Buffer.compare(chunkData(chunk), chunkData(video[i].chunk)) === 0))
  })
}

for (const { name, Muxer, Demuxer, options } of LAYOUTS.filter(({ codecs }) => codecs[0] === 'avc1.42001E')) {
  test(`${name}: flush() keeps the times of a source that is not quite regular`, async (t) => {
    const videoTimes = [0, 39_000, 80_500, 119_000, 160_000, 199_998, 239_999, 280_000]
    const audioTimes = videoTimes.map((time) => (time * 21) / 40).map(Math.round)
    for (const known of [true, false]) {
      const muxer = new Muxer(options)
      muxer.addVideoTrack({ codec: 'avc1.42001E', ...size, description: await avcDescription() })
      muxer.addAudioTrack({ codec: 'opus', ...stereo })
      const parts: Buffer[] = []
      for (const [i, timestamp] of videoTimes.entries()) {
        const type = 'key'
        muxer.addVideoChunk(
          new EncodedVideoChunk({
            type,
            timestamp,
            duration: known ? FRAME_DURATION : undefined,
            data: chunkData(videoChunk(0)),
          }),
        )
        muxer.addAudioChunk(
          new EncodedAudioChunk({
            type,
            timestamp: audioTimes[i],
            duration: known ? 21_000 : undefined,
            data: chunkData(audioChunk(0)),
          }),
        )
        muxer.flush()
        parts.push(readAll(muxer))
      }
      muxer.finalize()
      const file = await demuxAll(Demuxer, Buffer.concat([...parts, readAll(muxer)]))
      muxer.close()
      const off = (chunks: { timestamp: number }[], times: number[]) => chunks.map((c, i) => c.timestamp - times[i])
      // MP4 counts video in 1/90000 s and audio in samples, and Matroska counts milliseconds
      const [videoLimit, audioLimit] = Muxer === Mp4Muxer ? [6, 11] : [500, 500]
      t.deepEqual([file.video.length, file.audio.length], [videoTimes.length, audioTimes.length])
      const largest = (offsets: number[]) => Math.max(...offsets.map(Math.abs))
      const [videoOff, audioOff] = [off(file.video, videoTimes), off(file.audio, audioTimes)]
      t.true(largest(videoOff) <= videoLimit, videoOff.join())
      t.true(largest(audioOff) <= audioLimit, audioOff.join())
    }
  })

  test(`${name}: chunks that JavaScript made do not wait when the stream reorders nothing`, async (t) => {
    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec: 'avc1.42001E', ...size, framerate: 25, description: await avcDescription() })
    for (let i = 0; i < 5; i++) {
      muxer.addVideoChunk(videoChunk(i, 1000))
      muxer.flush()
      t.true(readAll(muxer).length > 1000, `chunk ${i}`)
    }
    muxer.close()
  })

  test(`${name}: an hour of one group of pictures does not pile up`, async (t) => {
    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec: 'avc1.42001E', ...size, framerate: 10, description: await avcDescription() })
    let missing = 0
    let most = 0
    for (let i = 0; i < 36_000; i++) {
      muxer.addVideoChunk(videoChunk(i, 1000, 100_000))
      missing += 1000 - readAll(muxer).length
      most = Math.max(most, missing)
    }
    muxer.finalize()
    muxer.close()
    t.true(most <= 13_000, `${most} bytes waited`)
  })
}

for (const { name, Muxer, Demuxer, options } of LAYOUTS.filter(({ codecs }) => codecs[0] === 'avc1.42001E')) {
  test(`${name}: flush() keeps the times of a stream that does not declare its B-frames`, async (t) => {
    // I, then P B B B with a pyramid
    const order = [0, ...Array.from({ length: 10 }, (_, gop) => [4, 2, 1, 3].map((k) => gop * 4 + k)).flat()]
    const times = order.map((k) => k * FRAME_DURATION)
    for (const flushed of [1, 2, 41, 0]) {
      const muxer = new Muxer(options)
      muxer.addVideoTrack({ codec: 'avc1.64001F', ...size, framerate: 25, description: silentAvcc() })
      const parts: Buffer[] = []
      for (const [i, timestamp] of times.entries()) {
        const chunk = videoChunk(i)
        const { type, duration } = chunk
        muxer.addVideoChunk(new EncodedVideoChunk({ type, timestamp, duration: duration!, data: chunkData(chunk) }))
        if (i >= flushed) continue
        muxer.flush()
        parts.push(readAll(muxer))
        t.true(parts[i].length > 100, `chunk ${i}`)
      }
      muxer.finalize()
      const { video } = await demuxAll(Demuxer, Buffer.concat([...parts, readAll(muxer)]))
      muxer.close()
      t.deepEqual(
        video.map((chunk) => chunk.timestamp),
        times,
        `${flushed} flushes`,
      )
    }
  })
}

test('fragments are in sync, one of each track after the other', async (t) => {
  const muxer = new Mp4Muxer({ fragmented: true, streaming })
  muxer.addVideoTrack({ codec: 'avc1.42001E', ...size, framerate: 25, description: await avcDescription() })
  const [{ metadata }] = await encodeAudio({ codec: 'opus' })
  // Its header says that the first 6.5 ms come from the encoder
  muxer.addAudioTrack({ codec: 'opus', ...stereo, description: metadata!.decoderConfig!.description })
  for (let i = 0; i < 100; i++) {
    muxer.addVideoChunk(videoChunk(i))
    for (const k of [0, 1]) muxer.addAudioChunk(audioChunk(i * 2 + k))
  }
  const header = readAll(muxer)
  muxer.finalize()
  const file = Buffer.concat([header, readAll(muxer)])
  muxer.close()
  const types = boxes(file).map(({ type }) => type)
  t.deepEqual(types.slice(0, 2), ['ftyp', 'moov'])
  t.is(types.filter((type) => type === 'moov').length, 1)
  // 4 seconds
  t.true(types.filter((type) => type === 'moof').length >= 4, types.join())
  const { video, audio } = await demuxAll(Mp4Demuxer, file)
  t.deepEqual(
    video.map((chunk) => chunk.timestamp),
    frameTimes(100),
  )
  t.deepEqual(
    audio.map((chunk) => chunk.timestamp),
    Array.from({ length: 200 }, (_, i) => i * 20_000 - 6500),
  )
})

for (const { name, Muxer, Demuxer, options, codecs } of LAYOUTS) {
  test(`${name}: a track that falls silent does not keep back the other`, async (t) => {
    const codec = codecs[0]
    const [{ chunk, metadata }] = await encodeVideo({ codec }, { timestamps: [0] })
    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec, ...size })
    muxer.addAudioTrack({ codec: 'opus', ...stereo })
    muxer.addVideoChunk(chunk, metadata)
    const parts: Buffer[] = []
    // A minute
    for (let i = 0; i < 3000; i++) {
      muxer.addAudioChunk(audioChunk(i))
      parts.push(readAll(muxer))
    }
    const { audio } = await demuxAll(Demuxer, Buffer.concat(parts))
    // 10 seconds of patience, and what else takes a second
    t.true(audio.length >= 3000 - 600, `${audio.length}`)
    muxer.close()
  })

  test(`${name}: a track that nothing is known of is an error, not a stream without output`, async (t) => {
    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec: codecs[0] === 'vp8' ? 'vp8' : 'avc1.42001E', ...size })
    // Vorbis cannot do without its description, and no chunk brings it
    const codec = Muxer === Mp4Muxer ? 'flac' : 'vorbis'
    muxer.addAudioTrack({ codec, ...stereo })
    const description = codecs[0] === 'vp8' ? undefined : await avcDescription()
    const add = (i: number) =>
      muxer.addVideoChunk(videoChunk(i), i === 0 ? { decoderConfig: { description } } : undefined)
    for (let i = 0; i <= 10_000_000 / FRAME_DURATION; i++) add(i)
    const error = t.throws(() => add(10_000_000 / FRAME_DURATION + 1))
    t.regex(error.message, /audio track has neither a chunk nor a description/)
    muxer.close()
  })
}

test('what an AudioDecoder gets from the start of a live stream', async (t) => {
  // The header has to say at once how many samples come from the encoder
  const audio = await encodeAudio({ codec: 'opus' })
  const muxer = new WebMMuxer({ live: true, streaming })
  muxer.addAudioTrack({ codec: 'opus', ...stereo })
  muxer.addAudioChunk(audio[0].chunk, audio[0].metadata)
  muxer.flush()
  const file = await demuxAll(WebMDemuxer, readAll(muxer))
  muxer.close()
  const outputs: [number, number][] = []
  const decoder = new AudioDecoder({
    output: (data) => {
      outputs.push([data.timestamp, data.numberOfFrames])
      data.close()
    },
    error: (error) => t.fail(error.message),
  })
  decoder.configure(file.audioConfig!)
  decoder.decode(file.audio[0])
  await decoder.flush()
  decoder.close()
  t.deepEqual(outputs, [[0, 960 - 312]])
})
