/**
 * The videos of WPT's videoDecoder-codec-specific-setup.js: ten chunks each, at the offsets that
 * file gives.
 */

import { readFileSync } from 'node:fs'

import { EncodedVideoChunk } from '../../index.js'
import type { VideoDecoderConfig } from '../../index.js'

type Range = [offset: number, size: number]

interface VideoData {
  src: string
  codec: string
  description?: Range
  chunks: Range[]
  /** Key frames other than the first */
  keys?: number[]
}

/** Chunks that follow each other without a gap. */
const consecutive = (offset: number, sizes: number[]): Range[] =>
  sizes.map((size) => {
    const range: Range = [offset, size]
    offset += size
    return range
  })

const videos = {
  av1: {
    src: 'av1.mp4',
    codec: 'av01.0.04M.08',
    chunks: consecutive(48, [1938, 848, 3, 47, 3, 116, 3, 51, 25, 105]),
  },
  vp8: {
    src: 'vp8.webm',
    codec: 'vp8',
    chunks: [
      [522, 4826],
      [5355, 394],
      [5756, 621],
      [6384, 424],
      [6815, 532],
      [7354, 655],
      [8016, 670],
      [8693, 2413],
      [11113, 402],
      [11522, 686],
    ],
  },
  vp9: {
    src: 'vp9.mp4',
    codec: 'vp09.00.10.08',
    chunks: consecutive(44, [3315, 203, 245, 172, 312, 170, 195, 181, 356, 159]),
  },
  h264_avc: {
    src: 'h264.mp4',
    codec: 'avc1.64000b',
    description: [9490, 45],
    chunks: consecutive(48, [4140, 604, 475, 561, 587, 519, 532, 523, 454, 528]),
  },
  h264_annexb: {
    src: 'h264.annexb',
    codec: 'avc1.64000b',
    chunks: consecutive(0, [4175, 602, 473, 559, 585, 517, 530, 521, 452, 526]),
  },
  h264_sei_avc: {
    src: 'h264_sei.mp4',
    codec: 'avc1.64000b',
    description: [11989, 46],
    chunks: consecutive(48, [4229, 1114, 320, 188, 173, 3694, 936, 345, 213, 210]),
    keys: [5],
  },
  h264_sei_annexb: {
    src: 'h264_sei.annexb',
    codec: 'avc1.64000b',
    chunks: consecutive(0, [4264, 1112, 318, 186, 171, 3729, 934, 343, 211, 208]),
    keys: [5],
  },
  h264_interlaced_avc: {
    src: 'h264_interlaced.mp4',
    codec: 'avc1.64000b',
    description: [7501, 47],
    chunks: consecutive(48, [4091, 949, 260, 134, 111, 660, 197, 96, 159, 277]),
  },
  h264_444_avc: {
    src: 'h264_444.mp4',
    codec: 'avc1.f4000c',
    description: [7546, 42],
    chunks: consecutive(48, [3653, 996, 345, 197, 167, 669, 272, 160, 179, 341]),
  },
  h265_hevc: {
    src: 'h265.mp4',
    codec: 'hev1.1.6.L60.90',
    description: [5821, 2406],
    chunks: consecutive(44, [2515, 279, 327, 329, 308, 292, 352, 296, 216, 344]),
  },
  h265_annexb: {
    src: 'h265.annexb',
    codec: 'hev1.1.6.L60.90',
    chunks: consecutive(0, [4894, 279, 327, 329, 308, 292, 352, 296, 216, 344]),
  },
} satisfies Record<string, VideoData>

export type WptVideoName = keyof typeof videos

export interface WptVideo {
  config: VideoDecoderConfig & { codedWidth: number; codedHeight: number }
  /** The bytes of the chunks */
  data: Uint8Array[]
  /** Chunk i has timestamp i and duration 1 */
  chunks: EncodedVideoChunk[]
  /** Chunk `index` as a delta chunk with bytes overwritten */
  corruptChunk: (index: number) => EncodedVideoChunk
}

export function wptVideo(name: WptVideoName): WptVideo {
  const { src, codec, description, chunks, keys }: VideoData = videos[name]
  const file = readFileSync(new URL(`../fixtures/wpt/${src}`, import.meta.url))
  const read = ([offset, size]: Range) => Uint8Array.from(file.subarray(offset, offset + size))
  const data = chunks.map(read)
  return {
    config: {
      codec,
      codedWidth: 320,
      codedHeight: 240,
      displayAspectWidth: 320,
      displayAspectHeight: 240,
      ...(description && { description: read(description) }),
    },
    data,
    chunks: data.map(
      (bytes, i) =>
        new EncodedVideoChunk({
          type: i === 0 || keys?.includes(i) ? 'key' : 'delta',
          timestamp: i,
          duration: 1,
          data: bytes,
        }),
    ),
    corruptChunk: (index) => {
      const bytes = data[index].slice()
      // "AV1 may require more extensive corruption to trigger decoding errors with some software
      // decoders (e.g., dav1d)."
      const skip = codec.startsWith('av01') ? 2 : 4
      for (let i = 0; i < bytes.length; i += skip) bytes[i] = 0xff
      return new EncodedVideoChunk({ type: 'delta', timestamp: index, data: bytes })
    },
  }
}
