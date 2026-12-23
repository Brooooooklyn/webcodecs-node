/**
 * Helpers for the encoder tests: deterministic frames, and encode and decode in one call.
 */

import { EncodedVideoChunk, VideoDecoder, VideoEncoder, VideoFrame } from '../../index.js'
import type {
  EncodedVideoChunkMetadata,
  VideoColorSpaceInit,
  VideoEncoderConfig,
  VideoEncoderEncodeOptions,
  VideoPixelFormat,
} from '../../index.js'
import { waitFor } from './wpt-utils.js'

export const FRAME_US = 33_333

interface YuvLayout {
  bitDepth: number
  /** Chroma subsampling as shifts. */
  shiftX: number
  shiftY: number
  alpha?: boolean
}

const YUV_LAYOUTS: Partial<Record<VideoPixelFormat, YuvLayout>> = {
  I420: { bitDepth: 8, shiftX: 1, shiftY: 1 },
  I420A: { bitDepth: 8, shiftX: 1, shiftY: 1, alpha: true },
  I422: { bitDepth: 8, shiftX: 1, shiftY: 0 },
  I444: { bitDepth: 8, shiftX: 0, shiftY: 0 },
  I420P10: { bitDepth: 10, shiftX: 1, shiftY: 1 },
  I420AP10: { bitDepth: 10, shiftX: 1, shiftY: 1, alpha: true },
  I422P10: { bitDepth: 10, shiftX: 1, shiftY: 0 },
  I444P10: { bitDepth: 10, shiftX: 0, shiftY: 0 },
  I420P12: { bitDepth: 12, shiftX: 1, shiftY: 1 },
  I422P12: { bitDepth: 12, shiftX: 1, shiftY: 0 },
  I444P12: { bitDepth: 12, shiftX: 0, shiftY: 0 },
}

export interface FrameInit {
  timestamp?: number
  duration?: number
  colorSpace?: VideoColorSpaceInit
}

/** The samples of a textured picture that moves with `index`, tightly packed. */
export function planarSamples(format: VideoPixelFormat, width: number, height: number, index: number): Uint8Array {
  const layout = YUV_LAYOUTS[format]
  if (!layout) throw new Error(`no generator for ${format}`)
  const { bitDepth, shiftX, shiftY, alpha } = layout
  const max = 2 ** bitDepth - 1
  const samples: number[] = []
  const plane = (w: number, h: number, scale: number, phase: number) => {
    for (let y = 0; y < h; y++) {
      for (let x = 0; x < w; x++) {
        const u = x * scale + 2 * index
        const v = y * scale + index
        const texture = ((u * 73856093) ^ (v * 19349663)) & 15
        const wave = Math.sin((u + phase) / 9) * Math.cos((v + phase) / 13)
        samples.push(Math.round(((128 + 70 * wave + texture) / 255) * max))
      }
    }
  }
  plane(width, height, 1, 0)
  const chromaWidth = (width + shiftX) >> shiftX
  const chromaHeight = (height + shiftY) >> shiftY
  plane(chromaWidth, chromaHeight, 1 << shiftX, 40)
  plane(chromaWidth, chromaHeight, 1 << shiftX, 90)
  if (alpha) plane(width, height, 1, 150)
  return bitDepth === 8 ? Uint8Array.from(samples) : new Uint8Array(Uint16Array.from(samples).buffer)
}

export function movingFrame(
  format: VideoPixelFormat,
  width: number,
  height: number,
  index: number,
  init: FrameInit = {},
): VideoFrame {
  return new VideoFrame(planarSamples(format, width, height, index), {
    format,
    codedWidth: width,
    codedHeight: height,
    timestamp: init.timestamp ?? index * FRAME_US,
    duration: init.duration,
    colorSpace: init.colorSpace,
  })
}

export function solidRgba(
  width: number,
  height: number,
  [r, g, b]: [number, number, number],
  timestamp = 0,
): VideoFrame {
  const data = new Uint8Array(width * height * 4)
  for (let i = 0; i < data.length; i += 4) data.set([r, g, b, 255], i)
  return new VideoFrame(data, { format: 'RGBA', codedWidth: width, codedHeight: height, timestamp })
}

export interface Output {
  chunk: EncodedVideoChunk
  data: Uint8Array
  type: 'key' | 'delta'
  timestamp: number
  metadata?: EncodedVideoChunkMetadata
}

export interface EncoderHandle {
  encoder: VideoEncoder
  outputs: Output[]
  errors: Error[]
  encode: (frame: VideoFrame, options?: VideoEncoderEncodeOptions) => void
  /** Wait until `count` chunks came out, without a flush. */
  received: (count: number) => Promise<void>
}

export function openEncoder(config: VideoEncoderConfig): EncoderHandle {
  const outputs: Output[] = []
  const errors: Error[] = []
  const encoder = new VideoEncoder({
    output: (chunk, metadata) => {
      const data = new Uint8Array(chunk.byteLength)
      chunk.copyTo(data)
      outputs.push({ chunk, data, type: chunk.type, timestamp: chunk.timestamp, metadata })
    },
    error: (error) => errors.push(error),
  })
  encoder.configure(config)
  return {
    encoder,
    outputs,
    errors,
    encode: (frame, options) => {
      encoder.encode(frame, options)
      frame.close()
    },
    received: (count) =>
      waitFor(
        () => outputs.length >= count || errors.length > 0,
        `${count} chunks from ${config.codec}, got ${outputs.length}`,
        240_000,
      ),
  }
}

/** Encode `count` moving frames in the given format and flush. */
export async function encodeMovingFrames(
  config: VideoEncoderConfig,
  count: number,
  optionsOf: (index: number) => VideoEncoderEncodeOptions | undefined = () => undefined,
  format: VideoPixelFormat = 'I420',
  init: FrameInit = {},
): Promise<EncoderHandle> {
  const handle = openEncoder(config)
  for (let i = 0; i < count; i++) {
    handle.encode(movingFrame(format, config.width, config.height, i, init), optionsOf(i))
  }
  if (handle.errors.length === 0) await handle.encoder.flush().catch(() => {})
  if (handle.encoder.state !== 'closed') handle.encoder.close()
  return handle
}

export interface DecodedPicture {
  timestamp: number
  format: VideoPixelFormat | null
  data: Uint8Array
  colorSpace: VideoColorSpaceInit
}

/**
 * Decode chunks in software; the decoder config is the last one that came with them in `source`.
 * A hardware decoder may return another pixel format or refuse small pictures.
 */
export async function decodeFrames(outputs: Output[], source: Output[] = outputs): Promise<VideoFrame[]> {
  const frames: VideoFrame[] = []
  const errors: Error[] = []
  const decoder = new VideoDecoder({ output: (frame) => frames.push(frame), error: (error) => errors.push(error) })
  let configured: unknown
  for (const output of outputs) {
    const before = source.slice(0, source.indexOf(output) + 1).findLast((entry) => entry.metadata?.decoderConfig)
    const config = before?.metadata?.decoderConfig
    if (config && config !== configured) {
      if (configured) await decoder.flush()
      decoder.configure({ ...config, hardwareAcceleration: 'prefer-software' })
      configured = config
    }
    decoder.decode(output.chunk)
  }
  await decoder.flush()
  decoder.close()
  if (errors.length > 0) throw errors[0]
  return frames
}

/** The samples of the frames, which are closed. */
export async function decodeOutputs(outputs: Output[], source: Output[] = outputs): Promise<DecodedPicture[]> {
  const pictures: DecodedPicture[] = []
  for (const frame of await decodeFrames(outputs, source)) {
    const data = new Uint8Array(frame.allocationSize())
    await frame.copyTo(data)
    pictures.push({
      timestamp: frame.timestamp,
      format: frame.format,
      data,
      colorSpace: frame.colorSpace?.toJSON() as VideoColorSpaceInit,
    })
    frame.close()
  }
  return pictures
}

/** PSNR of two equally laid out sample buffers. */
export function samplePsnr(a: Uint8Array, b: Uint8Array, bitDepth: number): number {
  if (a.byteLength !== b.byteLength) throw new Error(`different sizes: ${a.byteLength} and ${b.byteLength}`)
  const view = (data: Uint8Array) => (bitDepth === 8 ? data : new Uint16Array(data.slice().buffer))
  const x = view(a)
  const y = view(b)
  let sum = 0
  for (let i = 0; i < x.length; i++) sum += (x[i] - y[i]) ** 2
  return 10 * Math.log10((2 ** bitDepth - 1) ** 2 / Math.max(sum / x.length, 1e-6))
}
