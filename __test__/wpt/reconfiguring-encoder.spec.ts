/**
 * Reconfiguring Encoder Test (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * https://github.com/web-platform-tests/wpt/blob/master/webcodecs/reconfiguring-encoder.https.any.js
 *
 * Tests dynamic encoder reconfiguration with different resolutions and bitrates.
 * Validates that decoder config changes are correctly reflected in output.
 */

import test, { type ExecutionContext } from 'ava'

import { resetHardwareFallbackState, VideoEncoder } from '../../index.js'
import type { VideoEncoderConfig } from '../../standard.js'

import { checkEncoderSupport, createFrame } from '../helpers/wpt-frame-utils.js'

// Reset hardware fallback state before each test
test.beforeEach(() => {
  resetHardwareFallbackState()
})

const VARIANTS: Record<string, Pick<VideoEncoderConfig, 'codec' | 'avc'>> = {
  AV1: { codec: 'av01.0.04M.08' },
  VP8: { codec: 'vp8' },
  'VP9 Profile 0': { codec: 'vp09.00.10.08' },
  'VP9 Profile 2': { codec: 'vp09.02.10.10' },
  'H.264 AVC': { codec: 'avc1.42001F', avc: { format: 'avc' } },
  'H.264 Annex B': { codec: 'avc1.42001F', avc: { format: 'annexb' } },
}

async function runReconfigTest(t: ExecutionContext, variant: Pick<VideoEncoderConfig, 'codec' | 'avc'>): Promise<void> {
  const original = { width: 800, height: 600, bitrate: 3_000_000 }
  const changed = { width: 640, height: 480, bitrate: 2_000_000 }
  const framesToEncode = 16
  const params: VideoEncoderConfig = {
    ...variant,
    hardwareAcceleration: 'prefer-software',
    bitrateMode: 'constant',
    framerate: 30,
    ...original,
  }
  if (!(await checkEncoderSupport(t, params))) return

  const errors: string[] = []
  let nextTs = 0
  let beforeReconfFrames = 0
  let afterReconfFrames = 0
  const encoder = new VideoEncoder({
    output: (chunk, metadata) => {
      const isAfter = chunk.timestamp >= framesToEncode
      if (isAfter) afterReconfFrames++
      else beforeReconfFrames++
      const config = metadata?.decoderConfig
      if (config) {
        const expected = isAfter ? changed : original
        t.is(config.codedWidth, expected.width)
        t.is(config.codedHeight, expected.height)
      }
    },
    error: (error) => errors.push(error.message),
  })
  encoder.configure(params)
  await encoder.flush()

  for (let i = 0; i < framesToEncode; i++) {
    const frame = createFrame(original.width, original.height, nextTs++)
    encoder.encode(frame, {})
    frame.close()
  }

  // Reconfigure encoder and run |framesToEncode| frames with new settings
  encoder.configure({ ...params, ...changed })
  for (let i = 0; i < framesToEncode; i++) {
    const frame = createFrame(changed.width, changed.height, nextTs++)
    encoder.encode(frame, {})
    frame.close()
  }
  await encoder.flush()

  // Configure back to original config
  encoder.configure(params)
  await encoder.flush()

  encoder.close()
  t.deepEqual(errors, [])
  t.is(beforeReconfFrames, framesToEncode, 'before reconf frame count')
  t.is(afterReconfFrames, framesToEncode, 'after reconf frame count')
}

for (const [name, variant] of Object.entries(VARIANTS)) {
  test.serial(`Reconfiguring encoder: ${name}`, async (t) => {
    await runReconfigTest(t, variant)
  })
}
