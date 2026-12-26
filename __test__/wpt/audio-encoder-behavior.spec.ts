/**
 * AudioEncoder Behavior Tests (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * https://github.com/web-platform-tests/wpt
 *
 * Tests core AudioEncoder behavior including encode, flush, reset, queue management.
 */

import test from 'ava'

import {
  AudioData,
  AudioDecoder,
  AudioEncoder,
  EncodedAudioChunk,
  resetHardwareFallbackState,
  type AudioEncoderConfig,
} from '../../index.js'
import { generateSilence, generateSineTone } from '../helpers/audio-generator.js'
import {
  createCollectingCodecInit,
  endAfterEventLoopTurn,
  getDefaultCodecInit,
  makeAudioData,
  testClosedCodec,
  testUnconfiguredCodec,
  waitFor,
} from '../helpers/wpt-utils.js'

// Reset hardware fallback state before each test
test.beforeEach(() => {
  resetHardwareFallbackState()
})

// ============================================================================
// Construction Tests
// ============================================================================

test('AudioEncoder: construction with valid init', async (t) => {
  // Missing required fields should throw
  t.throws(
    () => {
      // @ts-expect-error - Testing missing fields
      new AudioEncoder({})
    },
    { instanceOf: TypeError },
  )

  // Valid init
  const encoder = new AudioEncoder(getDefaultCodecInit(t))
  t.is(encoder.state, 'unconfigured')
  encoder.close()

  await endAfterEventLoopTurn()
})

// ============================================================================
// Simple Encoding Tests
// ============================================================================

test('AudioEncoder: simple audio encoding', async (t) => {
  const sampleRate = 48000
  const totalDurationS = 1
  const dataCount = 10
  const { init, outputs } = createCollectingCodecInit<EncodedAudioChunk>()

  const encoder = new AudioEncoder(init)
  t.is(encoder.state, 'unconfigured')

  const config = {
    codec: 'opus',
    sampleRate,
    numberOfChannels: 2,
    bitrate: 256000,
  } as const

  encoder.configure(config)

  let timestampUs = 0
  const dataDurationS = totalDurationS / dataCount
  const dataLength = Math.floor(dataDurationS * config.sampleRate)

  for (let i = 0; i < dataCount; i++) {
    const data = generateSineTone(440, dataLength, config.numberOfChannels, config.sampleRate, 'f32', timestampUs)
    encoder.encode(data)
    data.close()
    timestampUs += Math.floor(dataDurationS * 1_000_000)
  }

  await encoder.flush()
  encoder.close()

  t.true(outputs.length >= dataCount, 'output count')
  t.is(outputs[0].timestamp, 0, 'first chunk timestamp')

  let totalEncodedDuration = 0
  for (const chunk of outputs) {
    t.true(chunk.byteLength > 0, 'chunk has data')
    t.true(chunk.timestamp <= timestampUs, 'chunk timestamp valid')
    t.true(chunk.duration != null && chunk.duration > 0, 'chunk has duration')
    totalEncodedDuration += chunk.duration ?? 0
  }

  // Total duration might be padded with silence
  t.true(totalEncodedDuration >= totalDurationS * 1_000_000, 'total encoded duration')
})

// ============================================================================
// Negative Timestamp Tests
// ============================================================================

test('AudioEncoder: encode with negative timestamp', async (t) => {
  const { init, outputs } = createCollectingCodecInit<EncodedAudioChunk>()

  const encoder = new AudioEncoder(init)

  encoder.configure({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
    bitrate: 256000,
  })

  const data = generateSineTone(440, 10000, 2, 48000, 'f32', -10000)
  encoder.encode(data)
  data.close()

  await encoder.flush()
  encoder.close()

  t.true(outputs.length >= 1)
  t.is(outputs[0].timestamp, -10000, 'negative timestamp preserved')
  for (const chunk of outputs) {
    t.true(chunk.byteLength > 0)
    t.true(chunk.timestamp >= -10000)
  }
})

// WPT: "Verify encoding closed AudioData throws."
test('AudioEncoder: encoding closed data throws', (t) => {
  const encoder = new AudioEncoder({
    output: () => {},
    error: () => {},
  })

  const data = new AudioData({
    format: 'f32-planar',
    sampleRate: 48000,
    numberOfFrames: 960,
    numberOfChannels: 2,
    timestamp: 0,
    data: new Uint8Array(960 * 2 * 4),
  })
  data.close()

  encoder.configure({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
  })

  t.throws(() => encoder.encode(data), { instanceOf: TypeError }, 'encoding closed data should throw')

  // The encoder must survive — a synchronous TypeError is not a codec error
  t.is(encoder.state, 'configured')
  encoder.close()
})

// ============================================================================
// Reset During Flush Tests
// ============================================================================

test('AudioEncoder: reset during flush', async (t) => {
  let outputs = 0
  let firstOutputPromise: Promise<void>
  let resolveFirstOutput: () => void

  firstOutputPromise = new Promise((resolve) => {
    resolveFirstOutput = resolve
  })

  const encoder = new AudioEncoder({
    output: () => {
      outputs++
      if (outputs === 1) {
        encoder.reset()
        resolveFirstOutput()
      }
    },
    error: () => {},
  })

  encoder.configure({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
    bitrate: 256000,
  })

  const frameCount = 1024
  const frame1 = generateSineTone(440, frameCount, 2, 48000, 'f32', 0)
  const frame2 = generateSineTone(440, frameCount, 2, 48000, 'f32', Math.floor((frameCount / 48000) * 1_000_000))

  encoder.encode(frame1)
  encoder.encode(frame2)

  const flushDone = encoder.flush()

  // Wait for first output and reset
  await firstOutputPromise

  // Flush should be aborted
  const flushError = await t.throwsAsync(flushDone)
  t.true(flushError instanceof DOMException)
  t.is(flushError.name, 'AbortError')

  await endAfterEventLoopTurn()
  t.is(outputs, 1, 'reset() drops the outputs queued after the first')

  frame1.close()
  frame2.close()
  encoder.close()
})

// ============================================================================
// encodeQueueSize Tests
// ============================================================================

test('AudioEncoder: encodeQueueSize tracking', async (t) => {
  const { init } = createCollectingCodecInit<EncodedAudioChunk>()

  const encoder = new AudioEncoder(init)

  // No encodes yet
  t.is(encoder.encodeQueueSize, 0)

  const config = {
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
    bitrate: 256000,
  } as const
  encoder.configure(config)

  // Still no encodes
  t.is(encoder.encodeQueueSize, 0)

  const totalDurationS = 1
  const dataCount = 100
  const datas: AudioData[] = []

  let timestampUs = 0
  const dataDurationS = totalDurationS / dataCount
  const dataLength = Math.floor(dataDurationS * config.sampleRate)

  for (let i = 0; i < dataCount; i++) {
    datas.push(generateSineTone(440, dataLength, config.numberOfChannels, config.sampleRate, 'f32', timestampUs))
    timestampUs += Math.floor(dataDurationS * 1_000_000)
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

  for (const data of datas) {
    encoder.encode(data)
  }

  t.true(encoder.encodeQueueSize >= 0)
  t.true(encoder.encodeQueueSize <= dataCount)

  await encoder.flush()

  // After flush, queue should be empty
  t.is(encoder.encodeQueueSize, 0, 'queue empty after flush')
  // The event for the last dequeue can run after flush() resolves.
  await waitFor(() => lastDequeueSize === 0, 'a dequeue event that sees the empty queue')
  t.true(dequeueCount >= 1, 'dequeue events fired')
  t.true(dequeueCount <= dataCount, `at most one event per encode, got ${dequeueCount}`)

  for (const data of datas) {
    encoder.encode(data)
    data.close()
  }
  t.true(encoder.encodeQueueSize >= 0)
  encoder.reset()
  t.is(encoder.encodeQueueSize, 0, 'queue empty after reset')

  encoder.close()
})

test('AudioEncoder: flush recreation preserves queue accounting for later encodes', async (t) => {
  const config = {
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
  } as const
  const encoder = new AudioEncoder({ output() {}, error: (error) => t.fail(error.message) })
  encoder.configure(config)

  let dequeueCount = 0
  let lastDequeueSize = Infinity
  encoder.ondequeue = () => {
    dequeueCount++
    lastDequeueSize = encoder.encodeQueueSize
  }

  const first = generateSilence(960, 2, 48000, 'f32', 0)
  const second = generateSilence(960, 2, 48000, 'f32', 20000)
  encoder.encode(first)
  const firstFlush = encoder.flush()
  encoder.encode(second)
  const secondFlush = encoder.flush()

  await Promise.all([firstFlush, secondFlush])
  // Both dequeues can share one event (as in Chrome); the last event must see
  // the emptied queue, so the second encode's dequeue was reported.
  await waitFor(() => lastDequeueSize === 0, 'a dequeue event that sees the empty queue')

  t.is(encoder.encodeQueueSize, 0)
  t.true(dequeueCount >= 1 && dequeueCount <= 2, `one event per encode at most, got ${dequeueCount}`)

  first.close()
  second.close()
  encoder.close()
})

// ============================================================================
// Decoder Config Emission Tests
// ============================================================================

test('AudioEncoder: emit decoder config and extra data', async (t) => {
  let outputCount = 0
  let decoderConfig: Record<string, unknown> | null = null

  const encoderConfig = {
    codec: 'opus',
    sampleRate: 24000,
    numberOfChannels: 1,
    bitrate: 96000,
  }

  const encoder = new AudioEncoder({
    output: (_chunk, metadata) => {
      outputCount++
      const config = metadata?.decoderConfig
      // Only first invocation should have config
      if (outputCount === 1) {
        t.truthy(config, 'first output has config')
        decoderConfig = config as unknown as Record<string, unknown>
      } else {
        t.is(config, undefined, 'subsequent outputs have no config')
      }
    },
    error: () => t.fail('unexpected error'),
  })

  encoder.configure(encoderConfig)

  // Large data should produce multiple outputs
  const largeData = generateSineTone(
    440,
    encoderConfig.sampleRate,
    encoderConfig.numberOfChannels,
    encoderConfig.sampleRate,
    'f32',
    0,
  )
  encoder.encode(largeData)
  await encoder.flush()

  t.true(outputCount > 1, 'multiple outputs')
  t.truthy(decoderConfig, 'got decoder config')
  t.is(decoderConfig!.codec, encoderConfig.codec, 'codec matches')
  t.is(decoderConfig!.sampleRate, encoderConfig.sampleRate, 'sampleRate matches')
  t.is(decoderConfig!.numberOfChannels, encoderConfig.numberOfChannels, 'numberOfChannels matches')

  t.is(Buffer.from(decoderConfig!.description as Uint8Array).toString('latin1', 0, 4), 'Opus')

  // Reconfigure and verify new decoder config
  decoderConfig = null
  outputCount = 0
  encoderConfig.bitrate = 256000
  encoder.configure(encoderConfig)
  encoder.encode(largeData)
  await encoder.flush()

  t.true(outputCount > 1, 'multiple outputs after reconfigure')
  t.truthy(decoderConfig, 'got decoder config after reconfigure')
  t.truthy(decoderConfig!.description)

  largeData.close()
  encoder.close()
})

test('AudioEncoder: FIFO reconfigure keeps decoder config with its producing context', async (t) => {
  const outputs: Array<{ timestamp: number; channels?: number }> = []
  const errors: Error[] = []
  const encoder = new AudioEncoder({
    output: (chunk, metadata) =>
      outputs.push({ timestamp: chunk.timestamp, channels: metadata?.decoderConfig?.numberOfChannels }),
    error: (error) => errors.push(error),
  })

  encoder.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 2 })
  const stereo = generateSilence(960, 2, 48000, 'f32', 0)
  encoder.encode(stereo)
  stereo.close()

  encoder.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 1 })
  const mono = generateSilence(960, 1, 48000, 'f32', 20000)
  encoder.encode(mono)
  mono.close()

  await encoder.flush()

  t.deepEqual(errors, [])
  t.deepEqual(
    outputs.filter((output) => output.channels !== undefined),
    [
      { timestamp: 0, channels: 2 },
      { timestamp: 20000, channels: 1 },
    ],
  )
  encoder.close()
})

// ============================================================================
// Encode-Decode Roundtrip Tests
// ============================================================================

test('AudioEncoder: encoding and decoding roundtrip', async (t) => {
  const inputs: AudioData[] = []
  const outputs: AudioData[] = []
  const errors: Error[] = []

  const decoder = new AudioDecoder({
    output: (data) => outputs.push(data),
    error: (error) => errors.push(error),
  })
  const encoder = new AudioEncoder({
    output: (chunk, metadata) => {
      const config = metadata?.decoderConfig
      if (config) decoder.configure(config as Parameters<typeof decoder.configure>[0])
      decoder.decode(chunk)
    },
    error: (error) => errors.push(error),
  })
  encoder.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 2, bitrate: 256000 })

  const frames = 4800
  for (let i = 0; i < 10; i++) {
    const data = makeAudioData(i * 100_000, 2, 48000, frames, AudioData)
    inputs.push(data)
    encoder.encode(data)
  }
  await encoder.flush()
  encoder.close()
  await decoder.flush()
  decoder.close()

  t.deepEqual(errors, [])
  t.is(outputs[0].format, 'f32')
  t.is(outputs[0].numberOfChannels, 2)
  t.is(outputs[0].sampleRate, 48000)

  const total = outputs.reduce((sum, data) => sum + data.numberOfFrames, 0)
  t.true(total >= 48000, `${total} frames of output, which padding can only make longer`)

  const input = new Float32Array(frames)
  const output = new Float32Array(total * 2)
  let position = 0
  for (const data of outputs) {
    data.copyTo(output.subarray(position), { planeIndex: 0 })
    position += data.numberOfFrames * 2
  }
  for (let channel = 0; channel < 2; channel++) {
    inputs[0].copyTo(input, { planeIndex: channel })
    let worst = 0
    for (let i = 0; i < frames; i++) worst = Math.max(worst, Math.abs(input[i] - output[i * 2 + channel]))
    t.true(worst < 0.5, `channel ${channel}: off by ${worst}`)
  }

  for (const data of [...inputs, ...outputs]) data.close()
})

// ============================================================================
// Channel Number Variation Tests
// ============================================================================

test('AudioEncoder: resamples channel number variations', async (t) => {
  let errorCount = 0
  let outputs = 0

  const encoder = new AudioEncoder({
    output: () => {
      outputs++
    },
    error: () => {
      errorCount++
    },
  })

  const config = {
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 1,
    bitrate: 128000,
  }
  encoder.configure(config)

  // Encode good data
  const goodData1 = generateSineTone(440, 4800, 1, 48000, 'f32', 0)
  const goodData2 = generateSineTone(440, 4800, 1, 48000, 'f32', 100000)
  encoder.encode(goodData1)
  encoder.encode(goodData2)
  await encoder.flush()

  t.is(errorCount, 0, 'no errors with good data')
  t.true(outputs > 0, 'got outputs')

  // A different input channel count is legal and must be resampled.
  outputs = 0
  const variedData = generateSineTone(440, 4800, 2, 48000, 'f32', 200000)
  encoder.encode(variedData)
  await encoder.flush()

  t.is(errorCount, 0, 'no error for legal channel conversion')
  t.true(outputs > 0, 'converted audio produces output')
  t.is(encoder.state as string, 'configured')

  goodData1.close()
  goodData2.close()
  variedData.close()
  encoder.close()
})

// ============================================================================
// Sample Rate Variation Tests
// ============================================================================

test('AudioEncoder: resamples sample rate variations', async (t) => {
  let errorCount = 0
  let outputs = 0

  const encoder = new AudioEncoder({
    output: () => {
      outputs++
    },
    error: () => {
      errorCount++
    },
  })

  const config = {
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 1,
    bitrate: 128000,
  }
  encoder.configure(config)

  // Encode good data
  const goodData1 = generateSineTone(440, 4800, 1, 48000, 'f32', 0)
  const goodData2 = generateSineTone(440, 4800, 1, 48000, 'f32', 100000)
  encoder.encode(goodData1)
  encoder.encode(goodData2)
  await encoder.flush()

  t.is(errorCount, 0, 'no errors with good data')
  t.true(outputs > 0, 'got outputs')

  // A different input sample rate is legal and must be resampled.
  outputs = 0
  const variedData = generateSineTone(440, 4410, 1, 44100, 'f32', 200000)
  encoder.encode(variedData)
  await encoder.flush()

  t.is(errorCount, 0, 'no error for legal sample-rate conversion')
  t.true(outputs > 0, 'converted audio produces output')
  t.is(encoder.state as string, 'configured')

  goodData1.close()
  goodData2.close()
  variedData.close()
  encoder.close()
})

// The configurations of WPT's variation tests. WPT also has them fail for input
// that does not match; this encoder converts such input instead (see above).
for (const [sampleRate, numberOfChannels] of [
  [48000, 1],
  [48000, 2],
  ...Array.from({ length: 10 }, (_, i) => [3000 + i * 10000, 1]),
]) {
  test(`AudioEncoder: Opus at ${sampleRate} Hz with ${numberOfChannels} channels`, async (t) => {
    const config = { codec: 'opus', sampleRate, numberOfChannels, bitrate: 128000 }
    t.true((await AudioEncoder.isConfigSupported(config)).supported)

    const { init, outputs, errors } = createCollectingCodecInit<EncodedAudioChunk>()
    const encoder = new AudioEncoder(init)
    encoder.configure(config)
    for (const timestamp of [0, 100_000]) {
      const data = makeAudioData(timestamp, numberOfChannels, sampleRate, sampleRate / 10, AudioData)
      encoder.encode(data)
      data.close()
    }
    await encoder.flush()
    t.deepEqual(errors, [])
    t.is(outputs[0].timestamp, 0)
    t.true(outputs.reduce((sum, chunk) => sum + chunk.duration!, 0) >= 200_000)
    encoder.close()
  })
}

// ============================================================================
// Closed/Unconfigured Codec Tests
// ============================================================================

test('AudioEncoder: closed encoder operations', async (t) => {
  const encoder = new AudioEncoder(getDefaultCodecInit(t))
  const data = generateSilence(1024, 2, 48000, 'f32', 0)

  await testClosedCodec(
    t,
    encoder,
    {
      codec: 'opus',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
    data,
  )

  data.close()
})

test('AudioEncoder: unconfigured encoder operations', async (t) => {
  const encoder = new AudioEncoder(getDefaultCodecInit(t))
  const data = generateSilence(1024, 2, 48000, 'f32', 0)

  await testUnconfiguredCodec(t, encoder, data)

  data.close()
  encoder.close()
})

// ============================================================================
// Opus Parameter Tests
// ============================================================================

const opusParameters: Array<[string, NonNullable<AudioEncoderConfig['opus']>]> = [
  ['Empty Opus config', {}],
  ['Opus with frameDuration', { frameDuration: 2500 }],
  ['Opus with complexity', { complexity: 10 }],
  ['Opus with useinbandfec', { packetlossperc: 15, useinbandfec: true }],
  ['Opus with usedtx', { usedtx: true }],
  [
    'Opus mixed parameters',
    { frameDuration: 40000, complexity: 0, packetlossperc: 10, useinbandfec: true, usedtx: true },
  ],
]

for (const [comment, opus] of opusParameters) {
  test(`AudioEncoder: encoding Opus with additional parameters: ${comment}`, async (t) => {
    const { init, outputs, errors } = createCollectingCodecInit<EncodedAudioChunk>()
    const encoder = new AudioEncoder(init)
    encoder.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 2, bitrate: 256000, opus })

    const dataCount = 10
    const dataDurationUs = 50_000
    for (let i = 0; i < dataCount; i++) {
      const data = makeAudioData(i * dataDurationUs, 2, 48000, 2400, AudioData)
      encoder.encode(data)
      data.close()
    }
    await encoder.flush()
    encoder.close()

    t.deepEqual(errors, [])
    t.true(outputs.length >= dataCount)
    t.is(outputs[0].timestamp, 0)
    let duration = 0
    for (const chunk of outputs) {
      t.true(chunk.byteLength > 0)
      // The last chunk may hold padding
      t.true(chunk.timestamp <= (dataCount + 1) * dataDurationUs)
      t.true(chunk.duration! > 0)
      duration += chunk.duration!
    }
    t.true(duration >= dataCount * dataDurationUs)
  })
}

// ============================================================================
// Reconfiguration Tests
// ============================================================================

test('AudioEncoder: reconfiguring flushes buffered data and applies new Opus options', async (t) => {
  const outputs: Array<{ duration: number | null; hasDecoderConfig: boolean }> = []
  const encoder = new AudioEncoder({
    output: (chunk, metadata) =>
      outputs.push({ duration: chunk.duration, hasDecoderConfig: metadata?.decoderConfig !== undefined }),
    error: (error) => t.fail(error.message),
  })
  const config = { codec: 'opus', sampleRate: 48000, numberOfChannels: 2, bitrate: 128000 }

  // 10 ms is less than the 20 ms frameDuration, so it stays buffered until the
  // next configure().
  encoder.configure({ ...config, opus: { frameDuration: 20000 } })
  const first = makeAudioData(0, 2, 48000, 480, AudioData)
  encoder.encode(first)
  first.close()

  encoder.configure({ ...config, opus: { frameDuration: 60000 } })
  const second = makeAudioData(20000, 2, 48000, 2880, AudioData)
  encoder.encode(second)
  second.close()

  await encoder.flush()
  encoder.close()

  t.true(outputs.length >= 2)
  t.deepEqual(outputs.slice(0, 2), [
    { duration: 20000, hasDecoderConfig: true },
    { duration: 60000, hasDecoderConfig: true },
  ])
})

test('AudioEncoder: reconfiguring with a new sampleRate flushes data buffered under the old one', async (t) => {
  const outputs: Array<number | undefined> = []
  const encoder = new AudioEncoder({
    output: (_chunk, metadata) => outputs.push(metadata?.decoderConfig?.sampleRate),
    error: (error) => t.fail(error.message),
  })

  encoder.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 2, bitrate: 64000 })
  const first = makeAudioData(0, 2, 48000, 480, AudioData)
  encoder.encode(first)
  first.close()

  encoder.configure({ codec: 'opus', sampleRate: 24000, numberOfChannels: 2, bitrate: 96000 })
  const second = makeAudioData(20000, 2, 24000, 480, AudioData)
  encoder.encode(second)
  second.close()

  await encoder.flush()
  encoder.close()

  t.true(outputs.length >= 2)
  t.deepEqual(outputs.slice(0, 2), [48000, 24000])
})

// w3c/webcodecs#755
test('AudioEncoder: no outputs from before reset() after reconfiguring in the output callback', async (t) => {
  const config = { codec: 'opus', sampleRate: 48000, numberOfChannels: 2 }
  let outputs = 0
  let flushAfterReset: Promise<void> | undefined
  const encoder = new AudioEncoder({
    output: () => {
      if (++outputs === 1) {
        encoder.reset()
        encoder.configure(config)
        // Resolves after every output queued before reset().
        flushAfterReset = encoder.flush()
      }
    },
    error: (error) => t.fail(error.message),
  })
  encoder.configure(config)

  // 20 packets at once, so more outputs are pending when the first one resets
  const data = makeAudioData(0, 2, 48000, 960 * 20, AudioData)
  encoder.encode(data)
  data.close()
  await t.throwsAsync(encoder.flush(), { instanceOf: DOMException, name: 'AbortError' })
  await flushAfterReset
  t.is(outputs, 1)
  encoder.close()
})
