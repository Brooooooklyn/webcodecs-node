/**
 * VideoDecoder Behavior Tests (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * - wpt/webcodecs/video-decoder.https.any.js (constructor, closed/unconfigured operations)
 * - wpt/webcodecs/videoDecoder-codec-specific.https.any.js (decode behavior patterns)
 *
 * Tests core VideoDecoder behavior including decode, flush, reset, queue management.
 *
 * Note: The WPT video-decoder.https.any.js focuses on config validation which is
 * covered in video-decoder-config.spec.ts. This file tests actual decode operations.
 */

import test from 'ava'

import { EncodedVideoChunk, resetHardwareFallbackState, VideoDecoder, VideoEncoder, VideoFrame } from '../../index.js'
import type { VideoDecoderConfig } from '../../standard.js'
import { generateSolidColorI420Frame, TestColors } from '../helpers/frame-generator.js'
import {
  createCollectingCodecInit,
  createErrorTrackingCodecInit,
  endAfterEventLoopTurn,
  getDefaultCodecInit,
  testClosedCodec,
  testUnconfiguredCodec,
  waitFor,
} from '../helpers/wpt-utils.js'

// Reset hardware fallback state before each test
test.beforeEach(() => {
  resetHardwareFallbackState()
})

// Helper to create encoded chunks from an encoder
async function createEncodedChunks(
  codec: string,
  width: number,
  height: number,
  count: number,
): Promise<{ chunks: EncodedVideoChunk[]; config: VideoDecoderConfig }> {
  const chunks: EncodedVideoChunk[] = []
  let decoderConfig: VideoDecoderConfig | null = null
  let error: Error | undefined

  const encoder = new VideoEncoder({
    output: (chunk, metadata) => {
      chunks.push(chunk)
      if (metadata?.decoderConfig && !decoderConfig) {
        decoderConfig = metadata.decoderConfig as unknown as VideoDecoderConfig
      }
    },
    error: (e) => (error = e),
  })

  encoder.configure({
    codec,
    width,
    height,
  })

  for (let i = 0; i < count; i++) {
    const frame = generateSolidColorI420Frame(width, height, TestColors.blue, i * 33333)
    encoder.encode(frame, { keyFrame: i === 0 })
    frame.close()
  }

  await encoder.flush()
  encoder.close()
  if (error) throw error
  if (chunks.length !== count) throw new Error(`${chunks.length} of ${count} chunks`)

  return { chunks, config: decoderConfig! }
}

// ============================================================================
// Construction Tests
// WPT: "Test VideoDecoder construction" (video-decoder.https.any.js)
// ============================================================================

test('VideoDecoder: construction with valid init', async (t) => {
  // Missing required fields should throw
  t.throws(
    () => {
      // @ts-expect-error - Testing missing fields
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
// Decode and Flush Tests
// ============================================================================

test('VideoDecoder: decode a key frame', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 2)

  const { init, outputs } = createCollectingCodecInit<VideoFrame>()

  const decoder = new VideoDecoder(init)
  decoder.configure(config)
  decoder.decode(chunks[0])

  await decoder.flush()

  t.is(outputs.length, 1, 'output count')
  t.is(outputs[0].timestamp, chunks[0].timestamp, 'timestamp')

  outputs[0].close()
  decoder.close()
})

test('VideoDecoder: decode non-key frame first fails', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 3)

  const deltaChunk = chunks[1]
  t.is(deltaChunk.type, 'delta')

  const decoder = new VideoDecoder({
    output: () => {},
    error: (e) => t.fail(e.message),
  })

  decoder.configure(config)

  // Decoding a delta frame first should throw DataError (native DOMException)
  t.throws(() => decoder.decode(deltaChunk), { instanceOf: DOMException, name: 'DataError' })

  decoder.close()
})

// Spec: flush() synchronously sets [[key chunk required]] = true
test('VideoDecoder: decode delta chunk after flush throws DataError', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 20)

  const data = new Uint8Array(chunks[0].byteLength)
  chunks[0].copyTo(data)
  const deltaChunk = new EncodedVideoChunk({ type: 'delta', timestamp: 1000, data })

  const decoder = new VideoDecoder({
    output: () => {},
    error: (e) => t.fail(e.message),
  })
  decoder.configure(config)
  decoder.decode(chunks[0])
  await decoder.flush()

  t.throws(() => decoder.decode(deltaChunk), { instanceOf: DOMException, name: 'DataError' })

  decoder.close()
})

// Spec: configure() synchronously sets [[key chunk required]] = true
test('VideoDecoder: decode delta chunk after reconfigure throws DataError', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 20)

  const data = new Uint8Array(chunks[0].byteLength)
  chunks[0].copyTo(data)
  const deltaChunk = new EncodedVideoChunk({ type: 'delta', timestamp: 1000, data })

  const decoder = new VideoDecoder({
    output: () => {},
    error: (e) => t.fail(e.message),
  })
  decoder.configure(config)
  decoder.decode(chunks[0])

  // Reconfigure re-arms the key-chunk requirement synchronously
  decoder.configure(config)

  t.throws(() => decoder.decode(deltaChunk), { instanceOf: DOMException, name: 'DataError' })

  decoder.close()
})

// Spec: [[key chunk required]] is main-thread state — the worker's reconfigure
// step must not clear a key chunk already accepted by decode()
test('VideoDecoder: reconfigure does not clobber accepted key chunk', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 20)

  const data = new Uint8Array(chunks[0].byteLength)
  chunks[0].copyTo(data)
  const keyChunk = new EncodedVideoChunk({ type: 'key', timestamp: 0, data })
  const deltaChunk = new EncodedVideoChunk({ type: 'delta', timestamp: 1000, data })

  const decoder = new VideoDecoder({
    output: (frame) => frame.close(),
    error: (e) => t.fail(e.message),
  })
  decoder.configure(config)

  // Reconfigure re-arms the requirement, then a key chunk satisfies it
  decoder.configure(config)
  decoder.decode(keyChunk)

  // Queue drain proves the worker ran the queued Reconfigure then the Decode
  await waitFor(() => decoder.decodeQueueSize === 0, 'decode queue drained', 30_000)

  // The key was already accepted — a later delta must not throw
  t.notThrows(() => decoder.decode(deltaChunk), 'delta after accepted key should not throw')

  decoder.close()
})

// ============================================================================
// Reset Tests
// ============================================================================

test('VideoDecoder: reset suppresses outputs', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 20)

  const timestamps: number[] = []

  const decoder = new VideoDecoder({
    output: (frame) => {
      timestamps.push(frame.timestamp)
      if (timestamps.length === 1) {
        decoder.reset()
      }
      frame.close()
    },
    error: (e) => t.fail(e.message),
  })

  decoder.configure(config)

  // Get actual encoded data from the first chunk
  const chunkData = new Uint8Array(chunks[0].byteLength)
  chunks[0].copyTo(chunkData)

  // Queue many decodes with actual encoded data
  for (let i = 0; i < 16; i++) {
    decoder.decode(
      new EncodedVideoChunk({
        type: 'key',
        timestamp: i * 33333,
        data: chunkData,
      }),
    )
  }

  // Wait for first output and reset
  await waitFor(() => timestamps.length > 0, 'the first output')
  t.is(decoder.decodeQueueSize, 0, 'queue should be empty after reset')

  // Reconfigure and decode more
  decoder.configure(config)
  decoder.decode(new EncodedVideoChunk({ type: 'key', timestamp: -1, data: chunkData }))

  await decoder.flush()

  t.deepEqual(timestamps, [0, -1], 'one output from before the reset, one from after it')
  decoder.close()
})

test('VideoDecoder: reset during flush', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 3)

  let outputs = 0

  const decoder = new VideoDecoder({
    output: (frame) => {
      outputs++
      if (outputs === 1) {
        decoder.reset()
      }
      frame.close()
    },
    error: (e) => t.fail(e.message),
  })

  decoder.configure(config)
  decoder.decode(chunks[0])
  decoder.decode(chunks[1])

  await t.throwsAsync(decoder.flush(), { instanceOf: DOMException, name: 'AbortError' })
  t.is(outputs, 1, 'no output after the reset')

  decoder.close()
})

// ============================================================================
// Closed Codec Tests
// ============================================================================

test('VideoDecoder: closed decoder operations', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 1)

  const decoder = new VideoDecoder(getDefaultCodecInit(t))

  await testClosedCodec(t, decoder, config, chunks[0])
})

// ============================================================================
// Unconfigured Codec Tests
// ============================================================================

test('VideoDecoder: unconfigured decoder operations', async (t) => {
  const { chunks } = await createEncodedChunks('vp8', 320, 240, 1)

  const decoder = new VideoDecoder(getDefaultCodecInit(t))

  await testUnconfiguredCodec(t, decoder, chunks[0])

  decoder.close()
})

// ============================================================================
// decodeQueueSize Tests
// ============================================================================

test('VideoDecoder: decodeQueueSize tracking', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 10)

  const decoder = new VideoDecoder({
    output: (frame) => frame.close(),
    error: (e) => t.fail(e.message),
  })

  // No decodes yet
  t.is(decoder.decodeQueueSize, 0)

  decoder.configure(config)

  // Still no decodes
  t.is(decoder.decodeQueueSize, 0)

  // Track dequeue events
  // Dequeues before a queued dequeue event runs share that event (as in Chrome),
  // so there can be fewer events than decodes. The last event must see the
  // emptied queue: no dequeue goes unreported.
  let dequeueCount = 0
  let lastDequeueSize = Infinity
  decoder.ondequeue = () => {
    dequeueCount++
    lastDequeueSize = decoder.decodeQueueSize
  }

  for (const chunk of chunks) {
    decoder.decode(chunk)
  }

  t.true(decoder.decodeQueueSize >= 0)
  t.true(decoder.decodeQueueSize <= chunks.length)

  await decoder.flush()

  // After flush, queue should be empty
  t.is(decoder.decodeQueueSize, 0, 'queue empty after flush')
  // The event for the last dequeue can run after flush() resolves.
  await waitFor(() => lastDequeueSize === 0, 'a dequeue event that sees the empty queue')
  t.true(dequeueCount >= 1, 'dequeue events fired')
  t.true(dequeueCount <= chunks.length, `at most one event per decode, got ${dequeueCount}`)

  // Reset also clears queue
  for (const chunk of chunks) {
    decoder.decode(chunk)
  }

  t.true(decoder.decodeQueueSize >= 0)
  decoder.reset()
  t.is(decoder.decodeQueueSize, 0, 'queue empty after reset')

  decoder.close()
})

// ============================================================================
// Negative Timestamp Tests
// ============================================================================

test('VideoDecoder: decode with negative timestamp', async (t) => {
  // Create a chunk with negative timestamp
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 1)

  // Create new chunk with negative timestamp
  const originalData = new Uint8Array(chunks[0].byteLength)
  chunks[0].copyTo(originalData)

  const negativeChunk = new EncodedVideoChunk({
    type: 'key',
    timestamp: -42,
    data: originalData,
  })

  const { init, outputs } = createCollectingCodecInit<VideoFrame>()

  const decoder = new VideoDecoder(init)
  decoder.configure(config)
  decoder.decode(negativeChunk)

  await decoder.flush()

  t.is(outputs.length, 1, 'output count')
  t.is(outputs[0].timestamp, -42, 'negative timestamp preserved')

  outputs[0].close()
  decoder.close()
})

// ============================================================================
// Empty Frame Tests
// ============================================================================

test('VideoDecoder: decode empty frame triggers error', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 1)

  const { init, outputs, gotError } = createErrorTrackingCodecInit<VideoFrame>()

  const decoder = new VideoDecoder({
    output: (frame) => {
      outputs.push(frame)
      frame.close()
    },
    error: init.error,
  })

  decoder.configure(config)
  decoder.decode(chunks[0]) // Decode good frame first

  // Decode empty frame
  const emptyChunk = new EncodedVideoChunk({
    type: 'key',
    timestamp: 1,
    data: new ArrayBuffer(0),
  })
  decoder.decode(emptyChunk)

  await t.throwsAsync(decoder.flush(), { instanceOf: DOMException, name: 'EncodingError' })

  const error = await gotError
  t.true(error instanceof DOMException)
  t.is(error.name, 'EncodingError')
  t.is(decoder.state, 'closed', 'decoder closed after error')
})

// ============================================================================
// Decoding After Flush Tests
// ============================================================================

test('VideoDecoder: decoding after flush', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 2)

  const { init, outputs } = createCollectingCodecInit<VideoFrame>()

  const decoder = new VideoDecoder({
    output: (frame) => {
      outputs.push(frame)
      frame.close()
    },
    error: init.error,
  })

  decoder.configure(config)
  decoder.decode(chunks[0])

  await decoder.flush()
  t.is(outputs.length, 1, 'first decode')

  decoder.decode(chunks[0])
  await decoder.flush()
  t.is(outputs.length, 2, 'second decode after flush')

  decoder.close()
})

// ============================================================================
// Configure, Reset, Configure Tests
// ============================================================================

test('VideoDecoder: configure, reset, configure does not stall', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 1)

  const { init, outputs } = createCollectingCodecInit<VideoFrame>()

  const decoder = new VideoDecoder({
    output: (frame) => {
      outputs.push(frame)
      frame.close()
    },
    error: init.error,
  })

  decoder.configure(config)
  decoder.reset()
  decoder.configure(config)
  decoder.decode(chunks[0])

  await decoder.flush()

  t.is(outputs.length, 1, 'output after reset and reconfigure')
  t.is(outputs[0].timestamp, chunks[0].timestamp)

  decoder.close()
})

test('VideoDecoder: reconfigure snapshots description at configure() time', async (t) => {
  const { chunks, config } = await createEncodedChunks('avc1.42001E', 320, 240, 1)

  const { init, outputs, errors } = createCollectingCodecInit<VideoFrame>()
  const decoder = new VideoDecoder({
    output: (frame) => {
      init.output(frame)
      frame.close()
    },
    error: init.error,
  })

  decoder.configure(config)
  t.is(decoder.state, 'configured')

  // Reconfigure queues the config for the worker via microtask; the
  // description must be snapshotted synchronously because a caller write after
  // configure() returns still precedes the worker's copy.
  const src = config.description
  if (!src) return t.fail('the encoder gives an avcC')
  const mutableDescription = new Uint8Array(
    ArrayBuffer.isView(src) ? src.buffer.slice(src.byteOffset, src.byteOffset + src.byteLength) : src.slice(0),
  )
  decoder.configure({ ...config, description: mutableDescription })
  mutableDescription.fill(0xff)

  decoder.decode(chunks[0])
  await decoder.flush()

  t.deepEqual(
    errors.map((e) => e.message),
    [],
    'no decoder errors after mutating reconfigure description',
  )
  t.is(outputs.length, 1)
  decoder.close()
})

// ============================================================================
// New Flush After Reset in Callback Tests
// ============================================================================

test('VideoDecoder: new flush after reset in callback', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 2)

  const secondFlush: Promise<void>[] = []
  let outputs = 0

  const decoder = new VideoDecoder({
    output: (frame) => {
      if (outputs === 0) {
        decoder.reset()
        frame.close()

        // Reconfigure and start new flush
        decoder.configure(config)
        decoder.decode(chunks[0])
        secondFlush.push(decoder.flush())
      } else {
        frame.close()
      }
      outputs++
    },
    error: (e) => t.fail(e.message),
  })

  decoder.configure(config)
  decoder.decode(chunks[0])

  // First flush should be aborted
  await t.throwsAsync(decoder.flush(), { instanceOf: DOMException, name: 'AbortError' })

  t.is(secondFlush.length, 1)
  await secondFlush[0]

  t.is(outputs, 2, 'got two outputs')

  decoder.close()
})

// ============================================================================
// Low Latency Decoding Tests
// ============================================================================

test('VideoDecoder: optimizeForLatency decoding', async (t) => {
  const { chunks, config } = await createEncodedChunks('vp8', 320, 240, 1)

  let outputReceived = false

  const decoder = new VideoDecoder({
    output: (frame) => {
      outputReceived = true
      frame.close()
    },
    error: (e) => t.fail(e.message),
  })

  decoder.configure({
    ...config,
    optimizeForLatency: true,
  })

  decoder.decode(chunks[0])

  // With optimizeForLatency, frame should be output without flushing
  await waitFor(() => outputReceived, 'Output should be received without flush', 5000)

  t.true(outputReceived)

  decoder.close()
})
