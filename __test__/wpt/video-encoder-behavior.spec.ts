/**
 * VideoEncoder Behavior Tests (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * - wpt/webcodecs/video-encoder.https.any.js
 * - wpt/webcodecs/video-encoder-flush.https.any.js
 *
 * Tests core VideoEncoder behavior including encode, flush, reset, queue management.
 */

import test from 'ava'

import { EncodedVideoChunk, resetHardwareFallbackState, VideoEncoder, VideoFrame } from '../../index.js'
import { generateSolidColorI420Frame, TestColors } from '../helpers/frame-generator.js'
import {
  createCollectingCodecInit,
  endAfterEventLoopTurn,
  getDefaultCodecInit,
  testClosedCodec,
  testUnconfiguredCodec,
  waitFor,
} from '../helpers/wpt-utils.js'
import { createFrame } from '../helpers/wpt-frame-utils.js'

// Reset hardware fallback state before each test
test.beforeEach(() => {
  resetHardwareFallbackState()
})

const defaultConfig = {
  codec: 'vp8',
  width: 640,
  height: 480,
}

// ============================================================================
// Construction Tests
// WPT: "Test VideoEncoder construction"
// ============================================================================

test('VideoEncoder: construction with valid init', async (t) => {
  // Missing required fields should throw
  t.throws(
    () => {
      // @ts-expect-error - Testing missing fields
      new VideoEncoder({})
    },
    { instanceOf: TypeError },
  )

  // Valid init
  const encoder = new VideoEncoder(getDefaultCodecInit(t))
  t.is(encoder.state, 'unconfigured')
  encoder.close()

  await endAfterEventLoopTurn()
})

// ============================================================================
// Encode and Flush Tests
// WPT: "Test successful configure(), encode(), and flush()"
// ============================================================================

test('VideoEncoder: successful configure, encode, and flush', async (t) => {
  const { init, outputs } = createCollectingCodecInit<EncodedVideoChunk>()
  let decoderConfig: Record<string, unknown> | null = null

  const encoder = new VideoEncoder({
    output: (chunk, metadata) => {
      // WPT: assert_not_equals(metadata, null);
      t.truthy(metadata, 'metadata should not be null')
      init.output(chunk)
      if (metadata?.decoderConfig) {
        decoderConfig = metadata.decoderConfig as unknown as Record<string, unknown>
      }
    },
    error: init.error,
  })

  const encoderConfig = {
    codec: 'vp8',
    width: 640,
    height: 480,
    displayWidth: 800,
    displayHeight: 600,
  }

  encoder.configure(encoderConfig)

  const frame1 = createFrame(640, 480, 0)
  const frame2 = createFrame(640, 480, 33333)

  encoder.encode(frame1)
  encoder.encode(frame2)

  await encoder.flush()

  // WPT: Decoder config should be given with the first chunk
  t.truthy(decoderConfig, 'decoderConfig should be provided')
  t.is(decoderConfig!.codec, encoderConfig.codec, 'codec')
  t.true((decoderConfig!.codedHeight as number) >= encoderConfig.height, 'codedHeight')
  t.true((decoderConfig!.codedWidth as number) >= encoderConfig.width, 'codedWidth')

  // WPT: displayAspect assertions
  t.is(decoderConfig!.displayAspectHeight, encoderConfig.displayHeight, 'displayAspectHeight')
  t.is(decoderConfig!.displayAspectWidth, encoderConfig.displayWidth, 'displayAspectWidth')

  // WPT: colorSpace assertions
  const colorSpace = decoderConfig!.colorSpace as Record<string, unknown>
  for (const member of ['primaries', 'transfer', 'matrix', 'fullRange']) {
    t.not(colorSpace[member] ?? null, null, `colorSpace.${member} should not be null`)
  }

  // WPT: output chunk assertions
  t.is(outputs.length, 2, 'output count')
  t.is(outputs[0].timestamp, frame1.timestamp, 'first chunk timestamp')
  t.is(outputs[0].duration, frame1.duration, 'first chunk duration')
  t.is(outputs[1].timestamp, frame2.timestamp, 'second chunk timestamp')
  t.is(outputs[1].duration, frame2.duration, 'second chunk duration')

  frame1.close()
  frame2.close()
  encoder.close()
})

// ============================================================================
// encodeQueueSize Tests
// WPT: "encodeQueueSize test"
// ============================================================================

test('VideoEncoder: encodeQueueSize tracking', async (t) => {
  const { init } = createCollectingCodecInit<EncodedVideoChunk>()

  const encoder = new VideoEncoder(init)

  // No encodes yet
  t.is(encoder.encodeQueueSize, 0)

  encoder.configure({
    codec: 'vp8',
    width: 320,
    height: 200,
  })

  // Still no encodes
  t.is(encoder.encodeQueueSize, 0)

  const framesCount = 100
  const frames: VideoFrame[] = []
  for (let i = 0; i < framesCount; i++) {
    frames.push(generateSolidColorI420Frame(320, 200, TestColors.green, i * 16000))
  }

  // Track dequeue events
  // Dequeues before a queued dequeue event runs share that event (as in Chrome),
  // so there can be fewer events than encodes. The last event must see the
  // emptied queue: no dequeue goes unreported.
  let dequeueCount = 0
  let lastDequeueSize = Infinity
  encoder.ondequeue = () => {
    dequeueCount++
    lastDequeueSize = encoder.encodeQueueSize
  }

  for (const frame of frames) {
    encoder.encode(frame)
  }

  t.true(encoder.encodeQueueSize >= 0, 'queue size >= 0')
  t.true(encoder.encodeQueueSize <= framesCount, 'queue size <= frames count')

  await encoder.flush()

  // After flush, queue should be empty
  t.is(encoder.encodeQueueSize, 0, 'queue size after flush')
  // The event for the last dequeue can run after flush() resolves.
  await waitFor(() => lastDequeueSize === 0, 'a dequeue event that sees the empty queue')
  t.true(dequeueCount >= 1, 'dequeue events fired')
  t.true(dequeueCount <= framesCount, `at most one event per encode, got ${dequeueCount}`)

  // Clean up
  for (const frame of frames) {
    frame.close()
  }

  encoder.close()
})

// ============================================================================
// Reset Tests
// WPT: "Test successful reset() and re-confiugre()"
// ============================================================================

test('VideoEncoder: reset and reconfigure', async (t) => {
  const timestampStep = 40000
  const expectedBeforeReset = 3
  const outputsAfterReset: number[] = []
  const errors: Error[] = []
  let outputsBeforeReset = 0
  let resetCompleted = false

  const encoder = new VideoEncoder({
    output: (chunk) => {
      // pre-reset frames have even timestamps, after-reset frames odd ones
      if (chunk.timestamp % 2 !== 0) {
        outputsAfterReset.push(chunk.timestamp)
      } else if (++outputsBeforeReset === expectedBeforeReset) {
        encoder.reset()
        resetCompleted = true
      }
    },
    error: (error) => errors.push(error),
  })
  encoder.configure(defaultConfig)
  await encoder.flush()

  // Send 10x frames to the encoder, call reset() on it after x outputs, and make sure no more
  // chunks are emitted afterwards.
  let timestamp = 0
  const original = generateSolidColorI420Frame(640, 480, TestColors.yellow, 0)
  for (let i = 0; i < expectedBeforeReset * 10; i++) {
    const frame = new VideoFrame(original, { timestamp })
    timestamp += timestampStep
    encoder.encode(frame)
    frame.close()
  }
  original.close()

  await waitFor(() => resetCompleted, 'reset() should be called by output callback', 10000)
  t.is(outputsBeforeReset, expectedBeforeReset)
  t.is(encoder.encodeQueueSize, 0, 'queue cleared after reset')

  // Reconfigure with new dimensions
  encoder.configure({ ...defaultConfig, width: 800, height: 600 })
  const framesAfterReset = 5
  for (let i = 0; i < framesAfterReset; i++) {
    const frame = generateSolidColorI420Frame(800, 600, TestColors.cyan, timestamp + 1)
    timestamp += timestampStep
    encoder.encode(frame)
    frame.close()
  }
  await encoder.flush()

  t.deepEqual(errors, [])
  t.is(outputsAfterReset.length, framesAfterReset, 'all after-reset outputs have been emitted')
  t.is(outputsBeforeReset, expectedBeforeReset, 'no pre-reset output after reset() and flush()')
  t.is(encoder.encodeQueueSize, 0, 'queue empty after flush')

  encoder.close()
})

// WPT: "Test successful encode() after re-configure()."
test('VideoEncoder: encode after reconfigure', async (t) => {
  const { outputs, errors } = createCollectingCodecInit<EncodedVideoChunk>()

  const encoder = new VideoEncoder({
    output: (chunk) => outputs.push(chunk),
    error: (e) => errors.push(e),
  })

  encoder.configure(defaultConfig)

  const frame1 = generateSolidColorI420Frame(640, 480, TestColors.red, 0)
  const frame2 = generateSolidColorI420Frame(640, 480, TestColors.green, 33333)

  encoder.encode(frame1)
  encoder.configure(defaultConfig) // Reconfigure

  encoder.encode(frame2)

  await encoder.flush()

  t.is(encoder.encodeQueueSize, 0, 'queue size after encode')
  t.is(outputs.length, 2, 'number of chunks')
  t.is(outputs[0].timestamp, 0)
  t.is(outputs[1].timestamp, 33333)

  // Test with bad config
  const frame3 = generateSolidColorI420Frame(640, 480, TestColors.blue, 66666)
  encoder.encode(frame3)

  // Empty codec should throw TypeError synchronously
  t.throws(
    () => {
      encoder.configure({ ...defaultConfig, codec: '' })
    },
    { instanceOf: TypeError },
  )

  // Bogus codec should trigger error callback
  encoder.configure({ ...defaultConfig, codec: 'bogus' })

  const flushError = await t.throwsAsync(encoder.flush())
  t.is(flushError?.name, 'NotSupportedError')
  t.is(errors.length, 1)
  t.true((errors[0] as unknown) instanceof DOMException)
  t.is(errors[0].name, 'NotSupportedError')
  t.is(encoder.state, 'closed', 'state')

  frame1.close()
  frame2.close()
  frame3.close()
})

test('VideoEncoder: FIFO reconfigure keeps old metadata and resets conversion state', async (t) => {
  const outputs: Array<{ timestamp: number; width?: number; height?: number }> = []
  const errors: Error[] = []
  const encoder = new VideoEncoder({
    output: (chunk, metadata) =>
      outputs.push({
        timestamp: chunk.timestamp,
        width: metadata?.decoderConfig?.codedWidth,
        height: metadata?.decoderConfig?.codedHeight,
      }),
    error: (error) => errors.push(error),
  })

  encoder.configure({ codec: 'vp8', width: 16, height: 16, hardwareAcceleration: 'prefer-software' })
  const oldFrame = generateSolidColorI420Frame(16, 16, TestColors.red, 100)
  encoder.encode(oldFrame, { keyFrame: true })
  oldFrame.close()

  encoder.configure({ codec: 'vp8', width: 32, height: 32, hardwareAcceleration: 'prefer-software' })
  const newFrame = generateSolidColorI420Frame(32, 32, TestColors.green, 200)
  encoder.encode(newFrame, { keyFrame: true })
  newFrame.close()

  await encoder.flush()

  t.deepEqual(errors, [])
  t.deepEqual(outputs, [
    { timestamp: 100, width: 16, height: 16 },
    { timestamp: 200, width: 32, height: 32 },
  ])
  encoder.close()
})

// ============================================================================
// Closed Codec Tests
// WPT: "Verify closed VideoEncoder operations"
// ============================================================================

test('VideoEncoder: closed encoder operations', async (t) => {
  const encoder = new VideoEncoder(getDefaultCodecInit(t))
  const frame = generateSolidColorI420Frame(640, 480, TestColors.red, 0)

  await testClosedCodec(t, encoder, defaultConfig, frame)

  frame.close()
})

// ============================================================================
// Unconfigured Codec Tests
// WPT: "Verify unconfigured VideoEncoder operations"
// ============================================================================

test('VideoEncoder: unconfigured encoder operations', async (t) => {
  const encoder = new VideoEncoder(getDefaultCodecInit(t))
  const frame = generateSolidColorI420Frame(640, 480, TestColors.red, 0)

  await testUnconfiguredCodec(t, encoder, frame)

  frame.close()
  encoder.close()
})

// ============================================================================
// Closed Frame Tests
// WPT: "Verify encoding closed frames throws."
// ============================================================================

test('VideoEncoder: encoding closed frame throws', (t) => {
  const encoder = new VideoEncoder({
    output: () => {},
    error: () => {},
  })

  const frame = generateSolidColorI420Frame(640, 480, TestColors.red, 0)
  frame.close()

  encoder.configure(defaultConfig)

  t.throws(
    () => {
      encoder.encode(frame)
    },
    { instanceOf: TypeError },
    'encoding closed frame should throw',
  )

  encoder.close()
})

// ============================================================================
// Negative Timestamp Tests
// WPT: "Encode video with negative timestamp"
// ============================================================================

test('VideoEncoder: encode with negative timestamp', async (t) => {
  const { init, outputs } = createCollectingCodecInit<EncodedVideoChunk>()

  const encoder = new VideoEncoder(init)
  encoder.configure(defaultConfig)

  const frame = generateSolidColorI420Frame(640, 480, TestColors.magenta, -10000)
  encoder.encode(frame)
  frame.close()

  await encoder.flush()

  t.is(outputs.length, 1, 'output count')
  t.is(outputs[0].timestamp, -10000, 'negative timestamp preserved')
  t.true(outputs[0].byteLength > 0, 'chunk has data')

  encoder.close()
})

// WPT: "Encode video preserves unset, zero, and duplicate-timestamp durations"
test('VideoEncoder: unset, zero, and duplicate-timestamp durations', async (t) => {
  const { init, outputs } = createCollectingCodecInit<EncodedVideoChunk>()
  const encoder = new VideoEncoder(init)
  encoder.configure(defaultConfig)

  const original = generateSolidColorI420Frame(640, 480, TestColors.green, 0)
  const times = [
    { timestamp: 0, duration: null },
    { timestamp: 10000, duration: 0 },
    { timestamp: 20000, duration: 111 },
    { timestamp: 20000, duration: 222 },
  ]
  for (const { timestamp, duration } of times) {
    const frame = new VideoFrame(original, { timestamp, duration: duration ?? undefined })
    t.is(frame.duration, duration)
    encoder.encode(frame)
    frame.close()
  }
  original.close()
  await encoder.flush()
  encoder.close()

  t.deepEqual(
    outputs.map(({ timestamp, duration }) => ({ timestamp, duration })),
    times,
  )
})

// WPT: "Reconfiguring VideoEncoder with unsupported config blocks subsequent encodes and closes
// encoder"
test('VideoEncoder: unsupported reconfigure blocks subsequent encodes', async (t) => {
  const { init, outputs, errors } = createCollectingCodecInit<EncodedVideoChunk>()
  const encoder = new VideoEncoder(init)
  const config = { codec: 'vp8', width: 64, height: 64 }
  encoder.configure(config)
  await encoder.flush()

  encoder.configure({ ...config, width: 1000000 })
  const frame = generateSolidColorI420Frame(64, 64, TestColors.red, 0)
  encoder.encode(frame)
  t.is(encoder.encodeQueueSize, 1)
  frame.close()

  await waitFor(() => errors.length > 0, 'the error callback', 10000)
  t.is(errors[0].name, 'NotSupportedError')
  t.is(encoder.state, 'closed')
  t.is(encoder.encodeQueueSize, 0)
  t.is(outputs.length, 0)
})

// ============================================================================
// Display Dimensions Tests
// ============================================================================

test('VideoEncoder: displayWidth and displayHeight in output', async (t) => {
  let decoderConfig: Record<string, unknown> | null = null

  const encoder = new VideoEncoder({
    output: (_chunk, metadata) => {
      if (metadata?.decoderConfig) {
        decoderConfig = metadata.decoderConfig as unknown as Record<string, unknown>
      }
    },
    error: () => {},
  })

  encoder.configure({
    codec: 'vp8',
    width: 640,
    height: 480,
    displayWidth: 1280,
    displayHeight: 960,
  })

  const frame = generateSolidColorI420Frame(640, 480, TestColors.white, 0)
  encoder.encode(frame)
  frame.close()

  await encoder.flush()

  t.truthy(decoderConfig)
  t.is(decoderConfig!.displayAspectWidth, 1280, 'displayAspectWidth')
  t.is(decoderConfig!.displayAspectHeight, 960, 'displayAspectHeight')

  encoder.close()
})

// ============================================================================
// Bitrate Mode Tests
// ============================================================================

test('VideoEncoder: bitrateMode constant', async (t) => {
  const support = await VideoEncoder.isConfigSupported({
    codec: 'vp8',
    width: 640,
    height: 480,
    bitrate: 1000000,
    bitrateMode: 'constant',
  })
  t.true(support.supported)

  const { init, outputs } = createCollectingCodecInit<EncodedVideoChunk>()

  const encoder = new VideoEncoder(init)
  encoder.configure({
    codec: 'vp8',
    width: 640,
    height: 480,
    bitrate: 1000000,
    bitrateMode: 'constant',
  })

  const frame = generateSolidColorI420Frame(640, 480, TestColors.red, 0)
  encoder.encode(frame)
  frame.close()

  await encoder.flush()

  t.true(outputs.length > 0)
  encoder.close()
})

test('VideoEncoder: bitrateMode variable', async (t) => {
  const support = await VideoEncoder.isConfigSupported({
    codec: 'vp8',
    width: 640,
    height: 480,
    bitrate: 1000000,
    bitrateMode: 'variable',
  })
  t.true(support.supported)

  const { init, outputs } = createCollectingCodecInit<EncodedVideoChunk>()

  const encoder = new VideoEncoder(init)
  encoder.configure({
    codec: 'vp8',
    width: 640,
    height: 480,
    bitrate: 1000000,
    bitrateMode: 'variable',
  })

  const frame = generateSolidColorI420Frame(640, 480, TestColors.blue, 0)
  encoder.encode(frame)
  frame.close()

  await encoder.flush()

  t.true(outputs.length > 0)
  encoder.close()
})

// ============================================================================
// Latency Mode Tests
// ============================================================================

test('VideoEncoder: latencyMode quality', async (t) => {
  const support = await VideoEncoder.isConfigSupported({
    codec: 'vp8',
    width: 640,
    height: 480,
    latencyMode: 'quality',
  })
  t.true(support.supported)

  const { init, outputs } = createCollectingCodecInit<EncodedVideoChunk>()

  const encoder = new VideoEncoder(init)
  encoder.configure({
    codec: 'vp8',
    width: 640,
    height: 480,
    latencyMode: 'quality',
  })

  const frame = generateSolidColorI420Frame(640, 480, TestColors.green, 0)
  encoder.encode(frame)
  frame.close()

  await encoder.flush()

  t.true(outputs.length > 0)
  encoder.close()
})

test('VideoEncoder: latencyMode realtime', async (t) => {
  const support = await VideoEncoder.isConfigSupported({
    codec: 'vp8',
    width: 640,
    height: 480,
    latencyMode: 'realtime',
  })
  t.true(support.supported)

  const { init, outputs } = createCollectingCodecInit<EncodedVideoChunk>()

  const encoder = new VideoEncoder(init)
  encoder.configure({
    codec: 'vp8',
    width: 640,
    height: 480,
    latencyMode: 'realtime',
  })

  const frame = generateSolidColorI420Frame(640, 480, TestColors.yellow, 0)
  encoder.encode(frame)
  frame.close()

  await encoder.flush()

  t.true(outputs.length > 0)
  encoder.close()
})

// ============================================================================
// Flush Tests
// WPT: video-encoder-flush.https.any.js
// ============================================================================

const FLUSH_VARIANTS = {
  AV1: { codec: 'av01.0.04M.08' },
  VP8: { codec: 'vp8' },
  'H.264': { codec: 'avc1.42001e', avc: { format: 'avc' as const } },
}

for (const [name, variant] of Object.entries(FLUSH_VARIANTS)) {
  const config = { ...variant, width: 640, height: 480, displayWidth: 800, displayHeight: 600 }

  // WPT: "Test reset during flush"
  test(`VideoEncoder: reset during flush, ${name}`, async (t) => {
    const errors: Error[] = []
    let outputs = 0
    const encoder = new VideoEncoder({
      output: () => {
        outputs++
        encoder.reset()
      },
      error: (error) => errors.push(error),
    })
    encoder.configure(config)
    for (const [i, color] of [TestColors.red, TestColors.blue].entries()) {
      const frame = generateSolidColorI420Frame(640, 480, color, i * 33333)
      encoder.encode(frame)
      frame.close()
    }

    const error = await t.throwsAsync(encoder.flush())
    t.is(error?.name, 'AbortError')
    t.is(outputs, 1, 'no output after reset()')
    t.deepEqual(errors, [])
    encoder.close()
  })

  // WPT: "Test new flush after reset in a flush callback"
  test(`VideoEncoder: new flush after reset in callback, ${name}`, async (t) => {
    const frame1 = generateSolidColorI420Frame(640, 480, TestColors.red, 0)
    const frame2 = generateSolidColorI420Frame(640, 480, TestColors.blue, 33333)
    const errors: Error[] = []
    let flushInCallback: Promise<void> | undefined
    const timestamps: number[] = []
    const encoder = new VideoEncoder({
      output: (chunk) => {
        timestamps.push(chunk.timestamp)
        if (flushInCallback) return
        encoder.reset()
        encoder.configure(config)
        encoder.encode(frame2)
        flushInCallback = encoder.flush()
      },
      error: (error) => errors.push(error),
    })
    encoder.configure(config)
    encoder.encode(frame1)

    const error = await t.throwsAsync(encoder.flush())
    t.is(error?.name, 'AbortError')
    await flushInCallback
    t.deepEqual(timestamps, [0, 33333])
    t.deepEqual(errors, [])

    frame1.close()
    frame2.close()
    encoder.close()
  })
}
