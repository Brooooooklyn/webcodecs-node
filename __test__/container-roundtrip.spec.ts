/**
 * Every codec of every container, through encoder, muxer, demuxer and decoder.
 */

import test from 'ava'

import {
  type EncodedAudioChunk,
  type EncodedVideoChunk,
  MkvDemuxer,
  MkvMuxer,
  Mp4Demuxer,
  Mp4Muxer,
  WebMDemuxer,
  WebMMuxer,
} from '../index.js'
import { chunkData, demuxAll } from './helpers/containers.js'
import {
  decodeAudio,
  decodeVideo,
  type EncodedAudio,
  type EncodedVideo,
  encodeAudio,
  encodeVideo,
  HEIGHT,
  vorbisFixture,
  WIDTH,
} from './helpers/media.js'

const VIDEO_CODECS = {
  h264: 'avc1.42001E',
  h265: 'hev1.1.6.L93.B0',
  vp8: 'vp8',
  vp9: 'vp09.00.10.08',
  av1: 'av01.0.04M.08',
}
const AUDIO_CODECS = { aac: 'mp4a.40.2', opus: 'opus', mp3: 'mp3', flac: 'flac', vorbis: 'vorbis' }
/**
 * Samples at the start that come from the encoder. Its chunks have the timestamp of the input, but
 * their sound comes that much later. A file has the time of the sound.
 */
const ENCODER_DELAY = { aac: 1024, opus: 312, mp3: 1105, flac: 0, vorbis: 0 }
type VideoCodec = keyof typeof VIDEO_CODECS
type AudioCodec = keyof typeof AUDIO_CODECS

const streaming = { bufferCapacity: 1000 }
const CONTAINERS = [
  {
    name: 'MP4',
    Muxer: Mp4Muxer,
    Demuxer: Mp4Demuxer,
    video: ['h264', 'h265', 'av1'],
    audio: ['aac', 'opus', 'mp3', 'flac'],
    layouts: { default: {}, 'fast start': { fastStart: true }, fragmented: { fragmented: true } },
    streamed: { fragmented: true, streaming },
    // Half a sample of audio at 48 kHz. Video timestamps are exact.
    tolerance: 11,
  },
  {
    name: 'WebM',
    Muxer: WebMMuxer,
    Demuxer: WebMDemuxer,
    video: ['vp8', 'vp9', 'av1'],
    audio: ['opus', 'vorbis'],
    layouts: { default: {}, live: { live: true } },
    streamed: { streaming },
    tolerance: 500,
  },
  {
    name: 'MKV',
    Muxer: MkvMuxer,
    Demuxer: MkvDemuxer,
    video: ['h264', 'h265', 'vp8', 'vp9', 'av1'],
    audio: ['aac', 'opus', 'mp3', 'flac', 'vorbis'],
    layouts: { default: {}, live: { live: true } },
    streamed: { live: true, streaming },
    tolerance: 500,
  },
] as const

type AnyMuxer = Mp4Muxer | WebMMuxer | MkvMuxer

// Encoding takes most of the time, and the chunks can be used again.
const cache = new Map<string, Promise<EncodedVideo | EncodedAudio>>()
function cached<T extends EncodedVideo | EncodedAudio>(name: string, make: () => Promise<T>): Promise<T> {
  if (!cache.has(name)) cache.set(name, make())
  return cache.get(name) as Promise<T>
}

const videoChunks = (codec: VideoCodec) => cached(codec, () => encodeVideo({ codec: VIDEO_CODECS[codec] }))

const audioChunks = (codec: AudioCodec) =>
  cached(codec, async () => {
    if (codec !== 'vorbis') return encodeAudio({ codec: AUDIO_CODECS[codec] })
    const { description, chunks } = vorbisFixture()
    const decoderConfig = { codec, sampleRate: 48_000, numberOfChannels: 1, description }
    return chunks.map((chunk, i) => ({ chunk, metadata: i === 0 ? { decoderConfig } : undefined }))
  })

/** The whole file, also when it comes in pieces. */
function finish(muxer: AnyMuxer): Uint8Array {
  const file = muxer.finalize()
  if (!muxer.isStreaming) {
    muxer.close()
    return file
  }
  const parts: Uint8Array[] = [file]
  while (!muxer.isFinished) parts.push(muxer.read() ?? new Uint8Array())
  muxer.close()
  return new Uint8Array(Buffer.concat(parts))
}

/** What containers store of a chunk: AV1 without its temporal delimiters. */
function storedData(chunk: EncodedVideoChunk | EncodedAudioChunk, codec: string): string {
  const data = chunkData(chunk)
  const temporalDelimiter = codec === 'av1' && data[0] === 0x12 && data[1] === 0
  return Buffer.from(temporalDelimiter ? data.subarray(2) : data).toString('base64')
}

/** The furthest that a time moved. */
function drift(before: (number | null)[], after: (number | null)[]): number {
  return Math.max(...before.map((time, i) => Math.abs((time ?? NaN) - (after[i] ?? NaN))))
}

for (const { name, Muxer, Demuxer, video, audio, layouts, streamed, tolerance } of CONTAINERS) {
  for (const [layout, options] of Object.entries({ ...layouts, streamed })) {
    for (const codec of video) {
      test(`${name} (${layout}): ${codec}`, async (t) => {
        const encoded = await videoChunks(codec)
        const muxer = new Muxer(options)
        muxer.addVideoTrack({ codec: VIDEO_CODECS[codec], width: WIDTH, height: HEIGHT })
        for (const { chunk, metadata } of encoded) muxer.addVideoChunk(chunk, metadata)
        const file = await demuxAll(Demuxer, finish(muxer))

        const chunks = encoded.map(({ chunk }) => chunk)
        const timestamps = chunks.map((chunk) => chunk.timestamp)
        t.deepEqual(
          file.video.map((chunk) => storedData(chunk, codec)),
          chunks.map((chunk) => storedData(chunk, codec)),
        )
        t.deepEqual(
          file.video.map((chunk) => chunk.type),
          chunks.map((chunk) => chunk.type),
        )
        t.true(
          drift(
            timestamps,
            file.video.map((chunk) => chunk.timestamp),
          ) <= tolerance,
        )
        t.true(
          drift(
            chunks.map((chunk) => chunk.duration),
            file.video.map((chunk) => chunk.duration),
          ) <= tolerance,
        )

        const config = file.videoConfig!
        t.is(config.codedWidth, WIDTH)
        t.is(config.codedHeight, HEIGHT)
        const decoded = await decodeVideo(config, file.video)
        t.is(decoded.length, chunks.length)
        t.true(
          drift(
            timestamps.toSorted((a, b) => a - b),
            decoded,
          ) <= tolerance,
        )
      })
    }

    for (const codec of audio) {
      test(`${name} (${layout}): ${codec}`, async (t) => {
        const encoded = await audioChunks(codec)
        const { sampleRate, numberOfChannels, description } = encoded[0].metadata!.decoderConfig!
        const track = { codec: AUDIO_CODECS[codec], sampleRate: sampleRate!, numberOfChannels: numberOfChannels! }
        const muxer = new Muxer(options)
        muxer.addAudioTrack(track)
        for (const { chunk, metadata } of encoded) muxer.addAudioChunk(chunk, metadata)
        const file = await demuxAll(Demuxer, finish(muxer))

        // An encoder may end with a chunk that only says how long the stream is
        const chunks = encoded.map(({ chunk }) => chunk).filter((chunk) => chunk.byteLength > 0)
        const delay = (ENCODER_DELAY[codec] * 1_000_000) / sampleRate!
        t.deepEqual(
          file.audio.map((chunk) => storedData(chunk, codec)),
          chunks.map((chunk) => storedData(chunk, codec)),
        )
        t.true(
          drift(
            chunks.map((chunk) => chunk.timestamp - delay),
            file.audio.map((chunk) => chunk.timestamp),
          ) <= tolerance,
        )
        // Matroska does not store it, and FFmpeg rounds it down to its time base.
        // The last chunk is cut to the length of the input where the container can say so.
        t.true(
          drift(
            chunks.slice(0, -1).map((chunk) => chunk.duration),
            file.audio.slice(0, -1).map((chunk) => chunk.duration),
          ) <=
            2 * tolerance,
        )

        const config = file.audioConfig!
        t.is(config.codec, AUDIO_CODECS[codec])
        t.is(config.sampleRate, sampleRate!)
        t.is(config.numberOfChannels, numberOfChannels!)
        t.is(
          await decodeAudio(config, file.audio),
          await decodeAudio({ ...track, description }, chunks),
          'decoded samples',
        )
      })
    }
  }

  test(`${name}: video and audio with descriptions from the chunks`, async (t) => {
    // The description of the second track comes after the first video chunk
    const videoCodec = video.at(-1)!
    const audioCodec = audio.at(-1)!
    const [videos, audios] = await Promise.all([videoChunks(videoCodec), audioChunks(audioCodec)])
    const { sampleRate, numberOfChannels } = audios[0].metadata!.decoderConfig!
    for (const options of [...Object.values(layouts), streamed]) {
      const muxer = new Muxer(options)
      muxer.addVideoTrack({ codec: VIDEO_CODECS[videoCodec], width: WIDTH, height: HEIGHT })
      muxer.addAudioTrack({
        codec: AUDIO_CODECS[audioCodec],
        sampleRate: sampleRate!,
        numberOfChannels: numberOfChannels!,
      })
      for (const { chunk, metadata } of videos) muxer.addVideoChunk(chunk, metadata)
      for (const { chunk, metadata } of audios) muxer.addAudioChunk(chunk, metadata)
      const file = await demuxAll(Demuxer, finish(muxer))
      const label = JSON.stringify(options)
      t.is(file.video.length, videos.length, label)
      t.is(file.audio.length, audios.filter(({ chunk }) => chunk.byteLength > 0).length, label)
      t.is((await decodeVideo(file.videoConfig!, file.video)).length, videos.length, label)
      t.true((await decodeAudio(file.audioConfig!, file.audio)) > 0, label)
    }
  })
}
