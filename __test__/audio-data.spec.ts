/**
 * AudioData API Conformance Tests
 *
 * Tests WebCodecs AudioData specification compliance.
 */

import test from 'ava'

import { AudioData } from '../index.js'
import {
  generateSilence,
  generateSineTone,
  getBytesPerSample,
  calculateAudioSize,
  TestSampleRates,
  TestChannels,
  calculateRMS,
} from './helpers/index.js'

// ============================================================================
// Constructor Tests
// ============================================================================

test('AudioData: constructor with F32 interleaved data', (t) => {
  const numberOfFrames = 1024
  const numberOfChannels = 2
  const sampleRate = 48000
  const timestamp = 1000

  const audio = generateSilence(numberOfFrames, numberOfChannels, sampleRate, 'f32', timestamp)

  t.is(audio.format, 'f32')
  t.is(audio.numberOfFrames, numberOfFrames)
  t.is(audio.numberOfChannels, numberOfChannels)
  t.is(audio.sampleRate, sampleRate)
  t.is(audio.timestamp, timestamp)

  audio.close()
})

test('AudioData: constructor with S16 data', (t) => {
  const numberOfFrames = 512
  const numberOfChannels = 1
  const sampleRate = 44100
  const timestamp = 2000

  const audio = generateSilence(numberOfFrames, numberOfChannels, sampleRate, 's16', timestamp)

  t.is(audio.format, 's16')
  t.is(audio.numberOfFrames, numberOfFrames)
  t.is(audio.numberOfChannels, numberOfChannels)
  t.is(audio.sampleRate, sampleRate)

  audio.close()
})

test('AudioData: constructor calculates duration', (t) => {
  const numberOfFrames = 960
  const numberOfChannels = 2
  const sampleRate = 48000
  const timestamp = 0
  // Duration should be calculated: 960/48000 * 1000000 = 20000 microseconds

  const bytesPerSample = getBytesPerSample('f32')
  const dataSize = numberOfFrames * numberOfChannels * bytesPerSample
  const buffer = new Uint8Array(dataSize)

  const audio = new AudioData({
    format: 'f32',
    sampleRate,
    numberOfFrames,
    numberOfChannels,
    timestamp,
    data: buffer,
  })

  t.is(audio.timestamp, timestamp)
  // Duration is calculated from frames and sample rate
  t.truthy(audio.duration)

  audio.close()
})

// ============================================================================
// Property Tests
// ============================================================================

test('AudioData: format property returns correct sample format', (t) => {
  const formats = ['u8', 's16', 's32', 'f32'] as const

  for (const format of formats) {
    const audio = generateSilence(256, 1, 48000, format, 0)
    t.is(audio.format, format, `Format ${format} not preserved`)
    audio.close()
  }
})

test('AudioData: numberOfFrames is correct', (t) => {
  const frameCounts = [256, 512, 960, 1024, 2048, 4096]

  for (const numberOfFrames of frameCounts) {
    const audio = generateSilence(numberOfFrames, 2, 48000, 'f32', 0)
    t.is(audio.numberOfFrames, numberOfFrames, `Frame count ${numberOfFrames} not preserved`)
    audio.close()
  }
})

test('AudioData: numberOfChannels is correct', (t) => {
  for (const [name, channels] of Object.entries(TestChannels)) {
    const audio = generateSilence(1024, channels, 48000, 'f32', 0)
    t.is(audio.numberOfChannels, channels, `Channel count mismatch for ${name}`)
    audio.close()
  }
})

test('AudioData: sampleRate property', (t) => {
  for (const [name, rate] of Object.entries(TestSampleRates)) {
    const audio = generateSilence(1024, 2, rate, 'f32', 0)
    t.is(audio.sampleRate, rate, `Sample rate mismatch for ${name}`)
    audio.close()
  }
})

test('AudioData: timestamp property', (t) => {
  const timestamps = [0, 1000, 33333, 1000000, 9007199254740991]

  for (const ts of timestamps) {
    const audio = generateSilence(1024, 2, 48000, 'f32', ts)
    t.is(audio.timestamp, ts, `Timestamp ${ts} not preserved`)
    audio.close()
  }
})

test('AudioData: duration property (optional)', (t) => {
  // Without duration - should be calculated from frames and sample rate
  const audio1 = generateSilence(48000, 2, 48000, 'f32', 0)
  // Duration should be ~1 second (1,000,000 microseconds)
  t.true(audio1.duration !== null, 'Duration should be calculated')
  audio1.close()
})

// ============================================================================
// Method Tests
// ============================================================================

test('AudioData: allocationSize() returns correct size', (t) => {
  const testCases = [
    { frames: 256, channels: 1, format: 'u8' as const },
    { frames: 512, channels: 2, format: 's16' as const },
    { frames: 1024, channels: 2, format: 's32' as const },
    { frames: 960, channels: 2, format: 'f32' as const },
  ]

  for (const { frames, channels, format } of testCases) {
    const audio = generateSilence(frames, channels, 48000, format, 0)
    const expectedSize = calculateAudioSize(frames, channels, format)
    t.is(
      audio.allocationSize({ planeIndex: 0 }),
      expectedSize,
      `allocationSize mismatch for ${frames}x${channels} ${format}`,
    )
    audio.close()
  }
})

test('AudioData: copyTo() extracts audio data', (t) => {
  const audio = generateSineTone(440, 1024, 2, 48000, 'f32', 0)

  const size = audio.allocationSize({ planeIndex: 0 })
  const buffer = new Uint8Array(size)

  audio.copyTo(buffer, { planeIndex: 0 })

  // Sine tone should have non-zero data
  const rms = calculateRMS(buffer, 'f32')
  t.true(rms > 0.1, 'Sine tone should have significant amplitude')

  audio.close()
})

test('AudioData: copyTo() preserves data round-trip', (t) => {
  const numberOfFrames = 256
  const numberOfChannels = 2
  const format = 'f32'
  const bytesPerSample = getBytesPerSample(format)

  // Create source data with a pattern
  const sourceSize = numberOfFrames * numberOfChannels * bytesPerSample
  const sourceData = new Uint8Array(sourceSize)
  const view = new DataView(sourceData.buffer)

  for (let i = 0; i < numberOfFrames * numberOfChannels; i++) {
    const value = Math.sin((i / (numberOfFrames * numberOfChannels)) * Math.PI * 2)
    view.setFloat32(i * bytesPerSample, value, true) // little-endian
  }

  const audio = new AudioData({
    format,
    sampleRate: 48000,
    numberOfFrames,
    numberOfChannels,
    timestamp: 0,
    data: sourceData,
  })

  // Extract and compare
  const extractedData = new Uint8Array(sourceSize)
  audio.copyTo(extractedData, { planeIndex: 0 })

  for (let i = 0; i < sourceSize; i++) {
    t.is(extractedData[i], sourceData[i], `Data mismatch at byte ${i}`)
  }

  audio.close()
})

test('AudioData: clone() creates independent copy', (t) => {
  const audio = generateSineTone(440, 1024, 2, 48000, 'f32', 12345, 0.5)

  const cloned = audio.clone()

  // Properties should match
  t.is(cloned.format, audio.format)
  t.is(cloned.numberOfFrames, audio.numberOfFrames)
  t.is(cloned.numberOfChannels, audio.numberOfChannels)
  t.is(cloned.sampleRate, audio.sampleRate)
  t.is(cloned.timestamp, audio.timestamp)

  // Close original - clone should still work
  audio.close()

  // Clone should still be accessible
  t.is(cloned.numberOfFrames, 1024)

  const size = cloned.allocationSize({ planeIndex: 0 })
  const buffer = new Uint8Array(size)
  t.notThrows(() => cloned.copyTo(buffer, { planeIndex: 0 }))

  cloned.close()
})

test('AudioData: close() releases resources', (t) => {
  const audio = generateSilence(1024, 2, 48000, 'f32', 0)

  // Should not throw
  t.notThrows(() => audio.close())

  // Idempotent - calling close again should not throw
  t.notThrows(() => audio.close())
})

test('AudioData: properties after close', (t) => {
  const audio = generateSilence(1024, 2, 48000, 'f32', 0)

  // Capture timestamp before close (should be preserved)
  const originalTimestamp = audio.timestamp

  audio.close()

  // Per W3C spec, after close:
  // - format should be null
  // - sampleRate should be 0
  // - numberOfFrames should be 0
  // - numberOfChannels should be 0
  // - timestamp should be preserved
  t.is(audio.format, null, 'format should be null after close')
  t.is(audio.sampleRate, 0, 'sampleRate should be 0 after close')
  t.is(audio.numberOfFrames, 0, 'numberOfFrames should be 0 after close')
  t.is(audio.numberOfChannels, 0, 'numberOfChannels should be 0 after close')
  t.is(audio.timestamp, originalTimestamp, 'timestamp should be preserved after close')
})

// ============================================================================
// Edge Case Tests
// ============================================================================

test('AudioData: minimum frame count (1 frame)', (t) => {
  const format = 'f32'
  const bytesPerSample = getBytesPerSample(format)
  const buffer = new Uint8Array(1 * 1 * bytesPerSample)

  const audio = new AudioData({
    format,
    sampleRate: 48000,
    numberOfFrames: 1,
    numberOfChannels: 1,
    timestamp: 0,
    data: buffer,
  })

  t.is(audio.numberOfFrames, 1)
  t.is(audio.numberOfChannels, 1)

  audio.close()
})

test('AudioData: timestamp of 0 is valid', (t) => {
  const audio = generateSilence(1024, 2, 48000, 'f32', 0)
  t.is(audio.timestamp, 0)
  audio.close()
})

test('AudioData: large timestamp values', (t) => {
  // 1 hour in microseconds
  const oneHourUs = 3600 * 1000000
  const audio = generateSilence(1024, 2, 48000, 'f32', oneHourUs)
  t.is(audio.timestamp, oneHourUs)
  audio.close()
})

test('AudioData: different sample rates', (t) => {
  const rates = [8000, 16000, 22050, 32000, 44100, 48000, 96000]

  for (const rate of rates) {
    const audio = generateSilence(1024, 2, rate, 'f32', 0)
    t.is(audio.sampleRate, rate, `Sample rate ${rate} not preserved`)
    audio.close()
  }
})

// ============================================================================
// Audio Content Tests
// ============================================================================

test('AudioData: silence has near-zero amplitude', (t) => {
  const audio = generateSilence(1024, 2, 48000, 'f32', 0)

  const size = audio.allocationSize({ planeIndex: 0 })
  const buffer = new Uint8Array(size)
  audio.copyTo(buffer, { planeIndex: 0 })

  const rms = calculateRMS(buffer, 'f32')
  t.true(rms < 0.001, 'Silence should have near-zero amplitude')

  audio.close()
})

test('AudioData: sine tone has expected amplitude', (t) => {
  const amplitude = 0.5
  const audio = generateSineTone(440, 4096, 1, 48000, 'f32', 0, amplitude)

  const size = audio.allocationSize({ planeIndex: 0 })
  const buffer = new Uint8Array(size)
  audio.copyTo(buffer, { planeIndex: 0 })

  const rms = calculateRMS(buffer, 'f32')
  // RMS of sine wave is amplitude / sqrt(2) ~= 0.707 * amplitude
  const expectedRms = amplitude / Math.sqrt(2)
  t.true(Math.abs(rms - expectedRms) < 0.05, `RMS ${rms} should be close to ${expectedRms}`)

  audio.close()
})

const LAYOUTS = [
  ['u8', Uint8Array],
  ['s16', Int16Array],
  ['s32', Int32Array],
  ['f32', Float32Array],
] as const

test('AudioData: copyTo() changes the layout of any sample type, from any frame on', (t) => {
  const [frames, channels] = [7, 3]
  for (const [type, Samples] of LAYOUTS) {
    for (const from of [type, `${type}-planar`] as const) {
      // Sample n of channel c is 10 * c + n
      const data = new Samples(frames * channels)
      for (let i = 0; i < frames; i++) {
        for (let c = 0; c < channels; c++) data[from === type ? i * channels + c : c * frames + i] = 10 * c + i
      }
      const audio = new AudioData({
        format: from,
        sampleRate: 48000,
        numberOfFrames: frames,
        numberOfChannels: channels,
        timestamp: 0,
        data,
      })
      const interleaved = new Samples(3 * channels)
      audio.copyTo(interleaved, { planeIndex: 0, format: type, frameOffset: 2, frameCount: 3 })
      t.deepEqual([...interleaved], [2, 12, 22, 3, 13, 23, 4, 14, 24], `${from} to ${type}`)
      for (let c = 0; c < channels; c++) {
        const plane = new Samples(5)
        audio.copyTo(plane, { planeIndex: c, format: `${type}-planar`, frameOffset: 2 })
        t.deepEqual(
          [...plane],
          [2, 3, 4, 5, 6].map((n) => 10 * c + n),
          `${from} to ${type}-planar`,
        )
      }
      audio.close()
    }
  }
})

test('AudioData: what it cannot hold is refused by name', (t) => {
  const init = { format: 'f32', sampleRate: 48000, numberOfChannels: 1, numberOfFrames: 1, timestamp: 0 } as const
  const make = (changes: Partial<AudioDataInit>) => () =>
    new AudioData({ ...init, data: new Uint8Array(16), ...changes })
  // The sizes of the first two are 0 and 4 in 64 bits
  for (const [numberOfFrames, numberOfChannels, size] of [
    [2 ** 31, 2 ** 31, '18446744073709551616'],
    [2 ** 32 - 1, 2 ** 32 - 1, '73786976260478468100'],
    [2 ** 31, 1, '8589934592'],
  ] as const) {
    for (const format of ['f32', 'f32-planar'] as const) {
      t.throws(make({ numberOfFrames, numberOfChannels, format }), {
        instanceOf: TypeError,
        message: `data buffer too small: need ${size} bytes, got 16`,
      })
    }
  }
  t.throws(make({ sampleRate: 0.5 }), { instanceOf: TypeError, message: 'sampleRate must be at least 1' })
  t.like(t.throws(make({ sampleRate: 3e9 }), { instanceOf: DOMException }), {
    name: 'NotSupportedError',
    message: 'sampleRate must be at most 2147483647',
  })
})

test('AudioData: copyTo() of no frames writes nothing', (t) => {
  for (const [type, Samples] of LAYOUTS) {
    const audio = new AudioData({
      format: type,
      sampleRate: 48000,
      numberOfFrames: 4,
      numberOfChannels: 2,
      timestamp: 0,
      data: new Samples(8).fill(1),
    })
    for (const format of ['u8', 's16', 's32', 'f32', 'u8-planar', 's16-planar', 's32-planar', 'f32-planar'] as const) {
      const options = { planeIndex: 0, format, frameCount: 0 }
      t.is(audio.allocationSize(options), 0)
      const destination = new Uint8Array(4).fill(7)
      audio.copyTo(destination, options)
      t.deepEqual([...destination], [7, 7, 7, 7], `${type} to ${format}`)
    }
    audio.close()
  }
})

test('AudioData: copyTo() converts arguments before checking closed state and rejects detached buffers', (t) => {
  const audio = generateSilence(16, 1, 48000, 'f32', 0)

  // WebIDL order: destination converts before options getters run
  let optionsRead = false
  t.throws(
    () =>
      audio.copyTo(123 as never, {
        get planeIndex() {
          optionsRead = true
          return 99
        },
      }),
    { instanceOf: TypeError },
  )
  t.false(optionsRead)

  // Detached ArrayBuffer throws TypeError even with frameCount: 0
  const detached = new ArrayBuffer(64)
  ;(detached as ArrayBuffer & { transfer(): ArrayBuffer }).transfer()
  t.throws(() => audio.copyTo(detached, { planeIndex: 0, frameCount: 0 }), { instanceOf: TypeError })

  // Options getter detaching destination throws TypeError even with frameCount: 0
  const toDetach = new Uint8Array(64)
  t.throws(
    () =>
      audio.copyTo(toDetach, {
        get planeIndex() {
          ;(toDetach.buffer as ArrayBuffer & { transfer(): ArrayBuffer }).transfer()
          return 0
        },
        frameCount: 0,
      }),
    { instanceOf: TypeError },
  )

  // Invalid destination on a closed AudioData throws TypeError, not InvalidStateError
  audio.close()
  t.throws(() => audio.copyTo(123 as never, { planeIndex: 0 }), { instanceOf: TypeError })
})
