/**
 * Per-Frame QP Encoding Tests (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * - wpt/webcodecs/per-frame-qp-encoding.https.any.js
 *
 * Tests VideoEncoder per-frame quantizer (QP) control with bitrateMode: 'quantizer'.
 */

import test, { ExecutionContext } from 'ava'

import {
  EncodedVideoChunk,
  resetHardwareFallbackState,
  VideoDecoder,
  VideoEncoder,
  VideoEncoderEncodeOptions,
} from '../../index.js'
import type { VideoEncoderConfig } from '../../standard.js'
import { encodesInSoftware, hasAv1LayersAndQuantizer } from '../helpers/ffmpeg-archive.js'
import { checkEncoderSupport, createDottedFrame, validateBlackDots } from '../helpers/wpt-frame-utils.js'

// Reset hardware fallback state before each test
test.beforeEach(() => {
  resetHardwareFallbackState()
})

interface CodecTestConfig {
  name: string
  encoderConfig: VideoEncoderConfig
  qpRange: { min: number; max: number }
  setQp: (options: VideoEncoderEncodeOptions, value: number) => void
}

const codecConfigs: CodecTestConfig[] = [
  {
    name: 'AV1',
    encoderConfig: {
      codec: 'av01.0.04M.08',
      width: 320,
      height: 200,
      bitrate: 1_000_000,
      bitrateMode: 'quantizer',
      framerate: 30,
      hardwareAcceleration: 'prefer-software',
    },
    qpRange: { min: 1, max: 255 },
    setQp: (options, value) => {
      options.av1 = { quantizer: value }
    },
  },
  {
    name: 'VP9 Profile 0',
    encoderConfig: {
      codec: 'vp09.00.10.08',
      width: 320,
      height: 200,
      bitrate: 1_000_000,
      bitrateMode: 'quantizer',
      framerate: 30,
      hardwareAcceleration: 'prefer-software',
    },
    qpRange: { min: 1, max: 255 },
    setQp: (options, value) => {
      options.vp9 = { quantizer: value }
    },
  },
  {
    name: 'VP9 Profile 2',
    encoderConfig: {
      codec: 'vp09.02.10.10',
      width: 320,
      height: 200,
      bitrate: 1_000_000,
      bitrateMode: 'quantizer',
      framerate: 30,
      hardwareAcceleration: 'prefer-software',
    },
    qpRange: { min: 1, max: 255 },
    setQp: (options, value) => {
      options.vp9 = { quantizer: value }
    },
  },
  {
    name: 'H.264',
    encoderConfig: {
      codec: 'avc1.42001E',
      width: 320,
      height: 200,
      bitrate: 1_000_000,
      bitrateMode: 'quantizer',
      framerate: 30,
      hardwareAcceleration: 'prefer-software',
      avc: { format: 'annexb' },
    },
    qpRange: { min: 1, max: 51 },
    setQp: (options, value) => {
      options.avc = { quantizer: value }
    },
  },
  {
    name: 'H.265',
    encoderConfig: {
      codec: 'hev1.1.6.L93.90',
      width: 320,
      height: 200,
      bitrate: 1_000_000,
      bitrateMode: 'quantizer',
      framerate: 30,
      hardwareAcceleration: 'prefer-software',
      hevc: { format: 'annexb' },
    },
    qpRange: { min: 1, max: 51 },
    setQp: (options, value) => {
      options.hevc = { quantizer: value }
    },
  },
]

// ============================================================================
// Per-Frame QP Encoding Tests
// WPT: "Frame QP encoding, full range"
// WPT: "Frame QP encoding, good range with validation"
// ============================================================================

async function runPerFrameQpTest(
  t: ExecutionContext,
  config: CodecTestConfig,
  qpRange: { min: number; max: number },
  validateResult: boolean,
): Promise<void> {
  const { encoderConfig } = config
  const expected = config.name === 'AV1' ? hasAv1LayersAndQuantizer() : encodesInSoftware(encoderConfig.codec)
  if (!(await checkEncoderSupport(t, encoderConfig, expected))) return

  const framesToEncode = 12
  const errors: string[] = []
  let framesDecoded = 0
  const chunks: EncodedVideoChunk[] = []
  const corruptedFrames: number[] = []

  const encoder = new VideoEncoder({
    output: (chunk) => chunks.push(chunk),
    error: (error) => errors.push(`encoder: ${error.message}`),
  })
  encoder.configure(encoderConfig)

  // Encode frames with varying QP values
  let qp = qpRange.min
  for (let i = 0; i < framesToEncode; i++) {
    const frame = createDottedFrame(encoderConfig.width, encoderConfig.height, i)
    const encodeOptions: VideoEncoderEncodeOptions = { keyFrame: false }
    config.setQp(encodeOptions, qp)
    encoder.encode(frame, encodeOptions)
    frame.close()
    qp += 3
    if (qp > qpRange.max) qp = qpRange.min
  }
  await encoder.flush()

  const checks: Promise<void>[] = []
  const decoder = new VideoDecoder({
    output: (frame) => {
      framesDecoded++
      const check = async () => {
        // Check that we have intended number of dots and no more.
        // Completely black frame shouldn't pass the test.
        if (
          (validateResult && !(await validateBlackDots(frame, frame.timestamp))) ||
          (await validateBlackDots(frame, frame.timestamp + 1))
        ) {
          corruptedFrames.push(frame.timestamp)
        }
        frame.close()
      }
      checks.push(check())
    },
    error: (error) => errors.push(`decoder: ${error.message}`),
  })
  decoder.configure({
    codec: encoderConfig.codec,
    codedWidth: encoderConfig.width,
    codedHeight: encoderConfig.height,
    hardwareAcceleration: encoderConfig.hardwareAcceleration,
  })
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush()
  await Promise.all(checks)

  encoder.close()
  decoder.close()
  t.deepEqual(errors, [])
  t.is(chunks.length, framesToEncode, `${config.name}: all frames encoded`)
  t.is(framesDecoded, framesToEncode, `${config.name}: all frames decoded`)
  t.deepEqual(corruptedFrames, [])
}

// Test each codec with full QP range
for (const config of codecConfigs) {
  test(`Per-frame QP encoding: ${config.name} full range`, async (t) => {
    await runPerFrameQpTest(t, config, config.qpRange, false)
  })
}

// Test each codec with restricted QP range (lower QP = higher quality)
for (const config of codecConfigs) {
  test(`Per-frame QP encoding: ${config.name} good quality range`, async (t) => {
    // Use lower QP values for higher quality
    await runPerFrameQpTest(t, config, { min: 1, max: 20 }, true)
  })
}

// ============================================================================
// Additional Per-Frame QP Tests
// ============================================================================

test('Per-frame QP: VP8 has no quantizer option, so bitrateMode quantizer is not supported', async (t) => {
  const config = { codec: 'vp8', width: 320, height: 200, bitrateMode: 'quantizer', framerate: 30 } as const
  const support = await VideoEncoder.isConfigSupported(config)
  t.false(support.supported)
  t.is(support.config?.bitrateMode, 'quantizer', 'bitrateMode preserved in config')
})

test('Per-frame QP: varying QP affects output size', async (t) => {
  const config = codecConfigs.find(({ name }) => name === 'VP9 Profile 0')!.encoderConfig
  const sizeAt = async (quantizer: number) => {
    let size = 0
    const encoder = new VideoEncoder({
      output: (chunk) => {
        size += chunk.byteLength
      },
      error: (error) => t.fail(error.message),
    })
    encoder.configure(config)
    for (let i = 0; i < 3; i++) {
      const frame = createDottedFrame(320, 200, i)
      encoder.encode(frame, { vp9: { quantizer } })
      frame.close()
    }
    await encoder.flush()
    encoder.close()
    return size
  }
  const [low, high] = [await sizeAt(10), await sizeAt(200)]
  t.true(low > high, `${low} bytes at quantizer 10, ${high} at 200`)
})
