/**
 * Encoder and decoder configurations for every video codec
 */

import type { VideoEncoderConfig, VideoDecoderConfig } from '../../standard.js'

/** Supported codec types */
export type CodecType = 'h264' | 'h265' | 'vp8' | 'vp9' | 'av1'

/** The codec string and the name of every video codec */
export const CodecRegistry: Record<CodecType, { codecString: string; name: string }> = {
  h264: { codecString: 'avc1.42001E', name: 'H.264/AVC' }, // Baseline profile, level 3.0
  h265: { codecString: 'hev1.1.6.L93.B0', name: 'H.265/HEVC' }, // Main profile
  vp8: { codecString: 'vp8', name: 'VP8' },
  vp9: { codecString: 'vp09.00.10.08', name: 'VP9' }, // Profile 0, level 1.0
  av1: { codecString: 'av01.0.01M.08', name: 'AV1' }, // Main profile, level 2.0
}

type Quality = 'low' | 'medium' | 'high'

/** Bit rates of common picture sizes */
const Bitrates: { pixels: number; rates: Record<Quality, number> }[] = [
  { pixels: 128 * 96, rates: { low: 100_000, medium: 200_000, high: 400_000 } },
  { pixels: 256 * 144, rates: { low: 200_000, medium: 400_000, high: 800_000 } },
  { pixels: 320 * 240, rates: { low: 300_000, medium: 600_000, high: 1_200_000 } },
  { pixels: 640 * 480, rates: { low: 500_000, medium: 1_000_000, high: 2_000_000 } },
  { pixels: 1280 * 720, rates: { low: 1_500_000, medium: 3_000_000, high: 6_000_000 } },
  { pixels: 1920 * 1080, rates: { low: 3_000_000, medium: 6_000_000, high: 12_000_000 } },
  { pixels: 3840 * 2160, rates: { low: 10_000_000, medium: 20_000_000, high: 40_000_000 } },
]

/** The bit rate of the most similar size */
function getRecommendedBitrate(width: number, height: number, quality: Quality): number {
  const distance = (entry: { pixels: number }) => Math.abs(entry.pixels - width * height)
  return Bitrates.reduce((a, b) => (distance(b) < distance(a) ? b : a)).rates[quality]
}

/** A frame beyond the size limit of its level is not supported, in Chrome neither. */
function h264CodecString(width: number, height: number): string {
  const macroblocks = Math.ceil(width / 16) * Math.ceil(height / 16)
  if (macroblocks <= 1620) return CodecRegistry.h264.codecString
  return macroblocks <= 8192 ? 'avc1.420028' : 'avc1.420034'
}

/**
 * Create an encoder configuration for a specific codec
 */
export function createEncoderConfig(
  codec: CodecType,
  width: number,
  height: number,
  {
    quality = 'medium',
    hardwareAcceleration = 'no-preference',
  }: { quality?: Quality; hardwareAcceleration?: VideoEncoderConfig['hardwareAcceleration'] } = {},
): VideoEncoderConfig {
  return {
    codec: codec === 'h264' ? h264CodecString(width, height) : CodecRegistry[codec].codecString,
    width,
    height,
    bitrate: getRecommendedBitrate(width, height, quality),
    framerate: 30,
    hardwareAcceleration,
    latencyMode: 'quality',
  }
}

/**
 * Create a decoder configuration for a specific codec
 */
export function createDecoderConfig(
  codec: CodecType,
  size: { codedWidth?: number; codedHeight?: number } = {},
): VideoDecoderConfig {
  return {
    codec: CodecRegistry[codec].codecString,
    codedWidth: size.codedWidth,
    codedHeight: size.codedHeight,
    hardwareAcceleration: 'no-preference',
  }
}

/**
 * Get all codec types for iteration
 */
export function getAllCodecs(): CodecType[] {
  return Object.keys(CodecRegistry) as CodecType[]
}
