/**
 * Whether the streams have the bit rate that the config asks for, second by second.
 *
 * The time of a stream is that of its timestamps, whatever framerate says. All numbers here are
 * bytes, which do not depend on how fast the machine is. The bounds are wide: they are there to
 * find rates that are off by factors of two to eight.
 */

import test from 'ava'

import { VideoFrame } from '../index.js'
import type { VideoEncoderConfig } from '../index.js'
import { decodeOutputs, openEncoder, planarSamples, samplePsnr } from './helpers/encode.js'
import { av1Encoder, hasAv1LayersAndQuantizer, hasPatchedEncoders } from './helpers/ffmpeg-archive.js'

const WIDTH = 320
const HEIGHT = 180

const CODECS = {
  'H.264': 'avc1.64001E',
  HEVC: 'hvc1.1.6.L93.B0',
  VP8: 'vp8',
  VP9: 'vp09.00.21.08',
  AV1: 'av01.0.01M.08',
} as const
type CodecName = keyof typeof CODECS

/** rav1e plans its rate over many more seconds than these streams have. */
const CODEC_NAMES = (Object.keys(CODECS) as CodecName[]).filter((name) => name !== 'AV1' || av1Encoder() === 'libaom')
const MODES = ['constant', 'variable'] as const

interface Phase {
  bitrate: number
  framerate?: number
  seconds: number
  /** Frames per second of the timestamps, or the milliseconds from each frame to the next. */
  frames: number | ((index: number) => number)
}

const PICTURES = 60
const pictures: Uint8Array[] = []
/** Moves to and fro. */
function picture(index: number): Uint8Array {
  const step = index % (2 * PICTURES - 2)
  const position = step < PICTURES ? step : 2 * PICTURES - 2 - step
  return (pictures[position] ??= planarSamples('I420', WIDTH, HEIGHT, position))
}

function timestampsOf({ seconds, frames }: Phase): number[] {
  const timestamps: number[] = []
  let time = 0
  for (let i = 0; time < seconds * 1e6 - 1; i++) {
    timestamps.push(Math.round(time))
    time += typeof frames === 'number' ? 1e6 / frames : frames(i) * 1e3
  }
  return timestamps
}

/** The bit rate of every second relative to the target, by phase, and the times of the key frames. */
async function measure(name: CodecName, overrides: Partial<VideoEncoderConfig>, phases: Phase[]) {
  const configOf = ({ bitrate, framerate }: Phase): VideoEncoderConfig => ({
    codec: CODECS[name],
    width: WIDTH,
    height: HEIGHT,
    hardwareAcceleration: 'prefer-software',
    bitrate,
    ...(framerate === undefined ? {} : { framerate }),
    ...overrides,
  })
  const handle = openEncoder(configOf(phases[0]))
  let start = 0
  let index = 0
  for (const phase of phases) {
    if (start > 0) handle.encoder.configure(configOf(phase))
    for (const time of timestampsOf(phase)) {
      const init = { format: 'I420', codedWidth: WIDTH, codedHeight: HEIGHT, timestamp: start * 1e6 + time } as const
      handle.encode(new VideoFrame(picture(index++), init))
    }
    start += phase.seconds
  }
  await handle.encoder.flush()
  handle.encoder.close()

  start = 0
  const rates = phases.map(({ bitrate, seconds }) => {
    const from = start
    start += seconds
    return Array.from({ length: seconds }, (_, second) => {
      const isInside = (timestamp: number) => Math.floor((timestamp + 1) / 1e6) === from + second
      const bytes = handle.outputs
        .filter((output) => isInside(output.timestamp))
        .reduce((sum, output) => sum + output.data.byteLength, 0)
      return (bytes * 8) / bitrate
    })
  })
  const keyFrames = handle.outputs.filter(({ type }) => type === 'key').map(({ timestamp }) => timestamp / 1e6)
  const errors = handle.errors.map((error) => error.message)
  return { rates, keyFrames, errors }
}

const LATENCIES = ['realtime', 'quality'] as const
const steady = (bitrate: number, frames: number, seconds: number, framerate?: number): Phase => ({
  bitrate,
  frames,
  seconds,
  framerate,
})
const meanOf = (values: number[]) => values.reduce((sum, value) => sum + value, 0) / values.length
const textOf = (rates: number[][]) => rates.map((phase) => phase.map((rate) => rate.toFixed(2)).join(' ')).join(' | ')

/** What a second may miss the target by. The key frame of a new encoder makes its first one uneven. */
const isNear = (name: CodecName, rate: number) =>
  name === 'H.264' ? rate > 0.6 && rate < 1.35 : rate > 0.35 && rate < 1.75

/** For whole streams. A variable rate may save bits on easy pictures, and swings more. */
const isKept = (mode: (typeof MODES)[number], rate: number) =>
  mode === 'constant' ? rate > 0.7 && rate < 1.35 : rate > 0.5 && rate < 1.75

for (const name of CODEC_NAMES) {
  // Enough for this picture at 60 fps, but not more than it can use at 10 fps.
  const bitrate = name === 'AV1' ? 40_000 : 150_000

  for (const bitrateMode of MODES) {
    test(`${name}: ${bitrateMode} reaches a new bit rate within a second`, async (t) => {
      for (const latencyMode of LATENCIES) {
        for (const [from, to] of [
          [400_000, 100_000],
          [100_000, 400_000],
        ]) {
          const phases = [steady(from, 30, 3, 30), steady(to, 30, 3, 30)]
          const { rates, errors } = await measure(name, { latencyMode, bitrateMode }, phases)
          const label = `${latencyMode} ${from} to ${to}: ${textOf(rates)}`
          t.log(label)
          t.deepEqual(errors, [])
          t.true(
            rates[1].every((rate) => isNear(name, rate)),
            label,
          )
        }
      }
    })

    test(`${name}: ${bitrateMode} follows a bit rate that changes every second`, async (t) => {
      const phases = [100, 200, 400, 200, 100].map((kbps) => steady(kbps * 1000, 30, 1, 30))
      const { rates, errors } = await measure(name, { latencyMode: 'realtime', bitrateMode }, phases)
      t.log(textOf(rates))
      t.deepEqual(errors, [])
      t.true(
        rates.every(([rate]) => isNear(name, rate)),
        textOf(rates),
      )
    })

    test(`${name}: ${bitrateMode} keeps its bit rate at any frame rate`, async (t) => {
      for (const latencyMode of LATENCIES) {
        const streams: [string, Phase[]][] = [
          ['no framerate, 10 fps', [steady(bitrate, 10, 5)]],
          ['no framerate, 60 fps', [steady(bitrate, 60, 4)]],
          ['framerate 30, 10 fps', [steady(bitrate, 10, 5, 30)]],
          ['framerate 30, 60 fps', [steady(bitrate, 60, 4, 30)]],
          ['from 15 to 60 fps', [steady(bitrate, 15, 3, 15), steady(bitrate, 60, 4, 60)]],
          ['from 60 to 15 fps', [steady(bitrate, 60, 3, 60), steady(bitrate, 15, 4, 15)]],
        ]
        for (const [stream, phases] of streams) {
          const { rates, errors } = await measure(name, { latencyMode, bitrateMode }, phases)
          const label = `${latencyMode} ${stream}: ${textOf(rates)}`
          t.log(label)
          t.deepEqual(errors, [])
          const settled = meanOf(rates.at(-1)!.slice(2))
          t.true(isKept(bitrateMode, settled), label)
        }
      }
    })

    test(`${name}: ${bitrateMode} spends the time of pauses`, async (t) => {
      // Half a second without a frame after every twenty frames.
      const frames = (index: number) => (index % 20 === 19 ? 500 : 1000 / 30)
      const phases = [{ bitrate, framerate: 30, seconds: 9, frames }]
      const { rates, errors } = await measure(name, { latencyMode: 'realtime', bitrateMode }, phases)
      t.log(textOf(rates))
      t.deepEqual(errors, [])
      t.true(meanOf(rates[0].slice(4)) > 0.7, textOf(rates))
    })
  }
}

/** A page of text: dark marks on white, different on every page. */
function page(number: number): Uint8Array {
  const samples = new Uint8Array(WIDTH * HEIGHT * 1.5).fill(240, 0, WIDTH * HEIGHT).fill(128, WIDTH * HEIGHT)
  let state = number * 7919 + 1
  for (let y = 10; y < HEIGHT - 10; y++) {
    if (y % 24 >= 8) continue
    for (let x = 16; x < WIDTH - 16 - ((number * 37 + y - (y % 24)) % 90); x += 2) {
      state = (state * 1103515245 + 12345) & 0x7fffffff
      if ((state >> 16) % 3 === 0) samples.fill(30, y * WIDTH + x, y * WIDTH + x + 2)
    }
  }
  return samples
}

/**
 * How well every new page comes out, one every `milliseconds`, after five seconds of the first one at
 * 30 fps. With `bitrate` the pages have another one than the config.
 */
async function showPages(config: Partial<VideoEncoderConfig>, pages: number, milliseconds: number, bitrate?: number) {
  const handle = openEncoder({
    width: WIDTH,
    height: HEIGHT,
    hardwareAcceleration: 'prefer-software',
    ...config,
  } as VideoEncoderConfig)
  const still = 150
  let time = 0
  const show = (number: number) => {
    const init = { format: 'I420', codedWidth: WIDTH, codedHeight: HEIGHT, timestamp: Math.round(time) } as const
    handle.encode(new VideoFrame(page(number), init))
  }
  for (let i = 0; i < still; i++, time += 1e6 / 30) show(0)
  if (bitrate) handle.encoder.configure({ width: WIDTH, height: HEIGHT, ...config, bitrate } as VideoEncoderConfig)
  for (let i = 1; i <= pages; i++, time += milliseconds * 1000) show(i)
  await handle.encoder.flush()
  handle.encoder.close()
  const pictures = await decodeOutputs(handle.outputs)
  return pictures.slice(still).map(({ data }, i) => {
    const luma = WIDTH * HEIGHT
    return samplePsnr(data.subarray(0, luma), page(i + 1).subarray(0, luma), 8)
  })
}

test('H.264: no new picture is lost when frames come more slowly or the bit rate rises', async (t) => {
  for (const latencyMode of LATENCIES) {
    for (const bitrateMode of MODES) {
      const config = { codec: CODECS['H.264'], latencyMode, bitrateMode }
      const results = {
        'a page a second after 30 frames': await showPages({ ...config, bitrate: 1_000_000 }, 25, 1000),
        '30 times the bit rate': await showPages({ ...config, bitrate: 100_000 }, 25, 1000 / 30, 3_000_000),
      }
      for (const [change, psnr] of Object.entries(results)) {
        const text = psnr.map((decibels) => decibels.toFixed()).join(' ')
        t.true(psnr.length === 25 && Math.min(...psnr) > 32, `${latencyMode} ${bitrateMode}, ${change}: ${text} dB`)
      }
    }
  }
})

test('VP9 holds a variable rate in quality mode as well', async (t) => {
  const config = { latencyMode: 'quality', bitrateMode: 'variable' } as const
  const { rates } = await measure('VP9', config, [steady(100_000, 30, 8, 30)])
  t.log(textOf(rates))
  t.true(meanOf(rates[0]) < 1.3, textOf(rates))
})

test('H.264 changes its rates without a key frame', async (t) => {
  for (const latencyMode of LATENCIES) {
    for (const bitrateMode of MODES) {
      const phases = [steady(100_000, 30, 1, 30), steady(400_000, 30, 1, 30), steady(100_000, 15, 1, 15)]
      const { keyFrames } = await measure('H.264', { latencyMode, bitrateMode }, phases)
      t.deepEqual(keyFrames, [0], `${latencyMode} ${bitrateMode}`)
    }
  }
})

test('with our patches, VP8, VP9 and AV1 change a constant bit rate without a key frame', async (t) => {
  for (const name of CODEC_NAMES.filter((codec) => ['VP8', 'VP9', 'AV1'].includes(codec))) {
    const phases = [steady(100_000, 30, 1, 30), steady(400_000, 30, 1, 30), steady(100_000, 30, 1, 30)]
    const { keyFrames } = await measure(name, { latencyMode: 'realtime', bitrateMode: 'constant' }, phases)
    t.deepEqual(keyFrames, hasPatchedEncoders() ? [0] : [0, 1, 2], name)
  }
})

test('streams with temporal layers have the bit rate in both modes', async (t) => {
  const names: CodecName[] = ['VP8', 'VP9']
  if (hasPatchedEncoders()) names.push('H.264')
  if (hasAv1LayersAndQuantizer()) names.push('AV1')
  for (const name of names) {
    for (const scalabilityMode of ['L1T2', 'L1T3']) {
      for (const bitrateMode of MODES) {
        const phases = [steady(300_000, 30, 4, 30), steady(100_000, 30, 3, 30)]
        const config = { latencyMode: 'realtime', bitrateMode, scalabilityMode } as const
        const { rates, errors } = await measure(name, config, phases)
        const label = `${name} ${scalabilityMode} ${bitrateMode}: ${textOf(rates)}`
        t.log(label)
        t.deepEqual(errors, [])
        const settled = rates.map((phase) => meanOf(phase.slice(1)))
        t.true(
          settled.every((rate) => isKept('constant', rate)),
          label,
        )
      }
    }
  }
})
