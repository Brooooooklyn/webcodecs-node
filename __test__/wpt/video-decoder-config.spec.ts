/**
 * VideoDecoder Configuration Tests (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * https://github.com/web-platform-tests/wpt
 *
 * Tests invalid configurations, unsupported configurations, and valid configurations
 * for VideoDecoder.isConfigSupported() and VideoDecoder.configure().
 */

import test from 'ava'

import { EncodedVideoChunk, resetHardwareFallbackState, VideoDecoder } from '../../index.js'
import { endAfterEventLoopTurn, getDefaultCodecInit, waitFor } from '../helpers/wpt-utils.js'

// Reset hardware fallback state before each test
test.beforeEach(() => {
  resetHardwareFallbackState()
})

// ============================================================================
// Invalid Configurations - Should throw TypeError
// ============================================================================

const detachedArrayBuffer = new ArrayBuffer(4)
structuredClone(detachedArrayBuffer, { transfer: [detachedArrayBuffer] })

const invalidConfigs = [
  {
    comment: 'Missing codec',
    config: {},
  },
  {
    comment: 'Empty codec',
    config: { codec: '' },
  },
  {
    comment: 'Valid codec, detached description',
    config: { codec: 'vp8', description: detachedArrayBuffer },
  },
]

// Test isConfigSupported() rejects invalid configs
for (const entry of invalidConfigs) {
  test(`VideoDecoder.isConfigSupported() rejects invalid config: ${entry.comment}`, async (t) => {
    await t.throwsAsync(
      VideoDecoder.isConfigSupported(entry.config as Parameters<typeof VideoDecoder.isConfigSupported>[0]),
      { instanceOf: TypeError },
      `isConfigSupported should throw TypeError for: ${entry.comment}`,
    )
  })
}

// Test configure() throws on invalid configs
for (const entry of invalidConfigs) {
  test(`VideoDecoder.configure() throws TypeError for invalid config: ${entry.comment}`, (t) => {
    const decoder = new VideoDecoder(getDefaultCodecInit(t))

    t.throws(
      () => {
        decoder.configure(entry.config as Parameters<typeof decoder.configure>[0])
      },
      { instanceOf: TypeError },
      `configure should throw TypeError for: ${entry.comment}`,
    )

    t.is(decoder.state, 'unconfigured')
    decoder.close()
  })
}

// ============================================================================
// Valid but Unsupported Configurations
// ============================================================================

const validButUnsupportedConfigs = [
  {
    comment: 'Unrecognized codec',
    config: { codec: 'bogus' },
  },
  {
    comment: 'Unrecognized codec with dataview description',
    config: {
      codec: '7󠎢ﷺ۹.9',
      description: new DataView(new ArrayBuffer(12583)),
    },
  },
  {
    comment: 'Audio codec',
    config: { codec: 'vorbis' },
  },
  // Note: W3C WPT considers 'vp9' ambiguous, but we accept it for compatibility
  // with webcodecs-harness and browser implementations that accept the short form.
  // Original WPT: { comment: 'Ambiguous codec', config: { codec: 'vp9' } },
  {
    comment: 'Codec with bad casing',
    config: { codec: 'Vp09.00.10.08' },
  },
  {
    comment: 'Codec with MIME type',
    config: { codec: 'video/webm; codecs="vp8"' },
  },
  {
    comment: 'Possible future H264 codec string',
    config: { codec: 'avc1.FF000b' },
  },
  {
    comment: 'Possible future H264 codec string (level 2.9)',
    config: { codec: 'avc1.4D401D' },
  },
  {
    comment: 'Possible future HEVC codec string',
    config: { codec: 'hvc1.C99.6FFFFFF.L93' },
  },
  {
    comment: 'Possible future VP9 codec string',
    config: { codec: 'vp09.99.99.08' },
  },
  {
    comment: 'Possible future AV1 codec string',
    config: { codec: 'av01.9.99M.08' },
  },
  {
    comment: 'codec with spaces',
    config: { codec: '  vp09.00.10.08  ' },
  },
]

// Test isConfigSupported() returns supported: false
for (const entry of validButUnsupportedConfigs) {
  test(`VideoDecoder.isConfigSupported() returns false for: ${entry.comment}`, async (t) => {
    const support = await VideoDecoder.isConfigSupported(entry.config)
    t.false(support.supported, `isConfigSupported should return false for: ${entry.comment}`)
  })
}

// Test configure() triggers error callback
for (const entry of validButUnsupportedConfigs) {
  test(`VideoDecoder.configure() triggers error for: ${entry.comment}`, async (t) => {
    const errors: Array<{ error: Error; state: string }> = []
    const decoder = new VideoDecoder({
      output: () => t.fail('unexpected output'),
      error: (error) => errors.push({ error, state: decoder.state }),
    })

    decoder.configure(entry.config)

    let errorsBeforeFlush: number | undefined
    const flushed = decoder.flush().catch((e) => {
      errorsBeforeFlush = errors.length
      throw e
    })
    await t.throwsAsync(flushed, { instanceOf: DOMException, name: 'NotSupportedError' })

    t.is(errorsBeforeFlush, 1, 'error() runs before flush() rejects')
    t.true(errors[0].error instanceof DOMException)
    t.is(errors[0].error.name, 'NotSupportedError')
    t.is(errors[0].state, 'closed', 'the decoder is closed when error() runs')
    t.is(decoder.state, 'closed')
  })
}

// ============================================================================
// Valid Configurations
// ============================================================================

const validConfigs = [
  {
    comment: 'variant 1 of h264 codec string',
    config: { codec: 'avc3.42001E' },
  },
  {
    comment: 'variant 2 of h264 codec string',
    config: { codec: 'avc1.42001E' },
  },
]

for (const entry of validConfigs) {
  test(`VideoDecoder.isConfigSupported() accepts: ${entry.comment}`, async (t) => {
    t.true((await VideoDecoder.isConfigSupported(entry.config)).supported)

    const decoder = new VideoDecoder(getDefaultCodecInit(t))
    decoder.configure({ ...entry.config, codedWidth: 1280, codedHeight: 720 })
    await decoder.flush()
    t.is(decoder.state, 'configured')
    decoder.close()
  })
}

// ============================================================================
// Construction Tests
// ============================================================================

test('VideoDecoder: constructor requires init dictionary', async (t) => {
  // Missing required fields
  t.throws(
    () => {
      // @ts-expect-error - Testing missing init
      new VideoDecoder({})
    },
    { instanceOf: TypeError },
  )

  // Valid init
  const decoder = new VideoDecoder(getDefaultCodecInit(t))
  t.is(decoder.state, 'unconfigured')
  decoder.close()

  await endAfterEventLoopTurn()
})

// ============================================================================
// isConfigSupported Returns Parsed Configuration
// ============================================================================

test('VideoDecoder.isConfigSupported() returns a parsed configuration', async (t) => {
  const config = {
    codec: 'vp8',
    codedWidth: 640,
    codedHeight: 480,
    displayAspectWidth: 800,
    displayAspectHeight: 600,
    colorSpace: { primaries: 'bt709' as const },
    futureConfigFeature: 'foo',
  }

  const support = await VideoDecoder.isConfigSupported(config)
  t.true(support.supported)
  t.is(support.config.codec, config.codec, 'codec')
  t.is(support.config.codedWidth, config.codedWidth, 'codedWidth')
  t.is(support.config.codedHeight, config.codedHeight, 'codedHeight')
  t.is(support.config.displayAspectWidth, config.displayAspectWidth, 'displayAspectWidth')
  t.is(support.config.displayAspectHeight, config.displayAspectHeight, 'displayAspectHeight')

  // Like every member of a WebIDL dictionary with a default, those not given are null.
  t.deepEqual(support.config.colorSpace, { primaries: 'bt709', transfer: null, matrix: null, fullRange: null })

  // Future config features should be stripped
  t.false('futureConfigFeature' in support.config, 'futureConfigFeature should be stripped')
})

// ============================================================================
// Invalid Dimension Tests
// ============================================================================

test('VideoDecoder.isConfigSupported() rejects zero codedWidth', async (t) => {
  await t.throwsAsync(
    VideoDecoder.isConfigSupported({
      codec: 'vp8',
      codedWidth: 0,
      codedHeight: 480,
    }),
    { instanceOf: TypeError },
  )
})

test('VideoDecoder.isConfigSupported() rejects zero displayAspectWidth', async (t) => {
  await t.throwsAsync(
    VideoDecoder.isConfigSupported({
      codec: 'vp8',
      codedWidth: 640,
      codedHeight: 480,
      displayAspectWidth: 0,
    }),
    { instanceOf: TypeError },
  )
})

test('VideoDecoder.configure() throws on zero codedWidth', (t) => {
  const decoder = new VideoDecoder(getDefaultCodecInit(t))

  t.throws(
    () => {
      decoder.configure({
        codec: 'vp8',
        codedWidth: 0,
        codedHeight: 480,
      })
    },
    { instanceOf: TypeError },
  )

  t.is(decoder.state, 'unconfigured')
  decoder.close()
})

test('VideoDecoder.configure() throws on zero displayAspectWidth', (t) => {
  const decoder = new VideoDecoder(getDefaultCodecInit(t))

  t.throws(
    () => {
      decoder.configure({
        codec: 'vp8',
        codedWidth: 640,
        codedHeight: 480,
        displayAspectWidth: 0,
      })
    },
    { instanceOf: TypeError },
  )

  t.is(decoder.state, 'unconfigured')
  decoder.close()
})

// ============================================================================
// State Transition Tests
// ============================================================================

const vp8 = { codec: 'vp8', codedWidth: 64, codedHeight: 64 }

/** A VP8 key frame header without the frame: decoding it fails. */
const corruptVp8Keyframe = new EncodedVideoChunk({
  type: 'key',
  timestamp: 0,
  data: new Uint8Array([0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x40, 0x00, 0x40, 0x00]),
})

test('VideoDecoder: configure then reset then configure', (t) => {
  const decoder = new VideoDecoder(getDefaultCodecInit(t))

  decoder.configure({ codec: 'vp8' })
  t.is(decoder.state, 'configured')

  decoder.reset()
  t.is(decoder.state, 'unconfigured')

  decoder.configure({ codec: 'vp8' })
  t.is(decoder.state, 'configured')

  decoder.close()
})

test('VideoDecoder: reset() cancels queued unsupported configure() error and allows reconfiguration', async (t) => {
  const decoder = new VideoDecoder(getDefaultCodecInit(t))
  decoder.configure({ codec: 'bogus' })
  decoder.reset()
  t.is(decoder.state, 'unconfigured')

  decoder.configure(vp8)
  await decoder.flush()
  t.is(decoder.state, 'configured')
  decoder.close()
})

test('VideoDecoder: reset() suppresses errors from aborted decode() and flush() and allows reconfiguration', async (t) => {
  const decoder = new VideoDecoder({
    output: (frame) => frame.close(),
    error: () => t.fail('unexpected error after reset()'),
  })
  const config = { ...vp8, hardwareAcceleration: 'prefer-software' as const }
  decoder.configure(config)
  await decoder.flush()

  decoder.decode(corruptVp8Keyframe)
  const flushed = decoder.flush()
  decoder.reset()
  t.is(decoder.state, 'unconfigured')
  await t.throwsAsync(flushed, { instanceOf: DOMException, name: 'AbortError' })

  decoder.configure(config)
  await decoder.flush()
  t.is(decoder.state, 'configured')
  decoder.close()
})

test('VideoDecoder: reset() and close() do not fire dequeue when decodeQueueSize is 0', async (t) => {
  const unconfigured = new VideoDecoder(getDefaultCodecInit(t))
  unconfigured.addEventListener('dequeue', () => t.fail('unexpected dequeue on close()'))
  t.is(unconfigured.decodeQueueSize, 0)
  unconfigured.close()

  const configured = new VideoDecoder(getDefaultCodecInit(t))
  configured.addEventListener('dequeue', () => t.fail('unexpected dequeue on reset()'))
  configured.configure(vp8)
  t.is(configured.decodeQueueSize, 0)
  configured.reset()

  await endAfterEventLoopTurn()
  configured.close()
  t.pass()
})

for (const action of ['reset', 'close'] as const) {
  test(`VideoDecoder: ${action}() fires dequeue when decodeQueueSize drops to 0`, async (t) => {
    const decoder = new VideoDecoder(getDefaultCodecInit(t))
    const sizes: number[] = []
    decoder.addEventListener('dequeue', () => sizes.push(decoder.decodeQueueSize))

    decoder.configure(vp8)
    decoder.decode(corruptVp8Keyframe)
    t.is(decoder.decodeQueueSize, 1)

    decoder[action]()
    t.is(decoder.decodeQueueSize, 0)
    await waitFor(() => sizes.length > 0, 'the dequeue event')
    await endAfterEventLoopTurn()
    t.deepEqual(sizes, [0])
  })
}
