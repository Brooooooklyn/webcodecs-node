/**
 * Temporal SVC Encoding Test (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * https://github.com/web-platform-tests/wpt/blob/master/webcodecs/temporal-svc-encoding.https.any.js
 *
 * Tests Scalable Video Coding (SVC) with temporal layers L1T2 and L1T3.
 * Validates the layer ids in the metadata, and that the base layer decodes on its own.
 */

import test, { type ExecutionContext } from 'ava'

import { type EncodedVideoChunk, resetHardwareFallbackState, VideoDecoder, VideoEncoder } from '../../index.js'
import type { VideoEncoderConfig } from '../../standard.js'
import { hasAv1LayersAndQuantizer, hasPatchedEncoders } from '../helpers/ffmpeg-archive.js'
import { checkEncoderSupport, createDottedFrame, validateBlackDots } from '../helpers/wpt-frame-utils.js'

// Reset hardware fallback state before each test
test.beforeEach(() => {
  resetHardwareFallbackState()
})

const VARIANTS: Record<string, Pick<VideoEncoderConfig, 'codec' | 'avc'>> = {
  AV1: { codec: 'av01.0.04M.08' },
  VP8: { codec: 'vp8' },
  VP9: { codec: 'vp09.00.10.08' },
  'H.264': { codec: 'avc1.42001E', avc: { format: 'annexb' } },
}

/**
 * @param layers - Number of temporal layers (2 or 3)
 * @param baseLayerDecimator - Expected frame rate reduction for base layer
 */
async function svcTest(t: ExecutionContext, name: string, layers: number, baseLayerDecimator: number): Promise<void> {
  const config: VideoEncoderConfig = {
    ...VARIANTS[name],
    hardwareAcceleration: 'prefer-software',
    width: 320,
    height: 200,
    bitrate: 1_000_000,
    bitrateMode: 'constant',
    framerate: 30,
    scalabilityMode: `L1T${layers}`,
  }
  // libvpx has layers in any FFmpeg, the wrappers of libaom and libx264 only with our patches.
  const expected = name.startsWith('VP') || (name === 'AV1' ? hasAv1LayersAndQuantizer() : hasPatchedEncoders())
  if (!(await checkEncoderSupport(t, config, expected))) return

  const framesToEncode = 24
  const errors: string[] = []
  let framesEncoded = 0
  let framesDecoded = 0
  const chunks: EncodedVideoChunk[] = []
  const corruptedFrames: number[] = []

  const encoder = new VideoEncoder({
    output: (chunk, metadata) => {
      framesEncoded++
      // Filter out all frames, but base layer.
      const layer = metadata?.svc?.temporalLayerId
      if (layer === undefined || layer >= layers) errors.push(`temporalLayerId ${layer}`)
      if (layer === 0) chunks.push(chunk)
    },
    error: (error) => errors.push(`encoder: ${error.message}`),
  })
  encoder.configure(config)
  for (let i = 0; i < framesToEncode; i++) {
    const frame = createDottedFrame(config.width, config.height, i)
    encoder.encode(frame, { keyFrame: false })
    frame.close()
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
          !(await validateBlackDots(frame, frame.timestamp)) ||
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
    codec: config.codec,
    hardwareAcceleration: config.hardwareAcceleration,
    codedWidth: config.width,
    codedHeight: config.height,
  })
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush()
  await Promise.all(checks)

  encoder.close()
  decoder.close()
  t.deepEqual(errors, [])
  t.is(framesEncoded, framesToEncode, 'all frames should be encoded')
  const baseLayerFrames = framesToEncode / baseLayerDecimator
  t.is(chunks.length, baseLayerFrames, 'base layer chunk count')
  t.is(framesDecoded, baseLayerFrames, 'the base layer decodes on its own')
  t.deepEqual(corruptedFrames, [])
}

for (const name of Object.keys(VARIANTS)) {
  test(`SVC L1T2: ${name}`, (t) => svcTest(t, name, 2, 2))
  test(`SVC L1T3: ${name}`, (t) => svcTest(t, name, 3, 4))
}

// Not in WPT: Chrome's software encoders have no spatial layers either, and neither has FFmpeg.
// Layer ids without layers would let an SFU drop frames that others depend on.
test('SVC: modes with spatial layers or streams are not supported', async (t) => {
  for (const { codec } of Object.values(VARIANTS)) {
    for (const scalabilityMode of ['L2T1', 'L2T2', 'L2T3_KEY', 'L2T2h', 'L3T3', 'S2T2', 'S3T3']) {
      const { supported } = await VideoEncoder.isConfigSupported({ codec, width: 320, height: 200, scalabilityMode })
      t.false(supported, `${codec} ${scalabilityMode}`)
    }
  }
})
