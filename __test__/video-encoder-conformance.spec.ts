/**
 * What the encoders really do with a VideoEncoderConfig.
 *
 * These tests look at the encoded bitstream and at the decoded pictures instead of the values the
 * library reports, so a setting that is accepted but never reaches the codec library fails here.
 */

import test from 'ava'
import type { ExecutionContext } from 'ava'

import { EncodedVideoChunk, resetHardwareFallbackState, VideoEncoder, VideoFrame } from '../index.js'
import type { VideoColorSpaceInit, VideoEncoderConfig, VideoEncoderEncodeOptions, VideoPixelFormat } from '../index.js'
import {
  colorNames,
  isAnnexB,
  parseAv1,
  parseAvc,
  parseHevc,
  parseVp9,
  splitNalUnits,
  x264Settings,
  type StreamParameters,
} from './helpers/bitstream.js'
import {
  decodeOutputs,
  FRAME_US,
  encodeMovingFrames,
  movingFrame,
  openEncoder,
  planarSamples,
  samplePsnr,
  solidRgba,
  type EncoderHandle,
  type Output,
} from './helpers/encode.js'
import {
  av1Encoder,
  encodesInSoftware,
  hasAv1LayersAndQuantizer,
  hasPatchedEncoders,
  RAV1E_DELAY,
} from './helpers/ffmpeg-archive.js'

test.beforeEach(() => {
  resetHardwareFallbackState()
})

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
const CODEC_NAMES = Object.keys(CODECS) as CodecName[]

const isRav1e = (name: CodecName) => name === 'AV1' && av1Encoder() === 'rav1e'

function configOf(name: CodecName, overrides: Partial<VideoEncoderConfig> = {}): VideoEncoderConfig {
  return {
    codec: CODECS[name],
    width: WIDTH,
    height: HEIGHT,
    bitrate: 600_000,
    framerate: 30,
    hardwareAcceleration: 'prefer-software',
    ...overrides,
  } as VideoEncoderConfig
}

const typesOf = (outputs: Output[]) => outputs.map((output) => (output.type === 'key' ? 'K' : '.')).join('')
const bytesOf = (outputs: Output[]) => outputs.reduce((sum, output) => sum + output.data.byteLength, 0)
const configsOf = (outputs: Output[]) =>
  outputs.flatMap((output) => (output.metadata?.decoderConfig ? [output.metadata.decoderConfig] : []))

function assertNoErrors(t: ExecutionContext, handle: EncoderHandle) {
  t.deepEqual(
    handle.errors.map((error) => error.message),
    [],
  )
}

/** Stream parameters from the bitstream itself. */
function streamParameters(outputs: Output[]): StreamParameters {
  const { metadata, data } = outputs[0]
  const { codec, description } = metadata!.decoderConfig!
  if (codec.startsWith('avc')) return parseAvc(description ?? data)
  if (codec.startsWith('h')) return parseHevc(description ?? data)
  if (codec.startsWith('vp09')) return parseVp9(data)
  return parseAv1(data)
}

/** supported, plus proof that configure() and encode() agree with the answer. */
async function supportOf(t: ExecutionContext, config: VideoEncoderConfig): Promise<boolean> {
  const { supported } = await VideoEncoder.isConfigSupported(config)
  const handle = openEncoder(config)
  let failure: unknown
  if (handle.encoder.state === 'configured') {
    handle.encode(movingFrame('I420', Math.min(config.width, 4096), Math.min(config.height, 4096), 0))
  }
  await handle.encoder.flush().catch((error: unknown) => {
    failure = error
  })
  const label = JSON.stringify(config)
  if (supported) {
    t.is(failure, undefined, `${label} is supported, so encoding must work`)
    t.is(handle.outputs.length, 1, label)
    handle.encoder.close()
  } else {
    t.is(handle.encoder.state, 'closed', `${label} is not supported, so configure() must fail`)
    t.is(handle.errors[0]?.name, 'NotSupportedError', label)
    t.is(handle.outputs.length, 0, label)
  }
  return supported === true
}

// ---------------------------------------------------------------------------------------------
// Latency
// ---------------------------------------------------------------------------------------------

for (const name of CODEC_NAMES) {
  test(`${name}: realtime returns every chunk without a flush and adds no periodic key frames`, async (t) => {
    const handle = openEncoder(configOf(name, { latencyMode: 'realtime' }))
    const held = isRav1e(name) ? RAV1E_DELAY : 0
    for (let i = 0; i < 40; i++) {
      handle.encode(movingFrame('I420', WIDTH, HEIGHT, i))
      if (i < held + 3) await handle.received(i + 1 - held)
    }
    await handle.received(40 - held)
    if (held > 0) await handle.encoder.flush()
    assertNoErrors(t, handle)
    t.is(typesOf(handle.outputs), `K${'.'.repeat(39)}`)
    t.deepEqual(
      handle.outputs.map((output) => output.timestamp),
      Array.from({ length: 40 }, (_, i) => i * 33_333),
    )
    handle.encoder.close()
  })

  test(`${name}: forced key frames come out as asked, in both latency modes`, async (t) => {
    const wanted = new Set([0, 1, 2, 5, 9, 21])
    for (const latencyMode of ['realtime', 'quality'] as const) {
      const handle = await encodeMovingFrames(configOf(name, { latencyMode }), 24, (i) => ({
        keyFrame: wanted.has(i) && i > 0,
      }))
      assertNoErrors(t, handle)
      const keys = handle.outputs.filter((output) => output.type === 'key').map((output) => output.timestamp / 33_333)
      t.deepEqual(keys, [...wanted], latencyMode)
      // A chunk marked "key" must really be a place where decoding can start.
      const from = handle.outputs.findIndex((output) => output.timestamp === 9 * 33_333)
      const pictures = await decodeOutputs(handle.outputs.slice(from), handle.outputs)
      t.is(pictures[0].timestamp, 9 * 33_333, latencyMode)
      t.is(pictures.length, 15, latencyMode)
    }
  })
}

test('quality mode reorders frames in HEVC only, and has no early periodic key frames', async (t) => {
  for (const name of CODEC_NAMES) {
    const handle = await encodeMovingFrames(configOf(name, { latencyMode: 'quality' }), 40)
    assertNoErrors(t, handle)
    const order = handle.outputs.map((output) => output.timestamp)
    const ascending = order.toSorted((a, b) => a - b)
    if (name === 'HEVC') t.notDeepEqual(order, ascending, name)
    else t.deepEqual(order, ascending, name)
    t.is(typesOf(handle.outputs), `K${'.'.repeat(39)}`, name)
  }
})

// ---------------------------------------------------------------------------------------------
// Rate control
// ---------------------------------------------------------------------------------------------

/**
 * For tests that compare the bytes of two encodes. Those of x264 depend on the timing of its threads
 * when it has a rate to keep: each codes a slice, and looks at how large the others are so far.
 * Pictures this low get one thread.
 */
const REPEATABLE = { width: 160, height: 96, bitrate: 200_000 }

test('bitrateMode defaults to variable, and constant is a different, constrained mode', async (t) => {
  for (const name of CODEC_NAMES) {
    const run = async (bitrateMode?: 'constant' | 'variable') => {
      const config = configOf(name, { ...REPEATABLE, bitrateMode, latencyMode: 'realtime' })
      const handle = await encodeMovingFrames(config, 24)
      assertNoErrors(t, handle)
      return handle.outputs.map((output) => Buffer.from(output.data).toString('base64'))
    }
    const [implicit, variable, constant] = [await run(), await run('variable'), await run('constant')]
    t.deepEqual(implicit, variable, `${name}: the default is variable`)
    t.notDeepEqual(constant, variable, `${name}: constant is not the same as variable`)
  }
})

test('x264 receives the rate control, latency and profile of the config', async (t) => {
  const settings = async (overrides: Partial<VideoEncoderConfig>) => {
    const handle = await encodeMovingFrames(configOf('H.264', overrides), 2)
    assertNoErrors(t, handle)
    return x264Settings(handle.outputs[0].data)
  }
  const constant = await settings({ bitrateMode: 'constant', latencyMode: 'realtime', bitrate: 500_000 })
  t.is(constant.rc, 'cbr')
  t.is(constant.bitrate, '500')
  t.is(constant.vbv_maxrate, '500')
  t.is(constant.rc_lookahead, '0')
  t.is(constant.bframes, '0')
  const variable = await settings({ bitrateMode: 'variable', latencyMode: 'quality', bitrate: 500_000 })
  // With a peak above its bit rate x264 could never change that again. The buffer sets how far a
  // variable rate may vary.
  t.is(variable.rc, 'cbr')
  t.is(variable.vbv_maxrate, '500')
  t.is(constant.vbv_bufsize, '500')
  t.is(variable.vbv_bufsize, '2000')
  t.is(variable.bframes, '0')
})

test('a fractional frame rate reaches the encoder', async (t) => {
  const handle = await encodeMovingFrames(configOf('H.264', { framerate: 29.97 }), 2)
  assertNoErrors(t, handle)
  const settings = x264Settings(handle.outputs[0].data)
  t.is(settings.bitrate, '600')
  const slow = await encodeMovingFrames(configOf('VP9', { framerate: 0.5 }), 2)
  assertNoErrors(t, slow)
  t.is(slow.outputs.length, 2)
})

// ---------------------------------------------------------------------------------------------
// Per-frame quantizer
// ---------------------------------------------------------------------------------------------

const QUANTIZER: Partial<Record<CodecName, { member: 'avc' | 'hevc' | 'vp9' | 'av1'; low: number; high: number }>> = {
  'H.264': { member: 'avc', low: 18, high: 44 },
  HEVC: { member: 'hevc', low: 18, high: 44 },
  VP9: { member: 'vp9', low: 48, high: 220 },
  AV1: { member: 'av1', low: 48, high: 220 },
}

for (const name of ['H.264', 'HEVC', 'VP9', 'AV1'] as const) {
  test(`${name}: bitrateMode quantizer honours the value of every frame`, async (t) => {
    const config = configOf(name, { bitrateMode: 'quantizer', bitrate: undefined })
    const { member, low, high } = QUANTIZER[name]!
    const supported = await supportOf(t, config)
    t.is(supported, name === 'AV1' ? hasAv1LayersAndQuantizer() : true)
    if (!supported) return

    const quantizer = (value: number): VideoEncoderEncodeOptions => ({ [member]: { quantizer: value } })
    const run = async (optionsOf: (i: number) => VideoEncoderEncodeOptions) => {
      const handle = await encodeMovingFrames({ ...config, latencyMode: 'realtime' }, 12, optionsOf)
      assertNoErrors(t, handle)
      t.is(handle.outputs.length, 12)
      return handle.outputs
    }
    const fine = await run(() => quantizer(low))
    const coarse = await run(() => quantizer(high))
    t.true(bytesOf(fine) > 4 * bytesOf(coarse), `${bytesOf(fine)} and ${bytesOf(coarse)} bytes`)

    const luma = WIDTH * HEIGHT
    const quality = async (outputs: Output[]) =>
      (await decodeOutputs(outputs)).map((picture) =>
        samplePsnr(
          picture.data.subarray(0, luma),
          planarSamples('I420', WIDTH, HEIGHT, picture.timestamp / 33_333).subarray(0, luma),
          8,
        ),
      )
    // The value of each frame counts, not only the first one.
    const mixed = await quality(await run((i) => quantizer(i % 2 === 0 ? low : high)))
    const [fineQuality, coarseQuality] = [await quality(fine), await quality(coarse)]
    for (const [i, psnr] of mixed.entries()) {
      if (i % 2 === 0) t.true(psnr > fineQuality[i] - 3, `frame ${i}: ${psnr} dB, ${fineQuality[i]} dB expected`)
    }
    t.true(Math.min(...fineQuality) > Math.max(...coarseQuality) + 5)
  })
}

// The encoders keep the alpha picture apart. Only our patches give it the quantizer.
for (const name of ['VP9', 'HEVC'] as const) {
  test(`${name}: the quantizer of a frame counts for its alpha picture too`, async (t) => {
    const config = configOf(name, { alpha: 'keep', bitrateMode: 'quantizer', bitrate: undefined })
    const { member, low, high } = QUANTIZER[name]!
    const supported = await supportOf(t, config)
    t.is(supported, hasPatchedEncoders())
    // Either of the two is always possible.
    t.true(await supportOf(t, { ...config, alpha: 'discard' }))
    t.true(await supportOf(t, { ...config, bitrateMode: 'variable' }))
    if (!supported) {
      const handle = await encodeMovingFrames(config, 1)
      t.regex(handle.errors[0].message, /alpha picture.*bitrateMode.*alpha to "discard"/)
      return
    }

    const qualityOf = async (value: number) => {
      const handle = await encodeMovingFrames(config, 4, () => ({ [member]: { quantizer: value } }), 'I420A')
      assertNoErrors(t, handle)
      const pictures = await decodeOutputs(handle.outputs)
      t.is(pictures.length, 4)
      const alphaOf = (samples: Uint8Array) => samples.subarray(-WIDTH * HEIGHT)
      return pictures.map(({ format, data }, i) => {
        t.is(format, 'I420A')
        return samplePsnr(alphaOf(data), alphaOf(planarSamples('I420A', WIDTH, HEIGHT, i)), 8)
      })
    }
    const [fine, coarse] = [await qualityOf(low), await qualityOf(high)]
    t.true(Math.min(...fine) > Math.max(...coarse) + 5, `${fine.join()} and ${coarse.join()} dB`)
  })
}

/**
 * libvpx has 64 quantizers for the 256 q indexes. Chrome rounds up to the next one. Without our
 * patches libvpx cannot be told to go above 220, or 219 in key frames.
 */
function libvpxQIndex(quantizer: number, isKey: boolean): number {
  if (!hasPatchedEncoders() && quantizer > 216) return isKey ? 219 : 220
  return quantizer <= 244 ? Math.ceil(quantizer / 4) * 4 : quantizer <= 249 ? 249 : 255
}

test('VP9: the quantizer of each frame is the q index in the bitstream', async (t) => {
  const jumps = [80, 255, 1, 133, 180, 20, 246, 0, 128, 220, 16, 60, 240, 224, 4, 217, 96, 232, 32, 248]
  for (const latencyMode of ['realtime', 'quality'] as const) {
    const config = configOf('VP9', { latencyMode, bitrateMode: 'quantizer', bitrate: undefined })
    const quantizerOf = (i: number) => jumps[i % jumps.length]
    const handle = await encodeMovingFrames(config, 50, (i) => ({
      keyFrame: i % 11 === 5,
      vp9: { quantizer: quantizerOf(i) },
    }))
    assertNoErrors(t, handle)
    const frames = handle.outputs.map((output) => parseVp9(output.data))
    t.deepEqual(
      frames.map(({ baseQIndex }) => baseQIndex),
      frames.map(({ isKey }, i) => libvpxQIndex(quantizerOf(i), isKey)),
      latencyMode,
    )
  }
})

test('VP9: a larger quantizer never takes more bytes', async (t) => {
  for (const latencyMode of ['realtime', 'quality'] as const) {
    const config = configOf('VP9', { latencyMode, bitrateMode: 'quantizer', bitrate: undefined })
    let least = { key: Infinity, all: Infinity }
    for (const quantizer of [100, 184, 216, 220, 230, 240, 250, 255]) {
      const handle = await encodeMovingFrames(config, 26, (i) => ({ keyFrame: i === 17, vp9: { quantizer } }))
      assertNoErrors(t, handle)
      const { outputs } = handle
      t.is(typesOf(outputs), `K${'.'.repeat(16)}K${'.'.repeat(8)}`)
      const size = { key: bytesOf(outputs.filter(({ type }) => type === 'key')), all: bytesOf(outputs) }
      const label = `${latencyMode} ${quantizer}: ${JSON.stringify(size)}, least so far ${JSON.stringify(least)}`
      // A coarser picture can leave more for the frames after it.
      t.true(size.key <= least.key && size.all <= 1.2 * least.all, label)
      least = { key: size.key, all: Math.min(size.all, least.all) }
    }
  }
})

test('a per-frame quantizer has no effect outside bitrateMode quantizer', async (t) => {
  for (const [name, { member }] of Object.entries(QUANTIZER) as [CodecName, { member: string }][]) {
    const run = async (options?: VideoEncoderEncodeOptions) => {
      const config = configOf(name, { ...REPEATABLE, latencyMode: 'realtime' })
      const handle = await encodeMovingFrames(config, 8, () => options)
      assertNoErrors(t, handle)
      return handle.outputs.map((output) => Buffer.from(output.data).toString('base64'))
    }
    t.deepEqual(await run({ [member]: { quantizer: 1 } }), await run(), name)
  }
})

test('VP8 has no per-frame quantizer in WebCodecs, so bitrateMode quantizer is not supported', async (t) => {
  t.false(await supportOf(t, configOf('VP8', { bitrateMode: 'quantizer', bitrate: undefined })))
})

// ---------------------------------------------------------------------------------------------
// Temporal layers
// ---------------------------------------------------------------------------------------------

const LAYER_PATTERN = { L1T2: [0, 1, 0, 1], L1T3: [0, 2, 1, 2] } as const

for (const name of CODEC_NAMES) {
  for (const mode of ['L1T2', 'L1T3'] as const) {
    test(`${name}: ${mode} layers can be dropped without touching the others`, async (t) => {
      const config = configOf(name, { scalabilityMode: mode, latencyMode: 'realtime' })
      const supported = await supportOf(t, config)
      const expected = {
        'H.264': hasPatchedEncoders(),
        HEVC: false,
        VP8: true,
        VP9: true,
        AV1: hasAv1LayersAndQuantizer(),
      }
      t.is(supported, expected[name])
      if (!supported) return

      // A forced key frame in the middle of a period restarts the pattern.
      const restart = 11
      const handle = await encodeMovingFrames(config, 24, (i) => ({ keyFrame: i === restart }))
      assertNoErrors(t, handle)
      const ids = handle.outputs.map((output) => output.metadata?.svc?.temporalLayerId)
      const wanted = Array.from(
        { length: 24 },
        (_, i) => LAYER_PATTERN[mode][(i >= restart ? i - restart : i) % LAYER_PATTERN[mode].length],
      )
      t.deepEqual(ids, wanted)
      t.is(typesOf(handle.outputs), Array.from({ length: 24 }, (_, i) => (i % restart || i > 11 ? '.' : 'K')).join(''))

      const all = await decodeOutputs(handle.outputs)
      t.is(all.length, 24)
      const layers = mode === 'L1T2' ? 2 : 3
      for (let kept = 1; kept < layers; kept++) {
        const subset = handle.outputs.filter((_, i) => wanted[i] < kept)
        const pictures = await decodeOutputs(subset, handle.outputs)
        t.is(pictures.length, subset.length)
        for (const picture of pictures) {
          const reference = all.find((entry) => entry.timestamp === picture.timestamp)
          t.true(
            Buffer.from(picture.data).equals(reference!.data),
            `${picture.timestamp} decodes the same without the layers above ${kept - 1}`,
          )
        }
      }
    })
  }
}

/**
 * A picture with much detail in which blocks of all sizes move in all directions, some of them with
 * a turn or a zoom.
 */
function busyPicture(width: number, height: number, index: number): Uint8Array {
  const samples = new Uint8Array(width * height * 1.5).fill(128)
  const angle = Math.sin(index / 40) / 4
  const zoom = 1 + Math.sin(index / 25) / 20
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const [dx, dy] = [x - width / 2, y - height / 2]
      const isMiddle = dx * dx + dy * dy < (height / 3) ** 2
      const u = isMiddle ? (dx * Math.cos(angle) - dy * Math.sin(angle)) * zoom + index : x + 3 * index
      const v = isMiddle ? (dx * Math.sin(angle) + dy * Math.cos(angle)) * zoom : y + 2 * Math.sin(index / 7)
      const noise = Math.sin(Math.floor(u / 3) * 12.9898 + Math.floor(v / 3) * 78.233) * 43758.5453
      samples[y * width + x] = 128 + 60 * Math.sin(u / 11) * Math.cos(v / 9) + 10 * (noise - Math.floor(noise) - 0.5)
    }
  }
  return samples
}

test('AV1: a long stream with three layers decodes, and does without the upper ones', async (t) => {
  if (!hasAv1LayersAndQuantizer()) return t.pass('needs the patched FFmpeg')
  const [width, height, frames] = [320, 192, 300]
  const handle = openEncoder(configOf('AV1', { width, height, scalabilityMode: 'L1T3', latencyMode: 'realtime' }))
  const init = { format: 'I420', codedWidth: width, codedHeight: height } as const
  for (let i = 0; i < frames; i++) {
    const timestamp = i * FRAME_US
    handle.encode(new VideoFrame(busyPicture(width, height, i), { ...init, timestamp }))
  }
  await handle.encoder.flush()
  handle.encoder.close()
  assertNoErrors(t, handle)
  const all = await decodeOutputs(handle.outputs)
  t.is(all.length, frames)
  for (const kept of [0, 1]) {
    const lower = handle.outputs.filter(({ metadata }) => metadata!.svc!.temporalLayerId! <= kept)
    const pictures = await decodeOutputs(lower, handle.outputs)
    t.is(pictures.length, lower.length)
    const wrong = pictures.filter(({ timestamp, data }) => !Buffer.from(data).equals(all[timestamp / FRAME_US].data))
    t.is(wrong.length, 0, `pictures that differ without the layers above ${kept}`)
  }
})

test('scalability modes without droppable layers are refused', async (t) => {
  const modes = ['L1T4', 'L2T1', 'L2T2', 'L2T1_KEY', 'L2T2h', 'L3T3', 'S2T1', 'S3T3', 'L9T9', 'nonsense', '']
  for (const name of CODEC_NAMES) {
    for (const scalabilityMode of modes) {
      t.false(await supportOf(t, configOf(name, { scalabilityMode })), `${name} ${scalabilityMode}`)
    }
    t.true(await supportOf(t, configOf(name, { scalabilityMode: 'L1T1' })), `${name} L1T1`)
  }
})

// ---------------------------------------------------------------------------------------------
// configure() and flush() on a running encoder
// ---------------------------------------------------------------------------------------------

for (const name of CODEC_NAMES) {
  test(`${name}: configure() on a running encoder loses no frame`, async (t) => {
    for (const latencyMode of ['quality', 'realtime'] as const) {
      const configs = [
        configOf(name, { latencyMode }),
        configOf(name, { latencyMode, bitrate: 300_000 }),
        configOf(name, { latencyMode, bitrate: 300_000, width: 160, height: 96 }),
        configOf(name, { latencyMode }),
      ]
      const handle = openEncoder(configs[0])
      let index = 0
      for (const [step, config] of configs.entries()) {
        if (step > 0) handle.encoder.configure(config)
        for (let i = 0; i < 9; i++, index++) {
          handle.encode(movingFrame('I420', config.width, config.height, index))
        }
      }
      await handle.encoder.flush()
      assertNoErrors(t, handle)
      const label = `${name} ${latencyMode}`
      t.is(handle.outputs.length, 36, label)
      // Reordering stays inside the frames of one configuration.
      for (let step = 0; step < 4; step++) {
        const group = handle.outputs.slice(step * 9, step * 9 + 9).map((output) => output.timestamp / 33_333)
        t.deepEqual(
          group.toSorted((a, b) => a - b),
          Array.from({ length: 9 }, (_, i) => step * 9 + i),
          `${label}, configuration ${step}`,
        )
      }
      const sizes = configsOf(handle.outputs).map((config) => `${config.codedWidth}x${config.codedHeight}`)
      t.deepEqual([...new Set(sizes)], ['320x180', '160x96'], label)
      const pictures = await decodeOutputs(handle.outputs)
      t.is(pictures.length, 36, label)
      handle.encoder.close()
    }
  })

  test(`${name}: flush() causes a key frame only if the encoder has to start again`, async (t) => {
    const handle = openEncoder(configOf(name, { latencyMode: 'realtime' }))
    for (let i = 0; i < 20; i++) {
      handle.encode(movingFrame('I420', WIDTH, HEIGHT, i))
      if (i % 5 === 4) {
        await handle.encoder.flush()
        t.is(handle.outputs.length, i + 1)
      }
    }
    await handle.encoder.flush()
    assertNoErrors(t, handle)
    // rav1e always holds frames, and takes none after it gave them all out.
    t.is(typesOf(handle.outputs), isRav1e(name) ? 'K....'.repeat(4) : `K${'.'.repeat(19)}`)
    t.is(configsOf(handle.outputs).length, 1, 'the decoder config did not change')
    t.is((await decodeOutputs(handle.outputs)).length, 20)
    handle.encoder.close()
  })
}

test('flush() with buffered frames returns them all and the encoder goes on', async (t) => {
  for (const name of CODEC_NAMES) {
    const handle = openEncoder(configOf(name, { latencyMode: 'quality' }))
    for (let i = 0; i < 18; i++) {
      handle.encode(movingFrame('I420', WIDTH, HEIGHT, i))
      if (i % 6 === 5) {
        await handle.encoder.flush()
        t.is(handle.outputs.length, i + 1, name)
      }
    }
    assertNoErrors(t, handle)
    t.is(configsOf(handle.outputs).length, 1, `${name}: the decoder config did not change`)
    t.is((await decodeOutputs(handle.outputs)).length, 18, name)
    handle.encoder.close()
  }
})

// ---------------------------------------------------------------------------------------------
// Profile, level, bit depth and chroma
// ---------------------------------------------------------------------------------------------

interface StreamCase {
  codec: string
  input: VideoPixelFormat
  expected: Pick<StreamParameters, 'profile' | 'bitDepth' | 'chroma'> & { level?: number }
}

const STREAM_CASES: StreamCase[] = [
  { codec: 'avc1.42001E', input: 'I420', expected: { profile: 66, level: 30, bitDepth: 8, chroma: '4:2:0' } },
  { codec: 'avc1.42E01F', input: 'I420', expected: { profile: 66, level: 31, bitDepth: 8, chroma: '4:2:0' } },
  { codec: 'avc1.4D4028', input: 'I420', expected: { profile: 77, level: 40, bitDepth: 8, chroma: '4:2:0' } },
  { codec: 'avc1.640033', input: 'I420', expected: { profile: 100, level: 51, bitDepth: 8, chroma: '4:2:0' } },
  { codec: 'avc1.6E001E', input: 'I420P10', expected: { profile: 110, level: 30, bitDepth: 10, chroma: '4:2:0' } },
  { codec: 'avc1.7A001E', input: 'I422P10', expected: { profile: 122, level: 30, bitDepth: 10, chroma: '4:2:2' } },
  { codec: 'avc1.F4001E', input: 'I444', expected: { profile: 244, level: 30, bitDepth: 8, chroma: '4:4:4' } },
  { codec: 'hvc1.1.6.L93.B0', input: 'I420', expected: { profile: 1, level: 93, bitDepth: 8, chroma: '4:2:0' } },
  { codec: 'hev1.1.6.L120.90', input: 'I420', expected: { profile: 1, level: 120, bitDepth: 8, chroma: '4:2:0' } },
  { codec: 'hvc1.2.4.L93.B0', input: 'I420P10', expected: { profile: 2, level: 93, bitDepth: 10, chroma: '4:2:0' } },
  { codec: 'hvc1.4.10.L93.9E.08', input: 'I444', expected: { profile: 4, bitDepth: 8, chroma: '4:4:4' } },
  { codec: 'hvc1.4.10.L93.9C.08', input: 'I444P10', expected: { profile: 4, bitDepth: 10, chroma: '4:4:4' } },
  { codec: 'hvc1.4.10.L93.9D.08', input: 'I422P10', expected: { profile: 4, bitDepth: 10, chroma: '4:2:2' } },
  { codec: 'vp09.00.21.08', input: 'I420', expected: { profile: 0, bitDepth: 8, chroma: '4:2:0' } },
  { codec: 'vp09.01.21.08.03', input: 'I444', expected: { profile: 1, bitDepth: 8, chroma: '4:4:4' } },
  { codec: 'vp09.01.21.08.02', input: 'I422', expected: { profile: 1, bitDepth: 8, chroma: '4:2:2' } },
  { codec: 'vp09.02.21.10', input: 'I420P10', expected: { profile: 2, bitDepth: 10, chroma: '4:2:0' } },
  { codec: 'vp09.02.21.12', input: 'I420P12', expected: { profile: 2, bitDepth: 12, chroma: '4:2:0' } },
  { codec: 'vp09.03.21.10.03', input: 'I444P10', expected: { profile: 3, bitDepth: 10, chroma: '4:4:4' } },
  { codec: 'av01.0.01M.08', input: 'I420', expected: { profile: 0, bitDepth: 8, chroma: '4:2:0' } },
  { codec: 'av01.0.01M.10', input: 'I420P10', expected: { profile: 0, bitDepth: 10, chroma: '4:2:0' } },
  { codec: 'av01.1.01M.08.0.000', input: 'I444', expected: { profile: 1, bitDepth: 8, chroma: '4:4:4' } },
  { codec: 'av01.1.01M.10.0.000', input: 'I444P10', expected: { profile: 1, bitDepth: 10, chroma: '4:4:4' } },
]

for (const { codec, input, expected } of STREAM_CASES) {
  test(`${codec}: the bitstream has this profile and keeps the precision of ${input}`, async (t) => {
    const config: VideoEncoderConfig = {
      codec,
      width: WIDTH,
      height: HEIGHT,
      bitrate: 4_000_000,
      framerate: 30,
      latencyMode: 'realtime',
      hardwareAcceleration: 'prefer-software',
    }
    const supported = encodesInSoftware(codec)
    t.is(await supportOf(t, config), supported)
    if (!supported) return
    const handle = await encodeMovingFrames(config, 3, undefined, input)
    assertNoErrors(t, handle)
    t.like(streamParameters(handle.outputs), expected)
    t.is(handle.outputs[0].metadata?.decoderConfig?.codec, codec)

    const pictures = await decodeOutputs(handle.outputs)
    t.is(pictures.length, 3)
    t.is(pictures[2].format, input)
    const psnr = samplePsnr(pictures[2].data, planarSamples(input, WIDTH, HEIGHT, 2), expected.bitDepth)
    t.true(psnr > 33, `${psnr.toFixed(1)} dB`)
  })
}

test('codec strings the encoders cannot honour are refused', async (t) => {
  const codecs = [
    'avc1.58001E', // Extended
    'avc1.2C001E', // CAVLC 4:4:4 Intra
    'hvc1.3.E.L93.B0', // Main Still Picture
    'hvc1.5.10.L93.B0', // High Throughput
    'vp09.01.21.08.01', // 4:2:0 is not a profile 1 format
    'vp09.00.21.10', // 10 bits need profile 2
    'vp09.02.21.08',
    'vp09.04.21.08',
    'av01.0.01M.12', // 12 bits need profile 2
    'av01.1.01M.08.0.110', // 4:2:0 is not a profile 1 format
    'av01.0.01M.08.1.110', // monochrome
    'av01.3.01M.08',
    'avc1.42001',
    'hvc1.1.6',
  ]
  for (const codec of codecs) {
    t.false(await supportOf(t, configOf('H.264', { codec })), codec)
  }
})

test('the frame size has to fit the H.264 level', async (t) => {
  const at = (codec: string, width: number, height: number) => configOf('H.264', { codec, width, height })
  t.true(await supportOf(t, at('avc1.42001E', 720, 576)))
  t.false(await supportOf(t, at('avc1.42001E', 1280, 720)))
  t.true(await supportOf(t, at('avc1.42001F', 1280, 720)))
  t.false(await supportOf(t, at('avc1.64001F', 1920, 1080)))
  t.true(await supportOf(t, at('avc1.640028', 1920, 1080)))
})

test('a level limits the size only: a stream that needs a higher one for its rate declares that', async (t) => {
  const cases = [
    // Level 2 has 1.5 Mbit/s and 3,686,400 samples a second.
    { codec: 'hvc1.1.6.L60.B0', bitrate: 1_000_000, framerate: 30, level: 60 },
    { codec: 'hvc1.1.6.L60.B0', bitrate: 5_000_000, framerate: 30, level: 90 },
    { codec: 'hvc1.1.6.L60.B0', bitrate: 1_000_000, framerate: 120, level: 63 },
    // Level 1.3 has 768 kbit/s and 11,880 macroblocks a second.
    { codec: 'avc1.42000D', bitrate: 700_000, framerate: 30, level: 13 },
    { codec: 'avc1.42000D', bitrate: 5_000_000, framerate: 30, level: 30 },
    { codec: 'avc1.42000D', bitrate: 700_000, framerate: 120, level: 30 },
  ]
  let random = 1
  const noise = () => {
    random = (Math.imul(random, 1_103_515_245) + 12_345) >>> 0
    return random >>> 24
  }
  const samples = Array.from({ length: 60 }, () => Uint8Array.from({ length: WIDTH * HEIGHT * 1.5 }, noise))
  for (const { codec, bitrate, framerate, level } of cases) {
    const config = configOf('HEVC', { codec, bitrate, framerate, latencyMode: 'realtime' })
    t.true((await VideoEncoder.isConfigSupported(config)).supported)
    const handle = openEncoder(config)
    for (const [i, data] of samples.entries()) {
      const init = { format: 'I420', codedWidth: WIDTH, codedHeight: HEIGHT } as const
      handle.encode(new VideoFrame(data, { ...init, timestamp: Math.round((i * 1e6) / framerate) }))
    }
    await handle.encoder.flush()
    assertNoErrors(t, handle)
    const label = `${codec} ${bitrate} ${framerate}`
    t.is(streamParameters(handle.outputs).level, level, label)
    // Noise takes all the bits it gets.
    const rate = (bytesOf(handle.outputs) * 8 * framerate) / samples.length
    t.true(rate > 0.8 * bitrate, `${label}: ${rate}`)
    handle.encoder.close()
  }
})

test('odd sizes work where the codec allows them', async (t) => {
  for (const name of ['VP8', 'VP9', 'AV1'] as const) {
    t.true(await supportOf(t, configOf(name, { width: 321, height: 181 })), name)
  }
  for (const name of ['H.264', 'HEVC'] as const) {
    t.false(await supportOf(t, configOf(name, { width: 321, height: 180 })), name)
    t.false(await supportOf(t, configOf(name, { width: 320, height: 181 })), name)
  }
})

test('AV1: the description holds the sequence header of the key frame and its level', async (t) => {
  for (const latencyMode of ['quality', 'realtime'] as const) {
    const handle = await encodeMovingFrames(configOf('AV1', { latencyMode }), 1)
    assertNoErrors(t, handle)
    const [{ data, metadata }] = handle.outputs
    const record = Buffer.from(metadata!.decoderConfig!.description as Uint8Array)
    t.is(record[0], 0x81)
    // Profile 0 and the lowest level for the picture
    t.is(record[1], 0)
    t.is(record[2] & 0b1111_1100, 0b0000_1100)
    const header = record.subarray(4)
    t.is(header[0] >> 3, 1, 'a sequence header')
    t.true(Buffer.from(data).includes(header))
  }
})

test('Annex B output carries its parameter sets and has no description', async (t) => {
  const cases = [
    { codec: CODECS['H.264'], avc: { format: 'annexb' as const }, parse: parseAvc },
    { codec: CODECS.HEVC, hevc: { format: 'annexb' as const }, parse: parseHevc },
  ]
  for (const { parse, ...overrides } of cases) {
    const handle = await encodeMovingFrames(configOf('H.264', { ...overrides, latencyMode: 'realtime' }), 6, (i) => ({
      keyFrame: i === 3,
    }))
    assertNoErrors(t, handle)
    for (const output of handle.outputs) t.true(isAnnexB(output.data))
    t.is(handle.outputs[0].metadata?.decoderConfig?.description, undefined)
    for (const index of [0, 3]) t.is(parse(handle.outputs[index].data).bitDepth, 8)
    t.is((await decodeOutputs(handle.outputs)).length, 6)
  }
  const packed = await encodeMovingFrames(configOf('H.264', { latencyMode: 'realtime' }), 2)
  t.false(isAnnexB(packed.outputs[0].data))
  t.false(
    splitNalUnits(packed.outputs[0].data).some((nal) => (nal[0] & 31) === 7),
    'the SPS is in the description',
  )
})

// ---------------------------------------------------------------------------------------------
// Colour
// ---------------------------------------------------------------------------------------------

const COLOR_CASES: VideoColorSpaceInit[] = [
  { primaries: 'bt709', transfer: 'bt709', matrix: 'bt709', fullRange: false },
  { primaries: 'smpte170m', transfer: 'smpte170m', matrix: 'smpte170m', fullRange: false },
  { primaries: 'bt709', transfer: 'bt709', matrix: 'bt709', fullRange: true },
  { primaries: 'bt2020', transfer: 'pq', matrix: 'bt2020-ncl', fullRange: false },
]

for (const name of ['H.264', 'HEVC', 'VP9', 'AV1'] as const) {
  test(`${name}: the colour space of the frames is in the bitstream and in the decoder config`, async (t) => {
    for (const colorSpace of COLOR_CASES) {
      const handle = await encodeMovingFrames(configOf(name, { latencyMode: 'realtime' }), 2, undefined, 'I420', {
        colorSpace,
      })
      assertNoErrors(t, handle)
      t.like(handle.outputs[0].metadata?.decoderConfig?.colorSpace, colorSpace)
      const coded = colorNames(streamParameters(handle.outputs).color)
      const { matrix, fullRange } = colorSpace
      t.deepEqual(coded, name === 'VP9' ? { primaries: undefined, transfer: undefined, matrix, fullRange } : colorSpace)
    }
  })

  test(`${name}: a new colour space starts a new key frame and decoder config`, async (t) => {
    const handle = openEncoder(configOf(name, { latencyMode: 'realtime' }))
    for (let i = 0; i < 8; i++) {
      handle.encode(movingFrame('I420', WIDTH, HEIGHT, i, { colorSpace: COLOR_CASES[i < 4 ? 0 : 1] }))
    }
    await handle.encoder.flush()
    assertNoErrors(t, handle)
    t.is(typesOf(handle.outputs), 'K...K...')
    t.deepEqual(
      configsOf(handle.outputs).map((config) => config.colorSpace?.matrix),
      ['bt709', 'smpte170m'],
    )
    handle.encoder.close()
  })
}

test('RGB frames are converted with the BT.709 matrix the decoder config announces', async (t) => {
  for (const name of CODEC_NAMES) {
    const handle = openEncoder(configOf(name, { latencyMode: 'realtime' }))
    handle.encode(solidRgba(WIDTH, HEIGHT, [255, 0, 0]))
    await handle.encoder.flush()
    assertNoErrors(t, handle)
    t.like(handle.outputs[0].metadata?.decoderConfig?.colorSpace, {
      primaries: 'bt709',
      transfer: 'iec61966-2-1',
      matrix: 'bt709',
      fullRange: false,
    })
    const [picture] = await decodeOutputs(handle.outputs)
    // BT.709 limited range red. BT.601 would give 81, 90, 240.
    const chroma = WIDTH * HEIGHT
    const samples = [picture.data[0], picture.data[chroma], picture.data[chroma + chroma / 4]]
    for (const [i, wanted] of [63, 102, 240].entries()) {
      t.true(Math.abs(samples[i] - wanted) <= 3, `${name}: ${samples.join()} instead of 63,102,240`)
    }
    handle.encoder.close()
  }
})

// ---------------------------------------------------------------------------------------------
// Timestamps
// ---------------------------------------------------------------------------------------------

for (const name of CODEC_NAMES) {
  test(`${name}: repeated and falling timestamps keep their frame and duration`, async (t) => {
    const timestamps = [100_000, 100_000, 40_000, 40_000, 200_000, 200_000, 0, 33_333, 33_333, 50_000]
    const durations = timestamps.map((_, i) => 1_000 + i)
    for (const latencyMode of ['realtime', 'quality'] as const) {
      const handle = openEncoder(configOf(name, { latencyMode }))
      for (const [i, timestamp] of timestamps.entries()) {
        handle.encode(movingFrame('I420', WIDTH, HEIGHT, i, { timestamp, duration: durations[i] }))
      }
      await handle.encoder.flush()
      assertNoErrors(t, handle)
      const pairs = handle.outputs.map((output) => [output.timestamp, output.chunk.duration] as [number, number])
      t.deepEqual(
        pairs.toSorted((a, b) => a[1] - b[1]),
        timestamps.map((timestamp, i) => [timestamp, durations[i]] as [number, number]),
        latencyMode,
      )
      handle.encoder.close()
    }
  })
}

test('a duration of 0 and a missing duration stay different', async (t) => {
  const times = [
    { timestamp: 0 },
    { timestamp: 10_000, duration: 0 },
    { timestamp: 20_000, duration: 111 },
    { timestamp: 20_000, duration: 222 },
  ]
  for (const name of CODEC_NAMES) {
    const handle = openEncoder(configOf(name, { latencyMode: 'realtime' }))
    for (const [i, init] of times.entries()) handle.encode(movingFrame('I420', WIDTH, HEIGHT, i, init))
    await handle.encoder.flush()
    assertNoErrors(t, handle)
    t.deepEqual(
      handle.outputs.map(({ chunk }) => [chunk.timestamp, chunk.duration]),
      [
        [0, null],
        [10_000, 0],
        [20_000, 111],
        [20_000, 222],
      ],
      name,
    )
    handle.encoder.close()
  }
})

// ---------------------------------------------------------------------------------------------
// Pictures
// ---------------------------------------------------------------------------------------------

test('only the visible part of a frame is encoded', async (t) => {
  // The rest of the picture is far brighter than the visible part.
  const samples = new Uint8Array(64 * 64 * 1.5).fill(235)
  for (let y = 16; y < 48; y++) samples.fill(60, y * 64 + 16, y * 64 + 48)
  samples.fill(128, 64 * 64)
  for (const name of CODEC_NAMES) {
    const handle = openEncoder(configOf(name, { width: 32, height: 32, latencyMode: 'realtime' }))
    handle.encode(
      new VideoFrame(samples, {
        format: 'I420',
        codedWidth: 64,
        codedHeight: 64,
        visibleRect: { x: 16, y: 16, width: 32, height: 32 },
        timestamp: 0,
      }),
    )
    await handle.encoder.flush()
    assertNoErrors(t, handle)
    const [picture] = await decodeOutputs(handle.outputs)
    const luma = picture.data.subarray(0, 32 * 32)
    t.true(Math.max(...luma) < 80, `${name}: ${Math.max(...luma)}`)
    handle.encoder.close()
  }
})

test('samples above their bit depth count as the largest value', async (t) => {
  for (const { codec, input, expected } of STREAM_CASES) {
    if (expected.bitDepth === 8 || !encodesInSoftware(codec)) continue
    const samples = new Uint16Array(planarSamples(input, WIDTH, HEIGHT, 0).buffer)
    let random = 1
    for (const i of samples.keys()) {
      random = (Math.imul(random, 1_103_515_245) + 12_345) >>> 0
      samples[i] = random >>> 16
    }
    const data = new Uint8Array(samples.buffer)
    for (const latencyMode of ['realtime', 'quality'] as const) {
      const handle = openEncoder(configOf('H.264', { codec, latencyMode }))
      const init = { format: input, codedWidth: WIDTH, codedHeight: HEIGHT }
      for (let i = 0; i < 3; i++) handle.encode(new VideoFrame(data, { ...init, timestamp: i * 33_333 }))
      await handle.encoder.flush()
      assertNoErrors(t, handle)
      t.is(handle.outputs.length, 3, `${codec} ${latencyMode}`)
      handle.encoder.close()
    }
  }
})

test('samples above their bit depth are as white in every input format', async (t) => {
  const codecs = ['avc1.6E001E', 'hvc1.2.4.L93.B0', 'vp09.02.21.10', 'av01.0.01M.10', 'vp8'].filter(encodesInSoftware)
  for (const codec of codecs) {
    const white = codec === 'vp8' ? 255 : 1023
    for (const format of ['I420P12', 'I422P12', 'I444P12', 'I420AP10', 'I422AP10', 'I444AP10'] as const) {
      const handle = openEncoder(configOf('H.264', { codec, width: 64, height: 64 }))
      const init = { format, codedWidth: 64, codedHeight: 64, timestamp: 0 }
      const luma = 64 * 64
      const chroma = { '420': luma / 2, '422': luma, '444': luma * 2 }[format.slice(1, 4)]!
      const neutral = format.endsWith('P12') ? 2048 : 512
      const samples = new Uint16Array(luma + chroma + (format.includes('A') ? luma : 0)).fill(neutral)
      samples.fill(5000, 0, luma)
      samples.fill(5000, luma + chroma)
      handle.encode(new VideoFrame(samples, init))
      await handle.encoder.flush()
      assertNoErrors(t, handle)
      const [{ data }] = await decodeOutputs(handle.outputs)
      const decoded = codec === 'vp8' ? data : new Uint16Array(data.buffer)
      const [darkest] = decoded.slice(0, luma).sort()
      t.true(darkest >= white * 0.99, `${codec} ${format}: ${darkest}`)
      handle.encoder.close()
    }
  }
})

test('alpha is kept next to VP8 and VP9 pictures, and padding is not alpha', async (t) => {
  for (const name of ['VP8', 'VP9'] as const) {
    for (const [format, alpha] of [
      ['RGBA', 100],
      ['BGRA', 100],
      ['RGBX', 255],
      ['BGRX', 255],
    ] as const) {
      const handle = openEncoder(configOf(name, { width: 64, height: 64, alpha: 'keep' }))
      handle.encode(
        new VideoFrame(new Uint8Array(64 * 64 * 4).fill(100), {
          format,
          codedWidth: 64,
          codedHeight: 64,
          timestamp: 0,
        }),
      )
      await handle.encoder.flush()
      assertNoErrors(t, handle)
      const [{ chunk, metadata }] = handle.outputs
      // The alpha plane as a stream of its own.
      const data = metadata!.alphaSideData!
      const plane = new EncodedVideoChunk({ type: 'key', timestamp: 0, data })
      const [picture] = await decodeOutputs([{ chunk: plane, data, type: 'key', timestamp: 0, metadata }])
      t.true(Math.abs(picture.data[0] - alpha) <= 2, `${name} ${format}: ${picture.data[0]}`)
      t.is(chunk.type, 'key')
      handle.encoder.close()
    }
  }
})

test('alpha that the codec cannot keep is refused', async (t) => {
  const keep = (codec: string, overrides: Partial<VideoEncoderConfig> = {}) =>
    supportOf(t, configOf('VP9', { codec, alpha: 'keep', ...overrides }))
  t.true(await keep('vp8'))
  t.true(await keep('vp09.00.21.08'))
  t.true(await keep('hvc1.1.6.L93.B0'))
  t.true(await keep('hvc1.2.4.L93.B0'))
  t.false(await keep('vp09.02.21.10'))
  t.false(await keep('hvc1.4.10.L93.9E.08'))
  t.false(await keep('avc1.64001E'))
  t.false(await keep('av01.0.01M.08'))
  t.false(await keep('hvc1.1.6.L93.B0', { hardwareAcceleration: 'prefer-hardware' }))
  t.true(await supportOf(t, configOf('AV1', { alpha: 'discard' })))
})

// ---------------------------------------------------------------------------------------------
// Refused configurations
// ---------------------------------------------------------------------------------------------

test('frame rates and bit rates beyond reason are refused, all others work', async (t) => {
  for (const framerate of [0, -1, 1e10]) {
    t.false(await supportOf(t, configOf('VP8', { framerate })), `${framerate}`)
  }
  // A double in WebIDL, which has neither.
  for (const framerate of [Number.NaN, Number.POSITIVE_INFINITY]) {
    await t.throwsAsync(VideoEncoder.isConfigSupported(configOf('VP8', { framerate })), { instanceOf: TypeError })
  }
  for (const name of CODEC_NAMES) {
    for (const framerate of [0.0001, 0.5, 1e6]) t.true(await supportOf(t, configOf(name, { framerate })), name)
    for (const bitrateMode of ['constant', 'variable'] as const) {
      for (const bitrate of [1, 4_000_000_000]) {
        t.true(await supportOf(t, configOf(name, { bitrate, bitrateMode })), name)
        // Whether there are layers depends on the archive, but supportOf() proves the answer.
        for (const scalabilityMode of ['L1T2', 'L1T3']) {
          await supportOf(t, configOf(name, { bitrate, bitrateMode, scalabilityMode }))
        }
      }
    }
  }
})

test('an unsupported reconfiguration fails after the frames before it', async (t) => {
  for (const latencyMode of ['realtime', 'quality'] as const) {
    const handle = openEncoder(configOf('H.264', { latencyMode }))
    for (let i = 0; i < 5; i++) handle.encode(movingFrame('I420', WIDTH, HEIGHT, i))
    handle.encoder.configure(configOf('H.264', { codec: 'vp8', width: 1_000_000 }))
    t.is(handle.encoder.state, 'configured')
    handle.encode(movingFrame('I420', WIDTH, HEIGHT, 5))
    t.true(handle.encoder.encodeQueueSize > 0)
    const error = await t.throwsAsync(handle.encoder.flush())
    t.is(error?.name, 'NotSupportedError')
    t.deepEqual(
      handle.errors.map(({ name }) => name),
      ['NotSupportedError'],
    )
    t.is(handle.encoder.state, 'closed')
    t.is(handle.encoder.encodeQueueSize, 0)
    t.deepEqual(
      handle.outputs.map(({ timestamp }) => timestamp / 33_333).toSorted((a, b) => a - b),
      [0, 1, 2, 3, 4],
    )
  }
})

// ---------------------------------------------------------------------------------------------
// Hardware preference
// ---------------------------------------------------------------------------------------------

test('prefer-hardware is a hint: every codec still encodes without a hardware encoder', async (t) => {
  for (const name of CODEC_NAMES) {
    const handle = await encodeMovingFrames(configOf(name, { hardwareAcceleration: 'prefer-hardware' }), 4)
    assertNoErrors(t, handle)
    t.is(handle.outputs.length, 4, name)
  }
})
