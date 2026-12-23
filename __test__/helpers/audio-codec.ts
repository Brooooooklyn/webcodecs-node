/**
 * Encode and decode whole signals, for tests about the stream as a whole
 */

import {
  AudioData,
  AudioDecoder,
  AudioEncoder,
  EncodedAudioChunk,
  type AudioDecoderConfig,
  type AudioEncoderConfig,
  type EncodedAudioChunkMetadata,
} from '../../index.js'

export type Signal = (frame: number, channel: number) => number

/** A different tone in every channel */
export const tones =
  (sampleRate: number, amplitude = 0.4): Signal =>
  (frame, channel) =>
    amplitude * Math.sin((2 * Math.PI * (300 + 170 * channel) * frame) / sampleRate)

/** Deterministic noise */
export function noise(amplitude = 0.5, seed = 1): Signal {
  return (frame, channel) => {
    let x = (frame * 31 + channel * 7919 + seed * 104729) >>> 0
    x = Math.imul(x ^ (x >>> 15), 0x2c1b3c6d)
    x = Math.imul(x ^ (x >>> 12), 0x297a2d39)
    return (((x ^ (x >>> 15)) >>> 0) / 2 ** 31 - 1) * amplitude
  }
}

export function audioData(
  signal: Signal,
  init: { sampleRate: number; numberOfChannels: number; start?: number; frames: number; timestamp: number },
): AudioData {
  const { sampleRate, numberOfChannels, start = 0, frames, timestamp } = init
  const data = new Float32Array(frames * numberOfChannels)
  for (let i = 0; i < frames; i++) {
    for (let channel = 0; channel < numberOfChannels; channel++) {
      data[i * numberOfChannels + channel] = signal(start + i, channel)
    }
  }
  return new AudioData({ format: 'f32', sampleRate, numberOfFrames: frames, numberOfChannels, timestamp, data })
}

export interface Encoded {
  chunks: EncodedAudioChunk[]
  /** The metadata of every chunk */
  metadata: Array<EncodedAudioChunkMetadata | undefined>
  decoderConfig: AudioDecoderConfig
}

/** Feed `frames` frames of the signal to a configured encoder */
export function encodeSignal(
  encoder: AudioEncoder,
  signal: Signal,
  init: { sampleRate: number; numberOfChannels: number; frames: number; timestamp?: number; step?: number },
): void {
  const { sampleRate, numberOfChannels, frames, timestamp = 0, step = 1000 } = init
  for (let start = 0; start < frames; start += step) {
    const data = audioData(signal, {
      sampleRate,
      numberOfChannels,
      start,
      frames: Math.min(step, frames - start),
      timestamp: timestamp + Math.floor((start * 1_000_000) / sampleRate),
    })
    encoder.encode(data)
    data.close()
  }
}

/** Encode a signal from start to end; an error callback makes it reject */
export async function encodeAll(
  config: AudioEncoderConfig,
  signal: Signal,
  init: { frames: number; timestamp?: number; step?: number },
): Promise<Encoded> {
  const chunks: EncodedAudioChunk[] = []
  const metadata: Encoded['metadata'] = []
  const errors: Error[] = []
  const encoder = new AudioEncoder({
    output: (chunk, meta) => {
      chunks.push(chunk)
      metadata.push(meta)
    },
    error: (error) => errors.push(error),
  })
  encoder.configure(config)
  encodeSignal(encoder, signal, { ...config, ...init })
  await encoder.flush()
  encoder.close()
  if (errors.length > 0) throw errors[0]
  return { chunks, metadata, decoderConfig: metadata[0]?.decoderConfig as unknown as AudioDecoderConfig }
}

export interface Decoded {
  /** Timestamp and length of every output */
  outputs: Array<{ timestamp: number; frames: number; duration: number }>
  format: string
  sampleRate: number
  /** The samples of each channel */
  channels: Float32Array[]
}

export function collectAudio(outputs: AudioData[]): Decoded {
  const total = outputs.reduce((sum, data) => sum + data.numberOfFrames, 0)
  const channels = Array.from({ length: outputs[0]?.numberOfChannels ?? 0 }, () => new Float32Array(total))
  let position = 0
  for (const data of outputs) {
    for (const [planeIndex, channel] of channels.entries()) {
      data.copyTo(channel.subarray(position, position + data.numberOfFrames), { planeIndex, format: 'f32-planar' })
    }
    position += data.numberOfFrames
  }
  const result = {
    outputs: outputs.map((data) => ({
      timestamp: data.timestamp,
      frames: data.numberOfFrames,
      duration: data.duration,
    })),
    format: outputs[0]?.format as string,
    sampleRate: outputs[0]?.sampleRate,
    channels,
  }
  for (const data of outputs) data.close()
  return result
}

/** Decode a stream from start to end; an error callback makes it reject */
export async function decodeAll(config: AudioDecoderConfig, chunks: EncodedAudioChunk[]): Promise<Decoded> {
  const outputs: AudioData[] = []
  const errors: Error[] = []
  const decoder = new AudioDecoder({
    output: (data) => outputs.push(data),
    error: (error) => errors.push(error),
  })
  decoder.configure(config)
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush()
  decoder.close()
  if (errors.length > 0) throw errors[0]
  return collectAudio(outputs)
}

export function chunkBytes(chunk: EncodedAudioChunk): Uint8Array {
  const bytes = new Uint8Array(chunk.byteLength)
  chunk.copyTo(bytes)
  return bytes
}

/** Signal to noise ratio in dB of `output`, delayed by `delay` frames */
export function signalToNoise(signal: Signal, channel: number, output: Float32Array, delay: number, frames: number) {
  let power = 0
  let error = 0
  for (let i = 0; i < frames; i++) {
    const expected = signal(i, channel)
    power += expected ** 2
    error += (expected - output[i + delay]) ** 2
  }
  return 10 * Math.log10(power / error)
}
