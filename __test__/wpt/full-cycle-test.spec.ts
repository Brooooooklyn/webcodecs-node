/**
 * Full Cycle Test (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * https://github.com/web-platform-tests/wpt/blob/master/webcodecs/full-cycle-test.https.any.js
 *
 * Tests end-to-end encoding and decoding cycles for all supported codecs.
 * Validates that frames can be encoded and then decoded with correct properties.
 */

import test, { type ExecutionContext } from 'ava'

import {
  resetHardwareFallbackState,
  type VideoColorSpaceInit,
  VideoDecoder,
  VideoEncoder,
  type VideoPixelFormat,
} from '../../index.js'
import type { VideoDecoderConfig } from '../../standard.js'

import {
  checkEncoderSupport,
  createDottedFrame,
  createEncoderConfig,
  ENCODER_CONFIGS,
  type EncoderVariantName,
  validateBlackDots,
} from '../helpers/wpt-frame-utils.js'

// Reset hardware fallback state before each test
test.beforeEach(() => {
  resetHardwareFallbackState()
})

interface FullCycleOptions {
  checkDescription?: boolean
  realTimeLatencyMode?: boolean
  stripDecoderConfigColorSpace?: boolean
  rateControl?: boolean
}

const FRAMES_TO_ENCODE = 16

const VARIANT_NAMES: Record<EncoderVariantName, string> = {
  av1: 'AV1',
  av1_444_high: 'AV1 High 4:4:4',
  vp8: 'VP8',
  vp9_p0: 'VP9 Profile 0',
  vp9_p2: 'VP9 Profile 2 (10-bit)',
  vp9_444_p1: 'VP9 Profile 1 (4:4:4)',
  vp9_444_p3: 'VP9 Profile 3 (10-bit 4:4:4)',
  h264_avc: 'H.264 AVC',
  h264_annexb: 'H.264 Annex B',
  h265_hevc: 'H.265 HEVC',
  h265_annexb: 'H.265 Annex B',
}

/**
 * Run a full encode/decode cycle test
 */
async function runFullCycleTest(
  t: ExecutionContext,
  variant: EncoderVariantName,
  options: FullCycleOptions = {},
): Promise<void> {
  const config = createEncoderConfig(variant)
  if (options.realTimeLatencyMode) config.latencyMode = 'realtime'
  if (!(await checkEncoderSupport(t, config))) return
  const { outputPixelFormat } = ENCODER_CONFIGS[variant] as { outputPixelFormat?: VideoPixelFormat }

  const errors: string[] = []
  const checks: Promise<void>[] = []
  const encodedTimestamps: number[] = []
  let encoderColorSpace: VideoColorSpaceInit = {}
  let framesDecoded = 0

  const decoder = new VideoDecoder({
    output: (frame) => {
      t.is(frame.visibleRect?.width, config.width, 'visibleRect.width')
      t.is(frame.visibleRect?.height, config.height, 'visibleRect.height')
      t.is(frame.timestamp, framesDecoded++, 'decode timestamp')
      if (outputPixelFormat) t.is(frame.format, outputPixelFormat, 'decoded pixel format')

      // The encoder is allowed to change the color space, but the decoder shouldn't change it
      // after the fact.
      const actual = frame.colorSpace
      if (options.stripDecoderConfigColorSpace && config.codec.startsWith('vp09')) {
        // A VP9 stream names its matrix only. Chrome derives the rest from it, which turns the
        // transfer function of sRGB into the one of BT.709.
        t.true(actual.primaries === null || actual.primaries === encoderColorSpace.primaries, 'primaries')
        t.true(actual.transfer === null || actual.transfer === 'bt709', 'transfer')
      } else {
        t.is(actual.primaries, encoderColorSpace.primaries ?? null, 'colorSpace.primaries')
        t.is(actual.transfer, encoderColorSpace.transfer ?? null, 'colorSpace.transfer')
      }
      t.is(actual.matrix, encoderColorSpace.matrix ?? null, 'colorSpace.matrix')
      t.is(actual.fullRange, encoderColorSpace.fullRange ?? null, 'colorSpace.fullRange')

      const check = async () => {
        t.true(await validateBlackDots(frame, frame.timestamp), `frame doesn't match. ts: ${frame.timestamp}`)
        frame.close()
      }
      checks.push(check())
    },
    error: (error) => errors.push(`decoder: ${error.message}`),
  })

  const encoder = new VideoEncoder({
    output: (chunk, metadata) => {
      const decoderConfig = metadata?.decoderConfig as VideoDecoderConfig | undefined
      if (decoderConfig && options.checkDescription) {
        const isAnnexB = config.avc?.format === 'annexb' || config.hevc?.format === 'annexb'
        if (isAnnexB) t.is(decoderConfig.description, undefined)
        else if (config.avc || config.hevc) t.true(decoderConfig.description!.byteLength > 0)
      }
      // Issue a configure if there's a new config, or on the first chunk if testing rate control
      if (options.rateControl ? chunk.timestamp === 0 : decoderConfig) {
        if (!decoderConfig) return void errors.push('no decoderConfig')
        encoderColorSpace = decoderConfig.colorSpace as VideoColorSpaceInit
        decoder.configure({
          ...decoderConfig,
          hardwareAcceleration: config.hardwareAcceleration,
          // Removes the color space provided by the encoder so that color space information in the
          // underlying bitstream is exposed during decode.
          ...(options.stripDecoderConfigColorSpace && { colorSpace: {} }),
        })
      }
      decoder.decode(chunk)
      encodedTimestamps.push(chunk.timestamp)
    },
    error: (error) => errors.push(`encoder: ${error.message}`),
  })
  encoder.configure(config)

  for (let i = 0; i < FRAMES_TO_ENCODE; i++) {
    const frame = createDottedFrame(config.width, config.height, i)
    t.not(frame.colorSpace.primaries, null, 'frame colorSpace.primaries')
    t.not(frame.colorSpace.transfer, null, 'frame colorSpace.transfer')
    t.not(frame.colorSpace.matrix, null, 'frame colorSpace.matrix')
    t.not(frame.colorSpace.fullRange, null, 'frame colorSpace.fullRange')
    encoder.encode(frame, { keyFrame: i % 5 === 0 })
    if (i % 3 === 0 && options.rateControl) {
      // reconfigure with a different rate
      config.bitrate = config.bitrate! * 0.9
      encoder.configure(config)
    }
    frame.close()
  }
  await encoder.flush()
  await decoder.flush()
  await Promise.all(checks)
  encoder.close()
  decoder.close()

  t.deepEqual(errors, [])
  const inOrder = Array.from({ length: FRAMES_TO_ENCODE }, (_, i) => i)
  if (config.codec.startsWith('hvc1') && !options.realTimeLatencyMode) {
    // Unlike the hardware encoders of browsers, x265 reorders frames in quality mode.
    t.deepEqual(
      encodedTimestamps.toSorted((a, b) => a - b),
      inOrder,
      'encode timestamps',
    )
  } else {
    t.deepEqual(encodedTimestamps, inOrder, 'encode timestamps')
  }
  t.is(framesDecoded, FRAMES_TO_ENCODE, 'frames_decoded')
}

for (const [variant, name] of Object.entries(VARIANT_NAMES) as [EncoderVariantName, string][]) {
  test.serial(`Full cycle: ${name} - basic encoding and decoding`, async (t) => {
    await runFullCycleTest(t, variant, { checkDescription: true })
  })

  test.serial(`Full cycle: ${name} - realtime latency mode`, async (t) => {
    await runFullCycleTest(t, variant, { realTimeLatencyMode: true })
  })

  if (ENCODER_CONFIGS[variant].hasEmbeddedColorSpace) {
    test.serial(`Full cycle: ${name} - stripped color space`, async (t) => {
      await runFullCycleTest(t, variant, { stripDecoderConfigColorSpace: true })
    })
  }

  test.serial(`Full cycle: ${name} - rate control`, async (t) => {
    await runFullCycleTest(t, variant, { rateControl: true })
  })
}
