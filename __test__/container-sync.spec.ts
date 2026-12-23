/**
 * Sound that is where it was, after encoder, muxer, demuxer and decoder. Audio encoders put samples
 * of their own before the first one, which the timestamps in a file have to make up for.
 */

import test from 'ava'

import {
  AudioData,
  AudioDecoder,
  type AudioDecoderConfig,
  AudioEncoder,
  EncodedAudioChunk,
  MkvDemuxer,
  MkvMuxer,
  Mp4Demuxer,
  Mp4Muxer,
  WebMDemuxer,
  WebMMuxer,
} from '../index.js'
import { chunkData, demuxAll, findBox } from './helpers/containers.js'
import { type EncodedAudio, encodeAudio, encodeVideo, HEIGHT, WIDTH } from './helpers/media.js'

const SAMPLE_RATE = 48_000
/** When the sound starts, in samples and in microseconds */
const ONSET = 24_000
const ONSET_TIME = 500_000

const LAYOUTS = [
  { name: 'MP4', Muxer: Mp4Muxer, Demuxer: Mp4Demuxer, options: {} },
  { name: 'fragmented MP4', Muxer: Mp4Muxer, Demuxer: Mp4Demuxer, options: { fragmented: true } },
  { name: 'MKV', Muxer: MkvMuxer, Demuxer: MkvDemuxer, options: {} },
  { name: 'live MKV', Muxer: MkvMuxer, Demuxer: MkvDemuxer, options: { live: true } },
  { name: 'WebM', Muxer: WebMMuxer, Demuxer: WebMDemuxer, options: {} },
] as const

/** Encode a second of silence that a loud tone breaks at `ONSET`. */
async function encodeOnset(codec: string): Promise<EncodedAudio> {
  const chunks: EncodedAudio = []
  const encoder = new AudioEncoder({
    output: (chunk, metadata) => void chunks.push({ chunk, metadata }),
    error: (error) => {
      throw error
    },
  })
  encoder.configure({ codec, sampleRate: SAMPLE_RATE, numberOfChannels: 1, bitrate: 128_000 })
  const samples = new Float32Array(SAMPLE_RATE)
  for (let i = 0; i < 480; i++) samples[ONSET + i] = 0.8 * Math.sin((i / 48) * Math.PI)
  const data = new AudioData({
    data: samples,
    format: 'f32',
    sampleRate: SAMPLE_RATE,
    numberOfChannels: 1,
    numberOfFrames: SAMPLE_RATE,
    timestamp: 0,
  })
  encoder.encode(data)
  data.close()
  await encoder.flush()
  encoder.close()
  return chunks
}

/** The time in microseconds at which the decoded sound becomes loud. */
async function decodedOnset(config: AudioDecoderConfig, chunks: EncodedAudioChunk[]): Promise<number> {
  const parts: { timestamp: number; samples: Float32Array }[] = []
  const decoder = new AudioDecoder({
    output: (data) => {
      const samples = new Float32Array(data.numberOfFrames)
      data.copyTo(samples, { planeIndex: 0, format: 'f32-planar' })
      parts.push({ timestamp: data.timestamp, samples })
      data.close()
    },
    error: (error) => {
      throw error
    },
  })
  decoder.configure(config)
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush()
  decoder.close()
  for (const { timestamp, samples } of parts) {
    const at = samples.findIndex((sample) => Math.abs(sample) > 0.3)
    if (at >= 0) return timestamp + (at * 1_000_000) / SAMPLE_RATE
  }
  return Number.NaN
}

for (const codec of ['mp4a.40.2', 'opus', 'mp3', 'flac']) {
  for (const { name, Muxer, Demuxer, options } of LAYOUTS) {
    if (Muxer === WebMMuxer && codec !== 'opus') continue
    test(`${name}: ${codec} is heard when it was recorded`, async (t) => {
      const encoded = await encodeOnset(codec)
      const track = { codec, sampleRate: SAMPLE_RATE, numberOfChannels: 1 }
      const mux = (chunks: EncodedAudio) => {
        const muxer = new Muxer(options)
        muxer.addAudioTrack(track)
        for (const { chunk, metadata } of chunks) muxer.addAudioChunk(chunk, metadata)
        const file = muxer.finalize()
        muxer.close()
        return demuxAll(Demuxer, file)
      }
      const file = await mux(encoded)
      const onset = await decodedOnset(file.audioConfig!, file.audio)
      // Codecs smear it a little
      t.true(Math.abs(onset - ONSET_TIME) < 500, `${onset}`)

      // Another file of what was read: from our chunks, and from those of an application
      const decoderConfig = file.audioConfig!
      const again = file.audio.map((chunk, i) => ({ chunk, metadata: i === 0 ? { decoderConfig } : undefined }))
      const plain = again.map(({ chunk, metadata }) => {
        const { type, timestamp, duration } = chunk
        const data = chunkData(chunk)
        return { chunk: new EncodedAudioChunk({ type, timestamp, duration: duration ?? undefined, data }), metadata }
      })
      for (const chunks of [again, plain]) {
        const copy = await mux(chunks)
        const moved = copy.audio.map((chunk, i) => Math.abs(chunk.timestamp - file.audio[i].timestamp))
        t.true(Math.max(...moved) <= 1, `moved by ${Math.max(...moved)}`)
      }
    })
  }
}

/** The value of the first unsigned Matroska element with this id of two bytes. */
function matroskaNumber(file: Uint8Array, id: number): number | undefined {
  const at = Buffer.from(file).indexOf(Buffer.from([id >> 8, id & 0xff]))
  if (at < 0) return undefined
  const length = file[at + 2] & 0x7f
  return Buffer.from(file).readUIntBE(at + 3, length)
}

for (const [codec, delay] of [
  ['opus', 312],
  ['mp4a.40.2', 1024],
] as const) {
  test(`${codec}: files say how much of the start is not to be heard`, async (t) => {
    const encoded = await encodeOnset(codec)
    const mux = (muxer: Mp4Muxer | MkvMuxer) => {
      muxer.addAudioTrack({ codec, sampleRate: SAMPLE_RATE, numberOfChannels: 1 })
      for (const { chunk, metadata } of encoded) muxer.addAudioChunk(chunk, metadata)
      const file = muxer.finalize()
      muxer.close()
      return Buffer.from(file)
    }
    for (const options of [{}, { live: true }]) {
      const file = mux(new MkvMuxer(options))
      const codecDelay = matroskaNumber(file, 0x56aa)
      t.true(Math.abs(codecDelay! - (delay / SAMPLE_RATE) * 1e9) <= 1, `${codecDelay}`)
      t.is(matroskaNumber(file, 0x56bb), codec === 'opus' ? 80_000_000 : undefined, 'SeekPreRoll')
    }
    for (const options of [{}, { fragmented: true }]) {
      const file = mux(new Mp4Muxer(options))
      const edits = findBox(file, 'moov/trak/edts/elst')!
      t.is(file.readUInt32BE(edits.body + 4), 1)
      // Version 1 has 64 bits
      const start =
        file[edits.body] === 1 ? Number(file.readBigInt64BE(edits.body + 16)) : file.readInt32BE(edits.body + 12)
      t.is(start, delay)
    }
  })
}

for (const live of [false, true]) {
  test(`${live ? 'live ' : ''}WebM: the blocks of both tracks are in order`, async (t) => {
    // Chromium's MSE refuses the file otherwise. At this rate some pictures come between the time
    // of an Opus packet and that of its sound, 6.5 ms later.
    const timestamps = Array.from({ length: 60 }, (_, i) => Math.round((i * 1_000_000) / 60))
    const video = await encodeVideo({ codec: 'vp8', framerate: 60 }, { timestamps })
    const audio = await encodeAudio({ codec: 'opus' })
    const muxer = new WebMMuxer({ live })
    muxer.addVideoTrack({ codec: 'vp8', width: WIDTH, height: HEIGHT, framerate: 60 })
    muxer.addAudioTrack({ codec: 'opus', sampleRate: SAMPLE_RATE, numberOfChannels: 2 })
    for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
    for (const { chunk, metadata } of audio) muxer.addAudioChunk(chunk, metadata)
    const file = muxer.finalize()
    muxer.close()

    const blocks: number[] = []
    const demuxer = new WebMDemuxer({
      videoOutput: (chunk) => void blocks.push(chunk.timestamp),
      // A block has the time without the delay
      audioOutput: (chunk) => void blocks.push(chunk.timestamp + 6500),
      error: (error) => t.fail(error.message),
    })
    await demuxer.loadBuffer(file)
    await demuxer.demuxAsync()
    demuxer.close()
    t.is(blocks.length, video.length + audio.length)
    t.deepEqual(
      blocks,
      blocks.toSorted((a, b) => a - b),
    )
  })
}
