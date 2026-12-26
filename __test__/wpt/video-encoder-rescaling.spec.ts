/**
 * VideoEncoder Rescaling Tests (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * https://github.com/web-platform-tests/wpt/blob/master/webcodecs/video-encoder-rescaling.https.any.js
 *
 * A frame whose size differs from the config is scaled to the config.
 */

import test, { type ExecutionContext } from 'ava'

import { resetHardwareFallbackState, VideoFrame, type VideoPixelFormat } from '../../index.js'
import type { VideoEncoderConfig } from '../../standard.js'
import { decodeFrames, openEncoder } from '../helpers/encode.js'

// Reset hardware fallback state before each test
test.beforeEach(() => {
  resetHardwareFallbackState()
})

const VARIANTS: Record<string, Pick<VideoEncoderConfig, 'codec' | 'avc'>> = {
  AV1: { codec: 'av01.0.04M.08' },
  VP8: { codec: 'vp8' },
  'VP9 Profile 0': { codec: 'vp09.00.10.08' },
  'H.264 AVC': { codec: 'avc1.42001E', avc: { format: 'avc' } },
  'H.264 Annex B': { codec: 'avc1.42001E', avc: { format: 'annexb' } },
}

const SCALES = [
  { from: [64, 64], to: [128, 128] },
  { from: [128, 128], to: [128, 128] },
  { from: [128, 128], to: [64, 64] },
  { from: [32, 32], to: [96, 96] },
  { from: [192, 192], to: [64, 64] },
  { from: [64, 32], to: [128, 64] },
  { from: [128, 256], to: [64, 128] },
  { from: [64, 64], to: [128, 192] },
  { from: [128, 192], to: [64, 64] },
]

type Color = [number, number, number]

/** Top left, top right, bottom left, bottom right */
const FOUR_COLORS: Color[] = [
  [255, 255, 0],
  [255, 0, 0],
  [0, 255, 0],
  [0, 0, 255],
]

const colorAt = (x: number, y: number, width: number, height: number) =>
  (y * 2 >= height ? 2 : 0) + (x * 2 >= width ? 1 : 0)

function rgbToYuv([r, g, b]: Color): Color {
  return [
    Math.floor(r * 0.299 + g * 0.587 + b * 0.114),
    Math.floor(r * -0.168736 + g * -0.331264 + b * 0.5 + 128),
    Math.floor(r * 0.5 + g * -0.418688 + b * -0.081312 + 128),
  ]
}

function fourColors(format: 'RGBX' | 'I420', width: number, height: number): Uint8Array {
  const samples: number[] = []
  if (format === 'RGBX') {
    for (let y = 0; y < height; y++) {
      for (let x = 0; x < width; x++) samples.push(...FOUR_COLORS[colorAt(x, y, width, height)], 0)
    }
    return Uint8Array.from(samples)
  }
  const colors = FOUR_COLORS.map(rgbToYuv)
  for (const [channel, w, h] of [
    [0, width, height],
    [1, width / 2, height / 2],
    [2, width / 2, height / 2],
  ]) {
    for (let y = 0; y < h; y++) {
      for (let x = 0; x < w; x++) samples.push(colors[colorAt(x, y, w, h)][channel])
    }
  }
  return Uint8Array.from(samples)
}

async function rescalingTest(t: ExecutionContext, name: string, format: 'RGBX' | 'I420'): Promise<void> {
  for (const { from, to } of SCALES) {
    const [width, height] = to
    const handle = openEncoder({
      ...VARIANTS[name],
      width,
      height,
      framerate: 30,
      bitrate: 3_000_000,
      // Hardware encoders do not take the smallest sizes.
      hardwareAcceleration: 'prefer-software',
    })
    const frame = new VideoFrame(fourColors(format, from[0], from[1]), {
      format: format as VideoPixelFormat,
      codedWidth: from[0],
      codedHeight: from[1],
      timestamp: 0,
    })
    handle.encode(frame)
    await handle.encoder.flush()
    handle.encoder.close()
    t.deepEqual(handle.errors, [])

    const [decoded] = await decodeFrames(handle.outputs)
    t.is(decoded.displayWidth, width)
    t.is(decoded.displayHeight, height)
    const data = new Uint8Array(decoded.allocationSize({ format: 'RGBX' }))
    const [layout] = await decoded.copyTo(data, { format: 'RGBX' })
    decoded.close()

    let difference = 0
    for (let y = 0; y < height; y++) {
      for (let x = 0; x < width; x++) {
        const color = FOUR_COLORS[colorAt(x, y, width, height)]
        for (let channel = 0; channel < 3; channel++) {
          difference += Math.abs(data[layout!.offset + y * layout!.stride + x * 4 + channel] - color[channel])
        }
      }
    }
    const error = difference / (width * height * 3) / 255
    t.true(error < 0.05, `${from.join('x')} to ${to.join('x')}: ${error}`)
  }
}

for (const name of Object.keys(VARIANTS)) {
  for (const format of ['RGBX', 'I420'] as const) {
    test(`Scaling Image in Encoding: ${name}, ${format}`, (t) => rescalingTest(t, name, format))
  }
}
