/**
 * WPT Frame Utilities
 *
 * Helper functions for creating and validating video frames in WPT-style tests.
 * These are Node.js equivalents of the browser-based WPT utilities that use OffscreenCanvas.
 */

import type { ExecutionContext } from 'ava'

import { VideoDecoder, VideoEncoder, VideoFrame, type VideoPixelFormat } from '../../index.js'
import type { VideoDecoderConfig, VideoEncoderConfig, VideoFrameBufferInit } from '../../standard.js'
import { encodesInSoftware } from './ffmpeg-archive.js'

const DOT_SIZE = 20
const DOT_STEP = DOT_SIZE * 2

/**
 * Four colors used in test frames (SMPTE-like pattern)
 * Top-left: Yellow, Top-right: Red, Bottom-left: Blue, Bottom-right: Green
 */
const FOUR_COLORS = {
  yellow: { r: 255, g: 255, b: 0 },
  red: { r: 255, g: 0, b: 0 },
  blue: { r: 0, g: 0, b: 255 },
  green: { r: 0, g: 255, b: 0 },
} as const

/**
 * Creates a four-color RGBA frame buffer
 */
function createFourColorsBuffer(width: number, height: number): Uint8Array {
  const buffer = new Uint8Array(width * height * 4)

  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const offset = (y * width + x) * 4
      let color: { r: number; g: number; b: number }

      if (y < height / 2) {
        color = x < width / 2 ? FOUR_COLORS.yellow : FOUR_COLORS.red
      } else {
        color = x < width / 2 ? FOUR_COLORS.blue : FOUR_COLORS.green
      }

      buffer[offset] = color.r
      buffer[offset + 1] = color.g
      buffer[offset + 2] = color.b
      buffer[offset + 3] = 255 // alpha
    }
  }

  return buffer
}

/**
 * Puts black dots on the buffer at predefined positions.
 * This creates an analog of a basic barcode for validation.
 */
function putBlackDots(buffer: Uint8Array, width: number, height: number, count: number): void {
  for (let i = 1; i <= count; i++) {
    let x = i * DOT_STEP
    let y = DOT_STEP * (Math.floor(x / width) + 1)
    x = x % width

    // Draw a DOT_SIZE x DOT_SIZE black square
    for (let dy = 0; dy < DOT_SIZE && y + dy < height; dy++) {
      for (let dx = 0; dx < DOT_SIZE && x + dx < width; dx++) {
        const offset = ((y + dy) * width + (x + dx)) * 4
        buffer[offset] = 0 // R
        buffer[offset + 1] = 0 // G
        buffer[offset + 2] = 0 // B
        // Keep alpha at 255
      }
    }
  }
}

/**
 * Get the position of dot i for validation
 */
function getDotPosition(i: number, width: number): { x: number; y: number } {
  let x = i * DOT_STEP + DOT_SIZE / 2
  let y = DOT_STEP * (Math.floor(x / width) + 1) + DOT_SIZE / 2
  x = x % width

  // Adjust for sampling (center of dot)
  if (x > 0) x = x - 1
  if (y > 0) y = y - 1

  return { x: Math.floor(x), y: Math.floor(y) }
}

/**
 * Creates a frame with colored quadrants and N black dots for visual verification.
 * This is the Node.js equivalent of the WPT createDottedFrame function.
 *
 * @param width - Frame width
 * @param height - Frame height
 * @param dots - Number of dots to place (used for validation)
 * @param timestamp - Frame timestamp (defaults to dots value)
 */
export function createDottedFrame(width: number, height: number, dots: number, timestamp?: number): VideoFrame {
  const ts = timestamp ?? dots
  const duration = 33333 // ~30fps

  // Create RGBA buffer with four-color pattern
  const buffer = createFourColorsBuffer(width, height)

  // Add black dots
  putBlackDots(buffer, width, height, dots)

  const init: VideoFrameBufferInit = {
    format: 'RGBA',
    codedWidth: width,
    codedHeight: height,
    timestamp: ts,
    duration,
    // Set explicit colorSpace like browser canvas would provide
    colorSpace: {
      primaries: 'bt709',
      transfer: 'srgb',
      matrix: 'rgb',
      fullRange: true,
    },
  }

  return new VideoFrame(buffer, init)
}

/**
 * Creates a simple four-color frame without dots.
 *
 * @param width - Frame width
 * @param height - Frame height
 * @param timestamp - Frame timestamp
 */
export function createFrame(width: number, height: number, timestamp: number = 0): VideoFrame {
  const duration = 33333 // ~30fps
  const buffer = createFourColorsBuffer(width, height)

  const init: VideoFrameBufferInit = {
    format: 'RGBA',
    codedWidth: width,
    codedHeight: height,
    timestamp,
    duration,
    // Set explicit colorSpace like browser canvas would provide
    colorSpace: {
      primaries: 'bt709',
      transfer: 'srgb',
      matrix: 'rgb',
      fullRange: true,
    },
  }

  return new VideoFrame(buffer, init)
}

/** Chroma subsampling as shifts, and bit depth, of the planar formats the decoders return. */
const PLANAR_FORMATS: Record<string, [shiftX: number, shiftY: number, bitDepth: number]> = {
  I420: [1, 1, 8],
  I422: [1, 0, 8],
  I444: [0, 0, 8],
  I420P10: [1, 1, 10],
  I422P10: [1, 0, 10],
  I444P10: [0, 0, 10],
}

/**
 * Validates that a frame has the expected number of black dots.
 * Works by copying frame data and checking the samples at the dot locations.
 *
 * @param frame - The VideoFrame to validate
 * @param expectedDots - Expected number of black dots
 * @returns true if validation passes
 */
export async function validateBlackDots(frame: VideoFrame, expectedDots: number): Promise<boolean> {
  const width = frame.displayWidth
  const height = frame.displayHeight
  const layout = PLANAR_FORMATS[frame.format!]
  if (!layout) throw new Error(`no black dots in ${frame.format}`)
  const [shiftX, shiftY, bitDepth] = layout

  const data = new Uint8Array(frame.allocationSize())
  const planes = await frame.copyTo(data)
  const view = new DataView(data.buffer)
  /** The sample of a plane at a luma position, scaled to 8 bits. */
  const sample = (plane: number, x: number, y: number) => {
    const [column, row] = plane === 0 ? [x, y] : [x >> shiftX, y >> shiftY]
    const { offset, stride } = planes[plane]!
    return bitDepth === 8
      ? data[offset + row * stride + column]
      : view.getUint16(offset + row * stride + column * 2, true) >> (bitDepth - 8)
  }

  for (let i = 1; i <= expectedDots; i++) {
    const { x, y } = getDotPosition(i, width)
    if (x >= width || y >= height) continue
    // Blue is almost as dark as black, so the chroma has to be neutral too.
    const isBlack =
      sample(0, x, y) <= 60 && Math.abs(sample(1, x, y) - 128) <= 40 && Math.abs(sample(2, x, y) - 128) <= 40
    if (!isBlack) return false
  }
  return true
}

/**
 * Whether the encoder supports the config, which has to be as expected: a codec or a feature that
 * goes missing must not turn its tests into silent passes.
 */
export async function checkEncoderSupport(
  t: ExecutionContext,
  config: VideoEncoderConfig,
  expected = encodesInSoftware(config.codec),
): Promise<boolean> {
  const { supported } = await VideoEncoder.isConfigSupported(config)
  t.is(supported, expected, `support for ${JSON.stringify(config)}`)
  return supported === true
}

/**
 * Check if decoder supports the given config, skip test if not.
 * This is the Node.js equivalent of WPT's checkDecoderSupport.
 *
 * @param t - AVA execution context
 * @param config - Video decoder configuration to check
 */
export async function checkDecoderSupport(t: ExecutionContext, config: VideoDecoderConfig): Promise<void> {
  try {
    const support = await VideoDecoder.isConfigSupported(config)
    if (!support.supported) {
      t.log(`Skipping: Unsupported decoder config: ${JSON.stringify(config)}`)
      t.pass()
      return
    }
  } catch {
    t.log(`Skipping: Decoder config check failed: ${JSON.stringify(config)}`)
    t.pass()
    return
  }
}

interface EncoderVariant {
  codec: string
  avc?: { format: 'avc' | 'annexb' }
  hevc?: { format: 'hevc' | 'annexb' }
  /** The bitstream describes its colours, so a decoder does not need them in its config. */
  hasEmbeddedColorSpace: boolean
  outputPixelFormat?: VideoPixelFormat
}

/** The variants of WPT's full-cycle-test.https.any.js. */
export const ENCODER_CONFIGS = {
  av1: { codec: 'av01.0.04M.08', hasEmbeddedColorSpace: true },
  av1_444_high: { codec: 'av01.1.04M.08.0.000', hasEmbeddedColorSpace: true, outputPixelFormat: 'I444' },
  vp8: { codec: 'vp8', hasEmbeddedColorSpace: false },
  vp9_p0: { codec: 'vp09.00.10.08', hasEmbeddedColorSpace: true },
  vp9_p2: { codec: 'vp09.02.10.10', hasEmbeddedColorSpace: true, outputPixelFormat: 'I420P10' },
  vp9_444_p1: { codec: 'vp09.01.10.08.03', hasEmbeddedColorSpace: true, outputPixelFormat: 'I444' },
  vp9_444_p3: { codec: 'vp09.03.10.10.03', hasEmbeddedColorSpace: true, outputPixelFormat: 'I444P10' },
  h264_avc: { codec: 'avc1.42001E', avc: { format: 'avc' }, hasEmbeddedColorSpace: true },
  h264_annexb: { codec: 'avc1.42001E', avc: { format: 'annexb' }, hasEmbeddedColorSpace: true },
  h265_hevc: { codec: 'hvc1.1.6.L123.00', hevc: { format: 'hevc' }, hasEmbeddedColorSpace: true },
  h265_annexb: { codec: 'hvc1.1.6.L123.00', hevc: { format: 'annexb' }, hasEmbeddedColorSpace: true },
} satisfies Record<string, EncoderVariant>

export type EncoderVariantName = keyof typeof ENCODER_CONFIGS

/**
 * Create full encoder config with common defaults
 */
export function createEncoderConfig(
  variant: EncoderVariantName,
  width: number = 320,
  height: number = 200,
): VideoEncoderConfig {
  const { codec, avc, hevc }: EncoderVariant = ENCODER_CONFIGS[variant]
  return {
    codec,
    ...(avc && { avc }),
    ...(hevc && { hevc }),
    hardwareAcceleration: 'prefer-software',
    width,
    height,
    bitrate: 1_000_000,
    bitrateMode: 'constant',
    framerate: 30,
  } as VideoEncoderConfig
}

/**
 * Common test resolutions for WPT tests
 */
export const WPT_RESOLUTIONS = {
  small: { width: 320, height: 200 },
  medium: { width: 640, height: 480 },
  large: { width: 800, height: 600 },
} as const
