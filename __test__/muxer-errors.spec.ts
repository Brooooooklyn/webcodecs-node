/**
 * What the muxers refuse, how they say it, and what is left of the file then. Nothing that comes
 * from JavaScript may end the process.
 */

import test from 'ava'

import {
  EncodedAudioChunk,
  type EncodedAudioChunkMetadataJs,
  EncodedVideoChunk,
  type EncodedVideoChunkMetadataJs,
  MkvDemuxer,
  MkvMuxer,
  Mp4Demuxer,
  Mp4Muxer,
  WebMDemuxer,
  WebMMuxer,
} from '../index.js'
import { demuxAll } from './helpers/containers.js'
import { silentAvcc } from './helpers/h264-stream.js'
import { encodeVideo, HEIGHT, vorbisFixture, WIDTH } from './helpers/media.js'

const streaming = { bufferCapacity: 10_000 }
const mp4 = { Muxer: Mp4Muxer, Demuxer: Mp4Demuxer }
const webm = { Muxer: WebMMuxer, Demuxer: WebMDemuxer }
const mkv = { Muxer: MkvMuxer, Demuxer: MkvDemuxer }
const LAYOUTS = [
  { ...mp4, name: 'MP4', options: {} },
  { ...mp4, name: 'fast start MP4', options: { fastStart: true } },
  { ...mp4, name: 'fragmented MP4', options: { fragmented: true } },
  { ...mp4, name: 'streamed MP4', options: { fragmented: true, streaming } },
  { ...mkv, name: 'MKV', options: {} },
  { ...mkv, name: 'streamed MKV', options: { live: true, streaming } },
  { ...webm, name: 'WebM', options: {} },
]

type AnyMuxer = Mp4Muxer | WebMMuxer | MkvMuxer

const H264 = 'avc1.64001F'
const HEVC = 'hev1.1.6.L93.B0'
const AAC = 'mp4a.40.2'
const size = { width: WIDTH, height: HEIGHT }
const stereo = { sampleRate: 48_000, numberOfChannels: 2 }

const START_CODE = [0, 0, 0, 1]

function video(timestamp: number, data: ArrayLike<number>, type: 'key' | 'delta' = 'key', duration?: number) {
  return new EncodedVideoChunk({ type, timestamp, duration, data: Uint8Array.from(data) })
}

function audio(timestamp: number, data: ArrayLike<number> = [0xfc, 0xff, 0xfe], duration?: number) {
  return new EncodedAudioChunk({ type: 'key', timestamp, duration, data: Uint8Array.from(data) })
}

/** An H.264 slice behind its length */
const slice = (isKey: boolean) => [0, 0, 0, 5, isKey ? 0x65 : 0x41, 1, 1, 1, 1]

/** The rest of the output, or all of it. */
function finish(muxer: AnyMuxer): Uint8Array {
  const parts: Uint8Array[] = [muxer.finalize()]
  if (muxer.isStreaming) for (let part = muxer.read(); part?.length; part = muxer.read()) parts.push(part)
  muxer.close()
  return Buffer.concat(parts)
}

const messageOf = (run: () => unknown): string | undefined => {
  try {
    run()
  } catch (error) {
    return (error as Error).message
  }
}

// ============================================================================
// Timestamps
// ============================================================================

const HOUR = 3_600_000_000
const DAY = 24 * HOUR
/** 2^31 ticks of a video track without a framerate, in microseconds: the longest time between chunks */
const LONGEST = Math.floor((2 ** 31 / 90_000) * 1e6)

const JUMPS = Object.entries({
  'an hour on': HOUR,
  'three days on': 3 * DAY,
  // MPEG-TS, 90 kHz in 33 bits
  'the wrap of MPEG-TS, wrong way': (2 ** 33 / 90_000) * 1e6,
  'the wrap of MPEG-TS': (-(2 ** 33) / 90_000) * 1e6,
  'an hour back': -HOUR,
  'a day back': -DAY,
  '2^31 - 1': 2 ** 31 - 1,
  '2^31 - 40000': 2 ** 31 - 40_000,
  '2^31': 2 ** 31,
  '-2^31': -(2 ** 31),
  '2^31 ticks': LONGEST,
  '40 ms less than 2^31 ticks': LONGEST - 40_000,
  '2^53 - 1': 2 ** 53 - 1,
  '-2^53 + 1': -(2 ** 53) + 1,
})

for (const { name, Muxer, Demuxer, options } of LAYOUTS) {
  const isMp4 = Muxer === Mp4Muxer
  const kinds = {
    // The stream does not say how far it reorders, so the first chunks are held back
    ...(Muxer === WebMMuxer
      ? { VP8: { codec: 'vp8', description: undefined } }
      : { 'H.264': { codec: H264, description: silentAvcc() } }),
    ...(isMp4 || Muxer === MkvMuxer ? { AAC: { codec: AAC, description: undefined } } : {}),
    Opus: { codec: 'opus', description: undefined },
  }
  for (const [kind, { codec, description }] of Object.entries(kinds)) {
    test(`${name}: ${kind} timestamps that jump are written, or are an error`, async (t) => {
      const isAudio = codec === 'opus' || codec === AAC
      const step = isAudio ? 20_000 : 40_000
      for (const [what, jump] of JUMPS) {
        // The jump comes while chunks are held back, or after they are written
        for (const before of [1, 2, 16, 20]) {
          for (const duration of [undefined, step]) {
            const label = `${what} after ${before} chunks of ${duration}`
            const muxer = new Muxer(options)
            if (isAudio) muxer.addAudioTrack({ codec, ...stereo })
            else muxer.addVideoTrack({ codec, ...size, description })
            const written: number[] = []
            const add = (timestamp: number) => {
              if (isAudio) muxer.addAudioChunk(audio(timestamp, undefined, duration))
              else muxer.addVideoChunk(video(timestamp, slice(written.length === 0), 'key', duration))
              written.push(timestamp)
            }
            for (let i = 0; i < before; i++) add(i * step)
            const last = written[before - 1]
            const target = Math.round(Math.min(Math.max(last + jump, -(2 ** 53) + 1), 2 ** 53 - 1))
            const message = messageOf(() => add(target))
            if (message !== undefined) {
              const reason = /comes too long after the last one|shown before others|comes before/
              t.regex(message, reason, label)
              t.true(message.includes(`chunk with timestamp ${target} `), message)
              t.true(jump < 0 || isMp4, `${label}: ${message}`)
            }
            t.is(muxer.state, 'muxing')
            // The muxer goes on from the last chunk that it took
            if (written.at(-1)! < 2 ** 53 - 1 - step) add(written.at(-1)! + step)

            const result = await demuxAll(Demuxer, finish(muxer))
            const found = (isAudio ? result.audio : result.video).map(({ timestamp }) => timestamp)
            t.is(found.length, written.length, label)
            // Matroska has no time before zero, so the whole file is later then
            const shift = isMp4 ? 0 : -Math.min(0, ...written)
            const largest = Math.max(...found.map((time, i) => Math.abs(time - written[i] - shift)))
            t.true(largest <= (isMp4 ? 21 : 1000), `${label}: ${found.join()} not ${written.join()}`)
          }
        }
      }
    })
  }
}

for (const { name, options } of LAYOUTS.filter(({ Muxer }) => Muxer === Mp4Muxer)) {
  test(`${name}: a gap of 2^31 ticks after pictures that are reordered`, async (t) => {
    // FFmpeg adds the delay of the first picture to its limit
    for (const gap of [LONGEST - 80_000, LONGEST - 40_000, LONGEST - 1, LONGEST, 2 * LONGEST]) {
      for (const after of [1, 20]) {
        const muxer = new Mp4Muxer(options)
        muxer.addVideoTrack({ codec: H264, ...size, description: silentAvcc() })
        const written: number[] = []
        const add = (timestamp: number) => {
          muxer.addVideoChunk(video(timestamp, slice(written.length === 0), 'key', 40_000))
          written.push(timestamp)
        }
        for (const timestamp of [0, 80_000, 40_000]) add(timestamp)
        for (let i = 0; i < after; i++) {
          const message = messageOf(() => add(40_000 + gap + i * 40_000))
          if (message !== undefined) t.regex(message, /comes too long after the last one/, `${gap}`)
        }
        const result = await demuxAll(Mp4Demuxer, finish(muxer))
        t.is(result.video.length, written.length)
        const largest = Math.max(...result.video.map(({ timestamp }, i) => Math.abs(timestamp - written[i])))
        t.true(largest <= 6, `${gap} ${after}: ${largest}`)
      }
    }
  })
}

test('Mp4Muxer: a negative start that an edit list cannot hold is an error', async (t) => {
  // FFmpeg would cut it to 32 bits
  for (const options of [{}, { fragmented: true }]) {
    const muxer = new Mp4Muxer(options)
    muxer.addVideoTrack({ codec: H264, ...size, description: silentAvcc() })
    t.throws(() => muxer.addVideoChunk(video(-7 * HOUR, slice(true))), {
      message: /chunk with timestamp -25200000000 comes before -23860929411, which is the earliest time/,
    })
    muxer.addVideoChunk(video(0, slice(true)))
    t.deepEqual(
      (await demuxAll(Mp4Demuxer, finish(muxer))).video.map(({ timestamp }) => timestamp),
      [0],
    )
  }
})

test('Mp4Muxer: a duration that is too long for the time scale is an error', async (t) => {
  for (const options of [{}, { fragmented: true }]) {
    const muxer = new Mp4Muxer(options)
    muxer.addVideoTrack({ codec: H264, ...size, description: silentAvcc() })
    muxer.addAudioTrack({ codec: 'opus', ...stereo })
    for (const add of [
      () => muxer.addVideoChunk(video(0, slice(true), 'key', LONGEST + 40_000)),
      () => muxer.addAudioChunk(audio(0, undefined, 2 ** 53 - 1)),
    ]) {
      t.throws(add, { message: /chunk with timestamp 0 lasts too long for the time scale of the MP4 track/ })
    }
    muxer.addVideoChunk(video(0, slice(true), 'key', LONGEST - 40_000))
    muxer.addAudioChunk(audio(0, undefined, 20_000))
    const result = await demuxAll(Mp4Demuxer, finish(muxer))
    t.deepEqual([result.video.length, result.audio.length], [1, 1])
  }
})

test('streamed MKV: a picture from before the start of the file is an error', (t) => {
  const muxer = new MkvMuxer({ live: true, streaming })
  muxer.addVideoTrack({ codec: H264, ...size, description: silentAvcc() })
  muxer.addVideoChunk(video(0, slice(true)))
  // Writes the header, which says when the file starts
  muxer.flush()
  t.throws(() => muxer.addVideoChunk(video(-40_000, slice(false), 'delta')), {
    message: /video chunk with timestamp -40000 comes before 0, which is the earliest time/,
  })
  muxer.close()
})

test('streamed MKV: AAC that starts long after the video keeps its delay', async (t) => {
  // The header is written before the first audio chunk, and has to say the usual delay
  const muxer = new MkvMuxer({ live: true, streaming })
  muxer.addVideoTrack({ codec: H264, ...size, description: silentAvcc(), framerate: 1 })
  muxer.addAudioTrack({ codec: AAC, ...stereo, description: Uint8Array.of(0x11, 0x90) })
  for (let i = 0; i < 30; i++) muxer.addVideoChunk(video(i * 1_000_000, slice(i === 0), i === 0 ? 'key' : 'delta'))
  // As an encoder with this delay gives it, which is not to be heard
  muxer.addAudioChunk(audio(30_000_000 - 21_333, undefined, 21_333))
  muxer.addAudioChunk(audio(30_000_000, undefined, 21_333))
  const file = finish(muxer)
  // CodecDelay in nanoseconds
  const at = Buffer.from(file).indexOf(Buffer.from([0x56, 0xaa]))
  t.true(at > 0)
  const length = file[at + 2] & 0x0f
  t.is(Number.parseInt(Buffer.from(file.subarray(at + 3, at + 3 + length)).toString('hex'), 16), 21_333_333)
  const result = await demuxAll(MkvDemuxer, file)
  const times = result.audio.map(({ timestamp }) => timestamp)
  t.deepEqual(
    times.map((time) => Math.round(time / 1000)),
    [29_979, 30_000],
  )
})

// ============================================================================
// Failures
// ============================================================================

/** Parameter sets that are too short for FFmpeg to make the record of a Matroska file */
const BROKEN_H264 = [...START_CODE, 0x67, ...START_CODE, 0x68, 1, ...START_CODE, 0x65, 1, 2, 3]
const BROKEN_HEVC = [...START_CODE, 0x40, 1, 2, ...START_CODE, 0x42, 1, 3, ...START_CODE, 0x44, 1, 4]

for (const { name, options } of LAYOUTS.filter(({ Muxer }) => Muxer === MkvMuxer)) {
  for (const [codec, data] of [
    [H264, BROKEN_H264],
    [HEVC, [...BROKEN_HEVC, ...START_CODE, 0x26, 1, 3]],
  ] as const) {
    test(`${name}: a header that cannot be written ends the muxer for ${codec}, not the process`, (t) => {
      const muxer = new MkvMuxer(options)
      muxer.addVideoTrack({ codec, ...size })
      const chunk = video(0, data)
      const message = messageOf(() => {
        for (let i = 0; i < 17; i++) muxer.addVideoChunk(video(i * 40_000, data))
      })
      t.regex(message!, /^Failed to write header/)
      t.is(muxer.state, 'failed')
      for (const again of [
        () => muxer.addVideoChunk(chunk),
        () => muxer.addAudioChunk(audio(0)),
        () => muxer.addAudioTrack({ codec: 'opus', ...stereo }),
        () => muxer.flush(),
        () => muxer.finalize(),
        () => muxer.finalize(),
        ...('streaming' in options ? [() => muxer.read()] : []),
      ]) {
        t.throws(again, { message })
      }
      if ('streaming' in options) t.false(muxer.isFinished, 'this is not the end of the file')
      t.is(muxer.state, 'failed')
      muxer.close()
      t.is(muxer.state, 'closed')
      t.throws(() => muxer.finalize(), { message: 'Muxer is closed' })
    })
  }
}

test('A chunk that is refused leaves no trace', async (t) => {
  const [{ chunk, metadata }, second] = await encodeVideo({ codec: 'av01.0.04M.08' }, { timestamps: [0, 40_000] })
  for (const { name, Muxer, Demuxer, options } of LAYOUTS) {
    if (Muxer === WebMMuxer) continue
    const muxer = new Muxer(options)
    muxer.addVideoTrack({ codec: 'av01.0.04M.08', ...size })
    muxer.addAudioTrack({ codec: AAC, ...stereo })
    const garbage = [0x32, 0x7f, 1, 2]
    // No sequence header, and an OBU that says it is longer than the chunk
    t.throws(() => muxer.addVideoChunk(video(0, garbage)), { message: /is not AV1: it does not consist of OBUs/ }, name)
    muxer.addVideoChunk(chunk, metadata)
    t.throws(() => muxer.addVideoChunk(video(40_000, garbage, 'delta')), { message: /is not AV1/ }, name)
    // Not the length that its header says
    t.throws(() => muxer.addAudioChunk(audio(0, [0xff, 0xf1, 0x50, 0x80, 9, 0x3f, 0xfc, 1])), {
      message: /audio chunk with timestamp 0 starts like an ADTS frame, but that has another length/,
    })
    muxer.addAudioChunk(audio(0))
    muxer.addVideoChunk(second.chunk)
    t.is(muxer.state, 'muxing')
    const result = await demuxAll(Demuxer, finish(muxer))
    t.deepEqual(
      result.video.map(({ timestamp }) => timestamp),
      [0, 40_000],
      name,
    )
    t.is(result.audio.length, 1, name)
  }
})

test('Mp4Muxer: more descriptions than a reader takes are an error', async (t) => {
  const muxer = new Mp4Muxer()
  muxer.addVideoTrack({ codec: H264, ...size, framerate: 25 })
  const add = (i: number, version: number) => {
    const description = silentAvcc()
    // The level is not looked at. The last bytes of the PPS are free.
    description.set([0x80 | (version >> 4), 0x80 | (version & 0xf)], description.length - 2)
    muxer.addVideoChunk(video(i * 40_000, slice(true)), { decoderConfig: { description } })
  }
  for (let i = 0; i < 1024; i++) add(i, i)
  t.throws(() => add(1024, 1024), { message: /has 1024 codec descriptions already/ })
  // One that is there is no new one
  add(1024, 7)
  const result = await demuxAll(Mp4Demuxer, finish(muxer))
  t.is(result.video.length, 1025)
})

// ============================================================================
// Configs
// ============================================================================

for (const { Muxer, name, options } of LAYOUTS) {
  const isMp4 = Muxer === Mp4Muxer
  const audioCases: [string, object, RegExp][] =
    Muxer === WebMMuxer
      ? [['AAC', { codec: AAC }, /mp4a.40.2. WebM supports Opus and Vorbis/]]
      : [
          ['MP3 rate', { codec: 'mp3', sampleRate: 12_345 }, /sampleRate of MP3.* is one of .*16000, 22050/],
          ['MP3 channels', { codec: 'mp3', numberOfChannels: 3 }, /numberOfChannels of MP3.* is 1 to 2/],
          ['FLAC channels', { codec: 'flac', numberOfChannels: 9 }, /numberOfChannels of flac is 1 to 8/],
        ]
  if (isMp4) {
    audioCases.push(
      ['MP3 rate', { codec: 'mp3', sampleRate: 8000 }, /MP3 in MP4 is one of 16000/],
      ['AC-3', { codec: 'ac-3' }, /MP4 supports AAC, Opus, MP3, and FLAC/],
    )
  } else if (Muxer === MkvMuxer) {
    audioCases.push(
      ['AC-3 rate', { codec: 'ac-3', sampleRate: 96_000 }, /sampleRate of AC-3 is one of 32000, 44100, 48000/],
      ['AC-3 channels', { codec: 'ac-3', numberOfChannels: 7 }, /numberOfChannels of AC-3 is 1 to 6/],
    )
  }
  test(`${name}: an audio track that the file cannot hold is an error when it is added`, (t) => {
    for (const [what, config, message] of audioCases) {
      const muxer = new Muxer(options)
      t.throws(() => muxer.addAudioTrack({ codec: 'opus', ...stereo, ...config }), { message }, what)
      t.is(muxer.state, 'configuring')
      t.notThrows(() => muxer.addAudioTrack({ codec: 'opus', ...stereo }))
      muxer.close()
    }
    const muxer = new Muxer(options)
    for (const framerate of [-1, 0.001, 1e9]) {
      const config = { codec: Muxer === WebMMuxer ? 'vp8' : H264, ...size, framerate }
      t.throws(() => muxer.addVideoTrack(config), { message: /Invalid framerate: .*framerate is 0.01 to 1000000/ })
    }
    muxer.close()
  })
}

test('A description that is not one of the codec is an error of the chunk that needs it', (t) => {
  const { description: vorbis, chunks } = vorbisFixture()
  const none = new Uint8Array()
  for (const [Muxer, codec, wrong, message, channels = 2] of [
    [Mp4Muxer, AAC, [1, 2, 3], /AAC description is not an AudioSpecificConfig/],
    [Mp4Muxer, 'mp4a.40.5', none, /AAC track needs a description/],
    [Mp4Muxer, 'opus', new TextEncoder().encode('OpusHead\x01\x02\0\0'), /not an OpusHead identification header/],
    [Mp4Muxer, 'opus', none, /Opus with more than 2 channels needs a description/, 6],
    [Mp4Muxer, 'flac', none, /FLAC track needs a description/],
    [Mp4Muxer, 'flac', [1, 2, 3], /FLAC description has no STREAMINFO/],
    [MkvMuxer, 'vorbis', [1, 2, 3], /Vorbis description does not have the three headers/],
    [MkvMuxer, 'vorbis', vorbis.subarray(0, 40), /Vorbis description does not have the three headers/],
    [WebMMuxer, 'vorbis', none, /Vorbis track needs a description/],
    [MkvMuxer, 'alac', [1, 2, 3], /ALAC description is not a magic cookie/],
  ] as const) {
    const muxer = new Muxer()
    muxer.addAudioTrack({ codec, ...stereo, numberOfChannels: channels, description: Uint8Array.from(wrong) })
    t.throws(() => muxer.addAudioChunk(audio(0)), { message }, `${codec} ${Array.from(wrong).join()}`)
    muxer.close()
  }
  const muxer = new MkvMuxer()
  muxer.addAudioTrack({ codec: 'vorbis', sampleRate: 48_000, numberOfChannels: 1, description: vorbis })
  for (const chunk of chunks) muxer.addAudioChunk(chunk)
  t.true(muxer.finalize().length > vorbis.length)
  muxer.close()
})

// ============================================================================
// Arguments
// ============================================================================

for (const Muxer of [Mp4Muxer, WebMMuxer, MkvMuxer]) {
  const codec = Muxer === Mp4Muxer ? H264 : 'vp8'

  test(`${Muxer.name}: a wrong type is a TypeError that names the member`, (t) => {
    const track = { codec, ...size }
    const audioTrack = { codec: 'opus', ...stereo }
    const muxer = new Muxer()
    const anyMuxer = muxer as any
    const cases: [() => unknown, RegExp][] = [
      [() => new Muxer(5 as any), /./],
      [() => new Muxer({ streaming: 5 } as any), /streaming/],
      [() => new Muxer({ streaming: { bufferCapacity: -1 } }), /bufferCapacity/],
      [() => new Muxer({ streaming: { bufferCapacity: 'x' as any } }), /bufferCapacity/],
      [() => anyMuxer.addVideoTrack(), /./],
      [() => anyMuxer.addVideoTrack('vp8'), /./],
      [() => anyMuxer.addVideoTrack({ ...size }), /codec/],
      [() => anyMuxer.addVideoTrack({ ...track, codec: Symbol('x') }), /Symbol/],
      [() => anyMuxer.addVideoTrack({ codec, height: 96 }), /width/],
      [() => anyMuxer.addVideoTrack({ ...track, height: Number.NaN }), /height/],
      [() => anyMuxer.addVideoTrack({ ...track, height: 2 ** 32 }), /height/],
      [() => anyMuxer.addVideoTrack({ ...track, framerate: Number.POSITIVE_INFINITY }), /framerate/],
      [() => anyMuxer.addVideoTrack({ ...track, description: [1, 2, 3] }), /description/],
      [() => anyMuxer.addAudioTrack({ ...audioTrack, sampleRate: undefined }), /sampleRate/],
      [() => anyMuxer.addAudioTrack({ ...audioTrack, sampleRate: 1e300 }), /sampleRate/],
      [() => anyMuxer.addAudioTrack({ ...audioTrack, numberOfChannels: 'two' }), /numberOfChannels/],
      [() => anyMuxer.addAudioTrack({ ...audioTrack, description: 'x' }), /description/],
      [() => anyMuxer.addVideoChunk(), /./],
      [() => anyMuxer.addVideoChunk({ type: 'key', timestamp: 0 }), /EncodedVideoChunk/],
      [() => anyMuxer.addVideoChunk(audio(0)), /EncodedVideoChunk/],
      [() => anyMuxer.addVideoChunk(video(0, [1]), 5), /./],
      [() => anyMuxer.addVideoChunk(video(0, [1]), { decoderConfig: 5 }), /decoderConfig/],
      [() => anyMuxer.addVideoChunk(video(0, [1]), { decoderConfig: { description: 5 } }), /description/],
      [() => anyMuxer.addVideoChunk(video(0, [1]), { alphaSideData: 'x' }), /alphaSideData/],
      [() => anyMuxer.addAudioChunk(video(0, [1])), /EncodedAudioChunk/],
      [() => anyMuxer.addAudioChunk(audio(0), { decoderConfig: { sampleRate: -1 } }), /sampleRate/],
    ]
    if (Muxer === Mp4Muxer) {
      cases.push([() => anyMuxer.addVideoTrack({ ...track, sampleEntry: 'avc1' }), /sampleEntry.*hvc1/s])
    }
    for (const [i, [run, message]] of cases.entries()) {
      t.throws(run, { instanceOf: TypeError, message }, `case ${i}: ${String(run)}`)
    }
    // None of them did anything
    t.is(muxer.state, 'configuring')
    muxer.addVideoTrack(track)
    muxer.addAudioTrack(audioTrack)
    muxer.close()
  })

  test(`${Muxer.name}: every member is read once, and null counts as not given`, (t) => {
    const reads: string[] = []
    const spy = <T extends object>(object: T, path = ''): T =>
      Object.defineProperties(
        {},
        Object.fromEntries(
          Object.entries(object).map(([key, value]) => [
            key,
            {
              enumerable: true,
              get: () => {
                reads.push(path + key)
                return value
              },
            },
          ]),
        ),
      ) as T
    const expectReads = (expected: string[]) => t.deepEqual(reads.splice(0), expected)

    const muxer = new Muxer(spy({ streaming: null, live: null, fragmented: null } as object))
    expectReads(Muxer === Mp4Muxer ? ['fragmented', 'streaming'] : ['live', 'streaming'])
    const description = codec === H264 ? silentAvcc() : null
    muxer.addVideoTrack(spy({ width: 160, height: 96, framerate: null, description, codec } as any))
    expectReads(['codec', 'description', 'framerate', 'height', 'width'])
    muxer.addAudioTrack(spy({ sampleRate: 48_000, numberOfChannels: 2, description: null, codec: 'opus' } as any))
    expectReads(['codec', 'description', 'numberOfChannels', 'sampleRate'])
    const metadata = {
      svc: spy({ temporalLayerId: 0 }, 'svc.'),
      decoderConfig: spy(
        {
          rotation: null,
          flip: null,
          displayAspectWidth: null,
          displayAspectHeight: null,
          description,
          colorSpace: null,
          codec,
        },
        'decoderConfig.',
      ),
      alphaSideData: null,
    }
    muxer.addVideoChunk(video(0, slice(true)), spy(metadata) as unknown as EncodedVideoChunkMetadataJs)
    expectReads([
      'alphaSideData',
      'decoderConfig',
      ...['codec', 'colorSpace', 'description', 'displayAspectHeight', 'displayAspectWidth', 'flip', 'rotation'].map(
        (key) => `decoderConfig.${key}`,
      ),
      'svc',
      'svc.temporalLayerId',
    ])
    muxer.addAudioChunk(audio(0), spy({ decoderConfig: null }) as unknown as EncodedAudioChunkMetadataJs)
    expectReads(['decoderConfig'])
    t.true(muxer.finalize().length > 0)
    muxer.close()
  })
}
