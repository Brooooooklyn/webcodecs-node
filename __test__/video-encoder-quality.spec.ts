/**
 * What latencyMode 'quality' gives for the time it takes: pictures at least as good as those of
 * 'realtime' at the same rate, from the first second on. Sizes and samples do not depend on how
 * fast the machine is.
 */

import test from 'ava'

import { VideoFrame } from '../index.js'
import type { VideoEncoderConfig } from '../index.js'
import { decodeOutputs, FRAME_US, openEncoder, samplePsnr } from './helpers/encode.js'
import { av1Encoder, hasPatchedEncoders } from './helpers/ffmpeg-archive.js'

/** Pseudorandom numbers from 0 to 1 */
const random = (x: number, y: number) => {
  let hash = Math.imul(x, 374761393) ^ Math.imul(y, 668265263)
  hash = Math.imul(hash ^ (hash >>> 13), 1274126177)
  return ((hash ^ (hash >>> 16)) >>> 0) / 2 ** 32
}

/** Smooth noise of several sizes, like a landscape, filmed by a hand-held camera with a noisy sensor. */
function landscape(width: number, height: number, count: number): Uint8Array[] {
  const noise = (x: number, y: number) => {
    const [left, top] = [Math.floor(x), Math.floor(y)]
    const [u, v] = [x - left, y - top].map((part) => part * part * (3 - 2 * part))
    const upper = random(left, top) * (1 - u) + random(left + 1, top) * u
    const lower = random(left, top + 1) * (1 - u) + random(left + 1, top + 1) * u
    return upper * (1 - v) + lower * v
  }
  const pan = 2.3
  const margin = 40
  const sceneWidth = Math.ceil(width + pan * count) + 2 * margin
  const sceneHeight = height + 2 * margin
  const scene = new Float32Array(sceneWidth * sceneHeight)
  for (const [size, strength] of [
    [97, 80],
    [31, 60],
    [11, 40],
    [3, 40],
  ]) {
    for (let y = 0; y < sceneHeight; y++) {
      for (let x = 0; x < sceneWidth; x++) scene[y * sceneWidth + x] += strength * noise(x / size, y / size + size)
    }
  }
  return Array.from({ length: count }, (_, index) => {
    const samples = new Uint8Array((width * height * 3) / 2).fill(128)
    const angle = 0.02 * Math.sin(index / 9)
    const [cos, sin] = [Math.cos(angle), Math.sin(angle)]
    for (let y = 0; y < height; y++) {
      for (let x = 0; x < width; x++) {
        const [fromX, fromY] = [x - width / 2, y - height / 2]
        const sceneX = margin + pan * index + width / 2 + fromX * cos - fromY * sin
        const sceneY = margin + height / 2 + fromX * sin + fromY * cos
        const [left, top] = [Math.floor(sceneX), Math.floor(sceneY)]
        const [u, v] = [sceneX - left, sceneY - top]
        const at = top * sceneWidth + left
        const upper = scene[at] * (1 - u) + scene[at + 1] * u
        const lower = scene[at + sceneWidth] * (1 - u) + scene[at + sceneWidth + 1] * u
        const grain = 4 * random(y * width + x, index + 1000)
        samples[y * width + x] = upper * (1 - v) + lower * v + grain
      }
    }
    return samples
  })
}

type Config = VideoEncoderConfig & { bitrate: number }

/** The chunks, and their rate relative to the target. */
async function encode(config: Config, pictures: Uint8Array[]) {
  const { width, height, bitrate } = config
  const handle = openEncoder({ hardwareAcceleration: 'prefer-software', framerate: 30, ...config })
  pictures.forEach((data, index) => {
    const init = { format: 'I420', codedWidth: width, codedHeight: height, timestamp: index * FRAME_US } as const
    handle.encode(new VideoFrame(data, init))
  })
  await handle.encoder.flush()
  handle.encoder.close()
  const bytes = handle.outputs.reduce((sum, { data }) => sum + data.byteLength, 0)
  return { outputs: handle.outputs, rate: (bytes * 8) / ((bitrate * pictures.length) / 30) }
}

/** The PSNR of the luma of each picture, and the mean of them, as well */
async function measure(config: Config, pictures: Uint8Array[]) {
  const { outputs, rate } = await encode(config, pictures)
  const luma = (data: Uint8Array) => data.subarray(0, config.width * config.height)
  const decoded = await decodeOutputs(outputs)
  if (decoded.length !== pictures.length) throw new Error(`${decoded.length} of ${pictures.length} pictures`)
  const each = decoded.map(({ data }, index) => samplePsnr(luma(data), luma(pictures[index]), 8))
  return { rate, each, psnr: each.reduce((sum, value) => sum + value, 0) / each.length }
}

test('quality mode gives better pictures than realtime at the same rate', async (t) => {
  const [width, height] = [480, 272]
  const pictures = landscape(width, height, 45)
  for (const [codec, gain] of [
    ['avc1.64001F', 0.15],
    ['hvc1.1.6.L93.B0', 0.5],
    ['vp8', 0.4],
    ['vp09.00.30.08', 0.15],
    ['av01.0.04M.08', 0],
  ] as const) {
    if (codec.startsWith('av01') && av1Encoder() !== 'libaom') continue
    for (const bitrateMode of ['variable', 'constant'] as const) {
      const config = { codec, width, height, bitrate: 500_000, bitrateMode }
      const quality = await measure({ ...config, latencyMode: 'quality' }, pictures)
      const realtime = await measure({ ...config, latencyMode: 'realtime' }, pictures)
      // Twice the bits are worth about 3 dB
      const gained = quality.psnr - realtime.psnr - 3 * Math.log2(quality.rate / realtime.rate)
      const text = [quality, realtime].map(({ rate, psnr }) => `${rate.toFixed(2)}x ${psnr.toFixed(2)} dB`)
      const label = `${codec} ${bitrateMode}: ${text.join(' | ')}, gained ${gained.toFixed(2)} dB`
      t.log(label)
      t.true(gained > gain - 0.05, label)
      t.true(quality.rate < 1.2, label)
    }
  }
})

test('HEVC pictures that are one coding tree unit wide do not get worse with time', async (t) => {
  // x265 needs a patch for its smallest unit of 16 samples, and the addon avoids the one of 32
  const sizes = [
    [32, 128],
    [32, 32],
    ...(hasPatchedEncoders()
      ? [
          [16, 128],
          [16, 16],
        ]
      : []),
  ]
  for (const [width, height] of sizes) {
    // Everything moves to the top left, so the blocks on the right come from beyond the last corner.
    const [sceneWidth, sceneHeight] = [width + 120, height + 60]
    const [scene] = landscape(sceneWidth, sceneHeight, 1)
    const pictures = Array.from({ length: 60 }, (_, index) => {
      const samples = new Uint8Array((width * height * 3) / 2).fill(128)
      for (let y = 0; y < height; y++) {
        const from = (y + index) * sceneWidth + 2 * index
        samples.set(scene.subarray(from, from + width), y * width)
      }
      return samples
    })
    const config = { codec: 'hvc1.1.6.L93.B0', width, height, bitrate: 1_000_000 }
    for (const latencyMode of ['quality', 'realtime'] as const) {
      const { each } = await measure({ ...config, latencyMode }, pictures)
      const worst = Math.min(...each)
      t.true(worst > 38, `${width}x${height} ${latencyMode}: ${worst.toFixed(1)} dB`)
    }
  }
})

test('VP9 has no key frame every 128 frames, which libvpx pays for on top of the rate', async (t) => {
  const [width, height] = [64, 64]
  const config = { codec: 'vp09.00.10.08', width, height, bitrate: 100_000, latencyMode: 'quality' } as const
  const { outputs } = await encode(config, Array(200).fill(landscape(width, height, 1)[0]))
  t.deepEqual(
    outputs.flatMap(({ type }, index) => (type === 'key' ? [index] : [])),
    [0],
  )
})

test('HEVC has its rate from the start in pictures above 720p', async (t) => {
  // libx265 planned these with 2.5 times the bits they then took
  const [width, height] = [1296, 720]
  const config = { codec: 'hvc1.1.6.L120.B0', width, height, bitrate: 2_000_000, latencyMode: 'quality' } as const
  const { rate } = await encode(config, landscape(width, height, 15))
  t.log(`${rate.toFixed(2)}x`)
  t.true(rate > 0.7 && rate < 1.2, `${rate}`)
})
