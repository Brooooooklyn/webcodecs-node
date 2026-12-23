/**
 * AudioDecoder Behavior Tests (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * https://github.com/web-platform-tests/wpt
 *
 * Tests core AudioDecoder behavior including decode, flush, reset, queue management.
 */

import test from 'ava'

import { AudioData, AudioDecoder, AudioEncoder, EncodedAudioChunk, resetHardwareFallbackState } from '../../index.js'
import type { AudioDecoderConfig } from '../../standard.js'
import { generateSilence } from '../helpers/audio-generator.js'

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

// Helper to create encoded audio chunks from an encoder
async function createEncodedChunks(
  codec: string,
  sampleRate: number,
  channels: number,
  count: number,
): Promise<{ chunks: EncodedAudioChunk[]; config: AudioDecoderConfig }> {
  const chunks: EncodedAudioChunk[] = []
  let decoderConfig: AudioDecoderConfig | null = null

  const encoder = new AudioEncoder({
    output: (chunk, metadata) => {
      chunks.push(chunk)
      if (metadata?.decoderConfig && !decoderConfig) {
        decoderConfig = metadata.decoderConfig as unknown as AudioDecoderConfig
      }
    },
    error: () => {},
  })

  encoder.configure({
    codec,
    sampleRate,
    numberOfChannels: channels,
  })

  for (let i = 0; i < count; i++) {
    const audioData = generateSilence(1024, channels, sampleRate, 'f32', i * 1024 * (1000000 / sampleRate))
    encoder.encode(audioData)
    audioData.close()
  }

  await encoder.flush()
  encoder.close()

  if (chunks.length < count) throw new Error(`encoder made ${chunks.length} chunks of ${count}`)
  return { chunks, config: decoderConfig! }
}

// ============================================================================
// Construction Tests
// ============================================================================

test('AudioDecoder: construction with valid init', async (t) => {
  // Missing required fields should throw
  t.throws(
    () => {
      // @ts-expect-error - Testing missing fields
      new AudioDecoder({})
    },
    { instanceOf: TypeError },
  )

  // Valid init
  const decoder = new AudioDecoder(getDefaultCodecInit(t))
  t.is(decoder.state, 'unconfigured')
  decoder.close()

  await endAfterEventLoopTurn()
})

// ============================================================================
// Decode and Flush Tests
// ============================================================================

test('AudioDecoder: decode and flush', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 3)

  const { init, outputs } = createCollectingCodecInit<AudioData>()

  const decoder = new AudioDecoder({
    output: (data) => {
      outputs.push(data)
      data.close()
    },
    error: init.error,
  })

  decoder.configure(config)

  for (const chunk of chunks) {
    decoder.decode(chunk)
  }

  await decoder.flush()

  t.is(outputs.length, chunks.length)
  decoder.close()
})

test('AudioDecoder: decode single chunk', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 1)

  const { init, outputs } = createCollectingCodecInit<AudioData>()

  const decoder = new AudioDecoder({
    output: (data) => {
      outputs.push(data)
      data.close()
    },
    error: init.error,
  })

  decoder.configure(config)
  decoder.decode(chunks[0])

  await decoder.flush()

  t.is(outputs.length, 1, 'output count')

  decoder.close()
})

// ============================================================================
// Reset Tests
// ============================================================================

test('AudioDecoder: reset suppresses outputs', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 10)

  let outputs = 0
  let resetDone = false

  const decoder = new AudioDecoder({
    output: (data) => {
      outputs++
      if (outputs === 1) {
        decoder.reset()
        resetDone = true
      }
      data.close()
    },
    error: () => {},
  })

  decoder.configure(config)

  // Queue many decodes
  for (let i = 0; i < 5; i++) {
    decoder.decode(chunks[i])
  }

  // Wait for first output and reset
  await waitFor(() => resetDone, 'Reset should happen after first output', 5000)

  t.true(resetDone)
  t.is(decoder.decodeQueueSize, 0, 'queue should be empty after reset')

  // Reconfigure and decode more
  decoder.configure(config)
  decoder.decode(chunks[0])

  await decoder.flush()

  t.is(outputs, 2, 'one output before reset() and one after')
  decoder.close()
})

test('AudioDecoder: reset during flush', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 3)

  let outputs = 0
  let flushPromise: Promise<void> | null = null

  const decoder = new AudioDecoder({
    output: (data) => {
      outputs++
      if (outputs === 1) {
        decoder.reset()
      }
      data.close()
    },
    error: () => {},
  })

  decoder.configure(config)
  decoder.decode(chunks[0])
  decoder.decode(chunks[1])

  flushPromise = decoder.flush()

  // Wait for output and reset
  await waitFor(() => outputs >= 1, 'Should get at least one output', 5000)

  // Flush should have been aborted
  const flushError = await t.throwsAsync(flushPromise)
  t.true(flushError instanceof DOMException)
  t.is(flushError.name, 'AbortError')

  await endAfterEventLoopTurn()
  t.is(outputs, 1, 'no output after reset()')

  decoder.close()
})

// ============================================================================
// Closed Codec Tests
// ============================================================================

test('AudioDecoder: closed decoder operations', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 1)

  const decoder = new AudioDecoder(getDefaultCodecInit(t))

  await testClosedCodec(t, decoder, config, chunks[0])
})

// ============================================================================
// Unconfigured Codec Tests
// ============================================================================

test('AudioDecoder: unconfigured decoder operations', async (t) => {
  const { chunks } = await createEncodedChunks('opus', 48000, 2, 1)

  const decoder = new AudioDecoder(getDefaultCodecInit(t))

  await testUnconfiguredCodec(t, decoder, chunks[0])

  decoder.close()
})

// ============================================================================
// decodeQueueSize Tests
// ============================================================================

test('AudioDecoder: decodeQueueSize tracking', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 10)

  const decoder = new AudioDecoder({
    output: (data) => data.close(),
    error: () => {},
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

test('AudioDecoder: decode with negative timestamp', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 1)

  const originalData = new Uint8Array(chunks[0].byteLength)
  chunks[0].copyTo(originalData)

  // The decoder drops the pre-skip of the description, which takes up time
  // only before zero
  const preSkip = Buffer.from(config.description as Uint8Array).readUInt16LE(10)
  t.true(preSkip > 0)
  const discarded = Math.round((preSkip / 48000) * 1_000_000)

  for (const [timestamp, expected] of [
    [-42, -42 + discarded],
    [42, 42],
  ]) {
    const { init, outputs } = createCollectingCodecInit<AudioData>()
    const decoder = new AudioDecoder({ output: (data) => outputs.push(data), error: init.error })
    decoder.configure(config)
    decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp, data: originalData }))
    await decoder.flush()

    t.is(outputs.length, 1, 'output count')
    t.is(outputs[0].timestamp, expected)
    outputs[0].close()
    decoder.close()
  }
})

// WPT: "Decode a delta frame without keyframe" — first chunk must be key
test('AudioDecoder: decode delta chunk first throws DataError', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 1)

  // Re-wrap real encoded bytes as 'delta' — type is caller-controlled
  const data = new Uint8Array(chunks[0].byteLength)
  chunks[0].copyTo(data)
  const deltaChunk = new EncodedAudioChunk({ type: 'delta', timestamp: 0, data })

  const decoder = new AudioDecoder({
    output: () => {},
    error: () => {},
  })
  decoder.configure(config)

  try {
    decoder.decode(deltaChunk)
    t.fail('decode delta first should throw DataError')
  } catch (error) {
    t.true(error instanceof DOMException, 'error should be DOMException instance')
    t.is((error as DOMException).name, 'DataError', 'error name should be DataError')
  }

  decoder.close()
})

test('AudioDecoder: decode delta chunk after key is accepted', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 1)

  const data = new Uint8Array(chunks[0].byteLength)
  chunks[0].copyTo(data)
  const deltaChunk = new EncodedAudioChunk({ type: 'delta', timestamp: 1000, data })

  const decoder = new AudioDecoder({
    output: () => {},
    error: () => {},
  })
  decoder.configure(config)

  decoder.decode(chunks[0])
  t.notThrows(() => decoder.decode(deltaChunk), 'delta after key should not throw')

  decoder.close()
})

// Spec: flush() synchronously sets [[key chunk required]] = true
test('AudioDecoder: decode delta chunk after flush throws DataError', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 1)

  const data = new Uint8Array(chunks[0].byteLength)
  chunks[0].copyTo(data)
  const deltaChunk = new EncodedAudioChunk({ type: 'delta', timestamp: 1000, data })

  const decoder = new AudioDecoder({
    output: () => {},
    error: () => {},
  })
  decoder.configure(config)
  decoder.decode(chunks[0])
  await decoder.flush()

  try {
    decoder.decode(deltaChunk)
    t.fail('decode delta after flush should throw DataError')
  } catch (error) {
    t.is((error as DOMException).name, 'DataError', 'error name should be DataError')
  }

  decoder.close()
})

// Spec: configure() synchronously sets [[key chunk required]] = true
test('AudioDecoder: decode delta chunk after reconfigure throws DataError', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 1)

  const data = new Uint8Array(chunks[0].byteLength)
  chunks[0].copyTo(data)
  const deltaChunk = new EncodedAudioChunk({ type: 'delta', timestamp: 1000, data })

  const decoder = new AudioDecoder({
    output: () => {},
    error: () => {},
  })
  decoder.configure(config)
  decoder.decode(chunks[0])

  // Reconfigure re-arms the key-chunk requirement synchronously
  decoder.configure(config)

  try {
    decoder.decode(deltaChunk)
    t.fail('decode delta after reconfigure should throw DataError')
  } catch (error) {
    t.is((error as DOMException).name, 'DataError', 'error name should be DataError')
  }

  decoder.close()
})

// Spec: [[key chunk required]] is main-thread state — the worker's reconfigure
// step must not clear a key chunk already accepted by decode()
test('AudioDecoder: reconfigure does not clobber accepted key chunk', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 1)

  const data = new Uint8Array(chunks[0].byteLength)
  chunks[0].copyTo(data)
  const keyChunk = new EncodedAudioChunk({ type: 'key', timestamp: 0, data })
  const deltaChunk = new EncodedAudioChunk({ type: 'delta', timestamp: 1000, data })

  const { init, outputs } = createCollectingCodecInit<AudioData>()
  const decoder = new AudioDecoder({
    output: (d) => {
      outputs.push(d)
    },
    error: init.error,
  })
  decoder.configure(config)

  // Reconfigure re-arms the requirement, then a key chunk satisfies it
  decoder.configure(config)
  decoder.decode(keyChunk)

  // Opus packets are self-contained: output proves the worker has processed
  // both the queued Reconfigure and the Decode command
  await waitFor(() => outputs.length > 0, 'output after reconfigure', 30_000)

  // The key was already accepted — a later delta must not throw
  t.notThrows(() => decoder.decode(deltaChunk), 'delta after accepted key should not throw')

  outputs.forEach((d) => d.close())
  decoder.close()
})

// ============================================================================
// Empty Frame Tests
// ============================================================================

test('AudioDecoder: decode empty chunk triggers error', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 1)

  const { init, outputs, gotError } = createErrorTrackingCodecInit<AudioData>()

  const decoder = new AudioDecoder({
    output: (data) => {
      outputs.push(data)
      data.close()
    },
    error: init.error,
  })

  decoder.configure(config)
  decoder.decode(chunks[0]) // Decode good chunk first

  // Decode empty chunk
  const emptyChunk = new EncodedAudioChunk({
    type: 'key',
    timestamp: 1000,
    data: new ArrayBuffer(0),
  })
  decoder.decode(emptyChunk)

  await t.throwsAsync(decoder.flush(), { instanceOf: DOMException, name: 'EncodingError' })

  const error = await gotError
  t.true(error instanceof DOMException)
  t.is(error.name, 'EncodingError')
  t.is(outputs.length, 1, 'the good chunk before it is delivered')
  t.is(decoder.state, 'closed', 'decoder closed after error')
})

// ============================================================================
// Decoding After Flush Tests
// ============================================================================

test('AudioDecoder: decoding after flush', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 2)

  const { init, outputs } = createCollectingCodecInit<AudioData>()

  const decoder = new AudioDecoder({
    output: (data) => {
      outputs.push(data)
      data.close()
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

test('AudioDecoder: configure, reset, configure does not stall', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 1)

  const { init, outputs } = createCollectingCodecInit<AudioData>()

  const decoder = new AudioDecoder({
    output: (data) => {
      outputs.push(data)
      data.close()
    },
    error: init.error,
  })

  decoder.configure(config)
  decoder.reset()
  decoder.configure(config)
  decoder.decode(chunks[0])

  await decoder.flush()

  t.is(outputs.length, 1, 'output after reset and reconfigure')

  decoder.close()
})

// ============================================================================
// New Flush After Reset in Callback Tests
// ============================================================================

test('AudioDecoder: new flush after reset in callback', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 2)

  let firstFlushPromise: Promise<void>
  let secondFlushPromise: Promise<void> | null = null
  let outputs = 0

  const decoder = new AudioDecoder({
    output: (data) => {
      if (outputs === 0) {
        decoder.reset()
        data.close()

        // Reconfigure and start new flush
        decoder.configure(config)
        decoder.decode(chunks[0])
        secondFlushPromise = decoder.flush()
      } else {
        data.close()
      }
      outputs++
    },
    error: () => {},
  })

  decoder.configure(config)
  decoder.decode(chunks[0])
  firstFlushPromise = decoder.flush()

  // First flush should be aborted
  const firstFlushError = await t.throwsAsync(firstFlushPromise)
  t.true(firstFlushError instanceof DOMException)
  t.is(firstFlushError.name, 'AbortError')

  // Wait for second flush (may be set by callback)
  // eslint-disable-next-line @typescript-eslint/await-thenable -- type narrowing limitation
  if (secondFlushPromise) await secondFlushPromise

  t.is(outputs, 2, 'one output for each flush')

  decoder.close()
})

// ============================================================================
// Sample Rate Mismatch Tests
// ============================================================================

test('AudioDecoder: output matches decoder config sample rate', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 1)

  let outputData: AudioData | null = null

  const decoder = new AudioDecoder({
    output: (data) => {
      outputData = data
    },
    error: () => {},
  })

  decoder.configure(config)
  decoder.decode(chunks[0])

  await decoder.flush()

  t.truthy(outputData)
  t.is(outputData!.sampleRate, 48000, 'sample rate matches')
  t.is(outputData!.numberOfChannels, 2, 'channel count matches')

  outputData!.close()
  decoder.close()
})

// ============================================================================
// Multiple Decode Sessions Tests
// ============================================================================

test('AudioDecoder: multiple decode sessions', async (t) => {
  const { chunks, config } = await createEncodedChunks('opus', 48000, 2, 3)

  let totalOutputs = 0

  const decoder = new AudioDecoder({
    output: (data) => {
      totalOutputs++
      data.close()
    },
    error: () => {},
  })

  // First session
  decoder.configure(config)
  decoder.decode(chunks[0])
  await decoder.flush()

  const firstSessionOutputs = totalOutputs

  // Reset and second session
  decoder.reset()
  decoder.configure(config)
  decoder.decode(chunks[0])
  decoder.decode(chunks[1])
  await decoder.flush()

  t.is(firstSessionOutputs, 1)
  t.is(totalOutputs, 3)

  decoder.close()
})
