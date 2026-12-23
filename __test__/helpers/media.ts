/**
 * Small encoded streams for container tests, and decoding them again.
 */

import { readFileSync } from 'node:fs'
import { join } from 'node:path'

import {
  AudioData,
  AudioDecoder,
  type AudioDecoderConfig,
  AudioEncoder,
  type AudioEncoderConfig,
  EncodedAudioChunk,
  type EncodedAudioChunkMetadata,
  type EncodedVideoChunk,
  type EncodedVideoChunkMetadata,
  VideoDecoder,
  type VideoDecoderConfig,
  VideoEncoder,
  type VideoEncoderConfig,
  VideoFrame,
  type VideoFrameBufferInit,
} from '../../index.js'

export interface Encoded<Chunk, Metadata> {
  chunk: Chunk
  metadata?: Metadata
}
export type EncodedVideo = Encoded<EncodedVideoChunk, EncodedVideoChunkMetadata>[]
export type EncodedAudio = Encoded<EncodedAudioChunk, EncodedAudioChunkMetadata>[]

export const WIDTH = 160
export const HEIGHT = 96
/** Microseconds per frame, a whole number of milliseconds as Matroska stores them */
export const FRAME_DURATION = 40_000

/** A moving pattern, so that encoders make every kind of frame. */
function pattern(index: number, width: number, height: number, alpha: boolean): Uint8Array {
  const luma = width * height
  const data = new Uint8Array(luma * (alpha ? 2.5 : 1.5))
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      data[y * width + x] = (x + y + index * 7) & 0xff
    }
  }
  data.fill(100 + index, luma, luma * 1.25)
  data.fill(150 - index, luma * 1.25, luma * 1.5)
  data.fill(96, luma * 1.5)
  return data
}

export interface VideoOptions {
  timestamps?: number[]
  keyFrames?: number[]
  frame?: Partial<VideoFrameBufferInit>
}

/** Encode one frame of 40 ms per timestamp, 12 from 0 on unless told otherwise. */
export async function encodeVideo(
  config: { codec: string } & Partial<VideoEncoderConfig>,
  { timestamps, keyFrames = [0], frame }: VideoOptions = {},
): Promise<EncodedVideo> {
  const { width = WIDTH, height = HEIGHT, alpha } = config
  const format = alpha === 'keep' ? 'I420A' : 'I420'
  const chunks: EncodedVideo = []
  let failure: Error | undefined
  const encoder = new VideoEncoder({
    output: (chunk, metadata) => void chunks.push({ chunk, metadata }),
    error: (error) => (failure = error),
  })
  encoder.configure({ width, height, framerate: 25, hardwareAcceleration: 'prefer-software', ...config })
  for (const [i, timestamp] of (timestamps ?? Array.from({ length: 12 }, (_, i) => i * FRAME_DURATION)).entries()) {
    const input = new VideoFrame(pattern(i, width, height, format === 'I420A'), {
      format,
      codedWidth: width,
      codedHeight: height,
      timestamp,
      duration: FRAME_DURATION,
      ...frame,
    })
    encoder.encode(input, { keyFrame: keyFrames.includes(i) })
    input.close()
  }
  await encoder.flush().catch((error) => (failure ??= error))
  if (encoder.state !== 'closed') encoder.close()
  if (failure) throw failure
  return chunks
}

/** Encode half a second of a tone. */
export async function encodeAudio(
  config: { codec: string } & Partial<AudioEncoderConfig>,
  start = 0,
): Promise<EncodedAudio> {
  const { sampleRate = 48_000, numberOfChannels = 2 } = config
  const chunks: EncodedAudio = []
  let failure: Error | undefined
  const encoder = new AudioEncoder({
    output: (chunk, metadata) => void chunks.push({ chunk, metadata }),
    error: (error) => (failure = error),
  })
  encoder.configure({ sampleRate, numberOfChannels, ...config })
  const numberOfFrames = 960
  for (let first = 0; first < sampleRate / 2; first += numberOfFrames) {
    const samples = new Float32Array(numberOfFrames * numberOfChannels)
    for (let i = 0; i < samples.length; i++) {
      const channel = Math.floor(i / numberOfFrames)
      const time = (first + (i % numberOfFrames)) / sampleRate
      samples[i] = 0.3 * Math.sin(2 * Math.PI * 440 * (channel + 1) * time)
    }
    const input = new AudioData({
      data: samples,
      format: 'f32-planar',
      sampleRate,
      numberOfChannels,
      numberOfFrames,
      timestamp: start + Math.round((first * 1_000_000) / sampleRate),
    })
    encoder.encode(input)
    input.close()
  }
  await encoder.flush().catch((error) => (failure ??= error))
  if (encoder.state !== 'closed') encoder.close()
  if (failure) throw failure
  return chunks
}

/** The timestamps of the frames that come out. Throws when the decoder fails. */
export async function decodeVideo(config: VideoDecoderConfig, chunks: EncodedVideoChunk[]): Promise<number[]> {
  const timestamps: number[] = []
  let failure: Error | undefined
  const decoder = new VideoDecoder({
    output: (frame) => {
      timestamps.push(frame.timestamp)
      frame.close()
    },
    error: (error) => (failure = error),
  })
  decoder.configure({ hardwareAcceleration: 'prefer-software', ...config })
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush().catch((error) => (failure ??= error))
  if (decoder.state !== 'closed') decoder.close()
  if (failure) throw failure
  return timestamps
}

/** The number of samples per channel that come out. Throws when the decoder fails. */
export async function decodeAudio(config: AudioDecoderConfig, chunks: EncodedAudioChunk[]): Promise<number> {
  let samples = 0
  let failure: Error | undefined
  const decoder = new AudioDecoder({
    output: (data) => {
      samples += data.numberOfFrames
      data.close()
    },
    error: (error) => (failure = error),
  })
  decoder.configure(config)
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush().catch((error) => (failure ??= error))
  if (decoder.state !== 'closed') decoder.close()
  if (failure) throw failure
  return samples
}

/** The packets of an Ogg file with one stream. */
export function oggPackets(file: Uint8Array): Uint8Array[] {
  const view = new DataView(file.buffer, file.byteOffset, file.byteLength)
  const packets: Uint8Array[] = []
  let parts: Uint8Array[] = []
  for (let page = 0; page < file.length; ) {
    const segments = view.getUint8(page + 26)
    let at = page + 27 + segments
    for (const size of file.subarray(page + 27, at)) {
      parts.push(file.subarray(at, at + size))
      at += size
      // A shorter segment ends the packet
      if (size < 255) {
        packets.push(new Uint8Array(Buffer.concat(parts)))
        parts = []
      }
    }
    page = at
  }
  return packets
}

/** Samples in each packet of `fixtures/wpt/sfx-vorbis.ogg`, which has no field for it */
const VORBIS_PACKET_SAMPLES = [128, 128, 576, 1024, 1024, 1024, 192]

/**
 * A Vorbis stream from a file, since no encoder makes one, with the description
 * that the WebCodecs registration defines: two lacing sizes, then the three
 * headers of the stream.
 */
export function vorbisFixture(): { description: Uint8Array; chunks: EncodedAudioChunk[] } {
  const file = readFileSync(join(import.meta.dirname, '../fixtures/wpt/sfx-vorbis.ogg'))
  const [identification, comment, setup, ...packets] = oggPackets(file)
  // Bytes of 255 that end with a smaller one
  const lacing = (size: number) => [...Buffer.alloc(Math.floor(size / 255), 255), size % 255]
  const sizes = Uint8Array.from([2, ...lacing(identification.length), ...lacing(comment.length)])
  const description = new Uint8Array(Buffer.concat([sizes, identification, comment, setup]))

  let samples = 0
  const microseconds = (count: number) => Math.round((count * 1_000_000) / 48_000)
  const chunks = packets.map((data, i) => {
    const timestamp = microseconds(samples)
    samples += VORBIS_PACKET_SAMPLES[i]
    return new EncodedAudioChunk({ type: 'key', timestamp, duration: microseconds(samples) - timestamp, data })
  })
  return { description, chunks }
}
