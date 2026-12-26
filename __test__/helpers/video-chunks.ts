/**
 * Encoded video for decoder tests: made with VideoEncoder or read from a fixture.
 */

import { readFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

import { EncodedVideoChunk, Mp4Demuxer, VideoDecoder, VideoEncoder, VideoFrame } from '../../index.js'
import type { VideoDecoderConfig, VideoEncoderConfig } from '../../index.js'

const fixtures = path.join(path.dirname(fileURLToPath(import.meta.url)), '../fixtures')

export interface Video {
  /** Asks for a software decoder. A hardware decoder may return other pixel formats. */
  config: VideoDecoderConfig
  chunks: EncodedVideoChunk[]
}

/** Software encoders without B-frames, for the five codecs. */
export const videoCodecs = {
  h264: { codec: 'avc1.42001E' },
  hevc: { codec: 'hvc1.1.6.L93.B0' },
  vp8: { codec: 'vp8' },
  vp9: { codec: 'vp09.00.10.08' },
  av1: { codec: 'av01.0.04M.08' },
} as const

/** A gray I420 frame whose brightness tells its number. */
function numberedFrame(n: number, width: number, height: number): VideoFrame {
  const luma = width * height
  const data = new Uint8Array(luma + (luma >> 1)).fill(128)
  data.fill(32 + ((n * 8) % 192), 0, luma)
  return new VideoFrame(data, {
    format: 'I420',
    codedWidth: width,
    codedHeight: height,
    timestamp: n * 1000,
    duration: 1000,
  })
}

/** Encodes frames `from` to `from + count - 1`; frame n has timestamp n * 1000. */
export async function encodeVideo(
  config: Partial<VideoEncoderConfig> & { codec: string },
  count: number,
  from = 0,
  frame: (n: number, width: number, height: number) => VideoFrame = numberedFrame,
): Promise<Video> {
  const { width = 320, height = 192 } = config
  const chunks: EncodedVideoChunk[] = []
  let decoderConfig: VideoDecoderConfig | undefined
  let error: Error | undefined
  const encoder = new VideoEncoder({
    output: (chunk, metadata) => {
      chunks.push(chunk)
      decoderConfig ??= metadata?.decoderConfig as VideoDecoderConfig | undefined
    },
    error: (e) => (error = e),
  })
  encoder.configure({
    width,
    height,
    bitrate: 1_000_000,
    framerate: 30,
    latencyMode: 'realtime',
    hardwareAcceleration: 'prefer-software',
    ...config,
  })
  for (let n = from; n < from + count; n++) {
    const input = frame(n, width, height)
    encoder.encode(input, { keyFrame: n === from })
    input.close()
  }
  await encoder.flush()
  encoder.close()
  if (error) throw error
  if (!decoderConfig) throw new Error('No decoderConfig')
  return { config: { ...decoderConfig, hardwareAcceleration: 'prefer-software' }, chunks }
}

/** The first chunks of an MP4 fixture. */
export async function readVideo(fixture: string, count?: number): Promise<Video> {
  const chunks: EncodedVideoChunk[] = []
  let error: Error | undefined
  const demuxer = new Mp4Demuxer({
    videoOutput: (chunk) => {
      if (count === undefined || chunks.length < count) chunks.push(chunk)
    },
    error: (e) => (error = e),
  })
  await demuxer.loadBuffer(new Uint8Array(readFileSync(path.join(fixtures, fixture))))
  const config = demuxer.videoDecoderConfig
  await demuxer.demuxAsync()
  demuxer.close()
  if (error) throw error
  if (!config) throw new Error(`${fixture} has no video`)
  return { config: { ...config, hardwareAcceleration: 'prefer-software' }, chunks }
}

/** A decoder that collects its frames and errors. Closes the frames when `close()` is called. */
export function collectingDecoder() {
  const frames: VideoFrame[] = []
  const errors: Error[] = []
  const decoder = new VideoDecoder({
    output: (frame) => frames.push(frame),
    error: (e) => errors.push(e),
  })
  return {
    decoder,
    frames,
    errors,
    timestamps: () => frames.map((frame) => frame.timestamp),
    close: () => {
      for (const frame of frames) frame.close()
      if (decoder.state !== 'closed') decoder.close()
    },
  }
}

/** Decodes a whole video. Rejects when the decoder reports an error. */
export async function decodeVideo(video: Video): Promise<VideoFrame[]> {
  const { decoder, frames, errors } = collectingDecoder()
  decoder.configure(video.config)
  for (const chunk of video.chunks) decoder.decode(chunk)
  await decoder.flush()
  decoder.close()
  if (errors.length > 0) throw errors[0]
  return frames
}

/** The average of each plane of a frame. */
export async function planeAverages(frame: VideoFrame): Promise<number[]> {
  const data = new Uint8Array(frame.allocationSize())
  const layout = await frame.copyTo(data)
  return layout.map(({ offset }, i) => {
    const plane = data.subarray(offset, layout[i + 1]?.offset ?? data.length)
    return plane.reduce((sum, value) => sum + value, 0) / plane.length
  })
}

/** Chunks as they come from JS: with no more than the WebCodecs members. */
export function copyChunk(
  chunk: EncodedVideoChunk,
  change?: Partial<{ type: 'key' | 'delta'; data: Uint8Array; timestamp: number }>,
): EncodedVideoChunk {
  const data = new Uint8Array(chunk.byteLength)
  chunk.copyTo(data)
  return new EncodedVideoChunk({
    type: chunk.type,
    timestamp: chunk.timestamp,
    duration: chunk.duration ?? undefined,
    data,
    ...change,
  })
}

export function chunkData(chunk: EncodedVideoChunk): Uint8Array {
  const data = new Uint8Array(chunk.byteLength)
  chunk.copyTo(data)
  return data
}

/** NAL units with start codes of 3 or 4 bytes */
export function splitAnnexb(data: Uint8Array): Buffer[] {
  const bytes = Buffer.from(data).toString('latin1')
  // oxlint-disable-next-line no-control-regex
  const startCode = /\0?\0\0\x01/
  return bytes
    .split(startCode)
    .slice(1)
    .map((nal) => Buffer.from(nal, 'latin1'))
}

export const joinAnnexb = (nals: Uint8Array[]): Buffer =>
  Buffer.concat(nals.flatMap((nal) => [Buffer.from([0, 0, 0, 1]), nal]))

/**
 * An avcC whose SPS (High profile, no scaling lists) has no VUI, so that nothing tells how far the
 * stream reorders.
 */
export function withoutVui(avcc: Uint8Array): Uint8Array {
  const length = (avcc[6] << 8) | avcc[7]
  const rbsp: number[] = []
  let zeros = 0
  for (const byte of avcc.subarray(8, 8 + length)) {
    if (zeros >= 2 && byte === 3) {
      zeros = 0
      continue
    }
    zeros = byte === 0 ? zeros + 1 : 0
    rbsp.push(byte)
  }

  const bits = rbsp.flatMap((byte) => Array.from({ length: 8 }, (_, i) => (byte >> (7 - i)) & 1))
  let position = 32 // NAL header, profile, constraints, level
  const u = (count: number) => {
    let value = 0
    for (let i = 0; i < count; i++) value = value * 2 + bits[position++]
    return value
  }
  const ue = () => {
    let count = 0
    while (u(1) === 0) count++
    return 2 ** count - 1 + u(count)
  }
  ue() // seq_parameter_set_id
  ue() // chroma_format_idc
  ue() // bit_depth_luma_minus8
  ue() // bit_depth_chroma_minus8
  u(1) // qpprime_y_zero_transform_bypass_flag
  if (rbsp[1] !== 100 || u(1) !== 0) throw new Error('Unexpected SPS')
  ue() // log2_max_frame_num_minus4
  if (ue() !== 0) throw new Error('Unexpected pic_order_cnt_type')
  ue() // log2_max_pic_order_cnt_lsb_minus4
  ue() // max_num_ref_frames
  u(1) // gaps_in_frame_num_value_allowed_flag
  ue() // pic_width_in_mbs_minus1
  ue() // pic_height_in_map_units_minus1
  if (u(1) === 0) u(1) // frame_mbs_only_flag, mb_adaptive_frame_field_flag
  u(1) // direct_8x8_inference_flag
  if (u(1) === 1) for (let i = 0; i < 4; i++) ue()

  const stripped = [...bits.slice(0, position), 0, 1]
  while (stripped.length % 8 !== 0) stripped.push(0)
  const sps: number[] = []
  zeros = 0
  for (let i = 0; i < stripped.length; i += 8) {
    const byte = parseInt(stripped.slice(i, i + 8).join(''), 2)
    if (zeros >= 2 && byte <= 3) {
      sps.push(3)
      zeros = 0
    }
    zeros = byte === 0 ? zeros + 1 : 0
    sps.push(byte)
  }
  return Uint8Array.from([
    ...avcc.subarray(0, 6),
    sps.length >> 8,
    sps.length & 0xff,
    ...sps,
    ...avcc.subarray(8 + length),
  ])
}
