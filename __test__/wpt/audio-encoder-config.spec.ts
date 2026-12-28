/**
 * AudioEncoder Configuration Tests (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * https://github.com/web-platform-tests/wpt
 *
 * Tests invalid configurations, unsupported configurations, and valid configurations
 * for AudioEncoder.isConfigSupported() and AudioEncoder.configure().
 */

import test from 'ava'

import { AudioEncoder, resetHardwareFallbackState, type AudioEncoderConfig } from '../../index.js'
import { endAfterEventLoopTurn, getDefaultCodecInit } from '../helpers/wpt-utils.js'

// Reset hardware fallback state before each test
test.beforeEach(() => {
  resetHardwareFallbackState()
})

// ============================================================================
// Invalid Configurations - Should throw TypeError
// ============================================================================

const invalidConfigs = [
  {
    comment: 'Missing codec',
    config: {
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
  {
    comment: 'Empty codec',
    config: {
      codec: '',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
  {
    comment: 'Missing sampleRate',
    config: {
      codec: 'opus',
      numberOfChannels: 2,
    },
  },
  {
    comment: 'Missing numberOfChannels',
    config: {
      codec: 'opus',
      sampleRate: 48000,
    },
  },
  {
    comment: 'Zero sampleRate',
    config: {
      codec: 'opus',
      sampleRate: 0,
      numberOfChannels: 2,
    },
  },
  {
    comment: 'Zero channels',
    config: {
      codec: 'opus',
      sampleRate: 8000,
      numberOfChannels: 0,
    },
  },
  {
    comment: 'Bit rate too big',
    config: { codec: 'opus', sampleRate: 8000, numberOfChannels: 2, bitrate: 6e9 },
  },
  {
    comment: 'Bit rate present but equal to zero',
    config: { codec: 'opus', sampleRate: 8000, numberOfChannels: 2, bitrate: 0 },
  },
  {
    comment: 'Opus complexity too big',
    config: { codec: 'opus', sampleRate: 8000, numberOfChannels: 2, opus: { complexity: 11 } },
  },
  {
    comment: 'Opus packetlossperc too big',
    config: { codec: 'opus', sampleRate: 8000, numberOfChannels: 2, opus: { packetlossperc: 101 } },
  },
  {
    comment: 'Opus frame duration too small',
    config: { codec: 'opus', sampleRate: 8000, numberOfChannels: 2, opus: { frameDuration: 0 } },
  },
  {
    comment: 'Opus frame duration too big',
    config: { codec: 'opus', sampleRate: 8000, numberOfChannels: 2, opus: { frameDuration: 120 * 1000 + 1 } },
  },
  {
    comment: 'Invalid Opus frameDuration',
    config: { codec: 'opus', sampleRate: 8000, numberOfChannels: 2, opus: { frameDuration: 2501 } },
  },
  {
    comment: 'Bitrate is too low for Opus',
    config: { codec: 'opus', sampleRate: 48000, numberOfChannels: 2, bitrate: 1 },
  },
]

// Test isConfigSupported() rejects invalid configs
for (const entry of invalidConfigs) {
  test(`AudioEncoder.isConfigSupported() rejects invalid config: ${entry.comment}`, async (t) => {
    await t.throwsAsync(
      AudioEncoder.isConfigSupported(entry.config as Parameters<typeof AudioEncoder.isConfigSupported>[0]),
      { instanceOf: TypeError },
      `isConfigSupported should throw TypeError for: ${entry.comment}`,
    )
  })
}

// Test configure() throws on invalid configs
for (const entry of invalidConfigs) {
  test(`AudioEncoder.configure() throws TypeError for invalid config: ${entry.comment}`, (t) => {
    const encoder = new AudioEncoder(getDefaultCodecInit(t))

    t.throws(
      () => {
        encoder.configure(entry.config as Parameters<typeof encoder.configure>[0])
      },
      { instanceOf: TypeError },
      `configure should throw TypeError for: ${entry.comment}`,
    )

    t.is(encoder.state, 'unconfigured')
    encoder.close()
  })
}

// ============================================================================
// Valid but Unsupported Configurations
// ============================================================================

const validButUnsupportedConfigs = [
  {
    comment: 'Unrecognized codec',
    config: {
      codec: 'bogus',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
  {
    comment: 'Sample rate is too small',
    config: { codec: 'opus', sampleRate: 1, numberOfChannels: 2 },
  },
  {
    comment: 'Sample rate is too large',
    config: { codec: 'opus', sampleRate: 10000000, numberOfChannels: 2 },
  },
  {
    comment: 'Way too many channels',
    config: { codec: 'opus', sampleRate: 8000, numberOfChannels: 1024, bitrate: 128000 },
  },
  {
    comment: 'Video codec',
    config: {
      codec: 'vp8',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
  {
    comment: 'Ambiguous codec',
    config: {
      codec: 'vp9',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
  {
    comment: 'Codec with MIME type',
    config: {
      codec: 'audio/webm; codecs="opus"',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
  {
    comment: 'Possible future opus codec string',
    config: {
      codec: 'opus.123',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
  {
    comment: 'Possible future aac codec string',
    config: {
      codec: 'mp4a.FF.9',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
  {
    comment: 'codec with spaces',
    config: {
      codec: '  opus  ',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
]

// Test isConfigSupported() returns supported: false
for (const entry of validButUnsupportedConfigs) {
  test(`AudioEncoder.isConfigSupported() returns false for: ${entry.comment}`, async (t) => {
    const support = await AudioEncoder.isConfigSupported(entry.config)
    t.false(support.supported, `isConfigSupported should return false for: ${entry.comment}`)
    t.is(support.config.codec, entry.config.codec)
    t.is(support.config.sampleRate, entry.config.sampleRate)
    t.is(support.config.numberOfChannels, entry.config.numberOfChannels)
  })
}

// Test configure() triggers error callback
for (const entry of validButUnsupportedConfigs) {
  test(`AudioEncoder.configure() triggers error for: ${entry.comment}`, async (t) => {
    const errors: Error[] = []

    const encoder = new AudioEncoder({
      output: () => t.fail('unexpected output'),
      error: (e) => {
        errors.push(e)
        t.is(encoder.state, 'closed', 'closed before the error callback')
      },
    })

    encoder.configure(entry.config)

    await t.throwsAsync(
      encoder.flush().finally(() => t.is(errors.length, 1, 'the error callback runs before flush() rejects')),
      { instanceOf: DOMException, name: 'NotSupportedError' },
    )
    t.true(errors[0] instanceof DOMException)
    t.is(errors[0].name, 'NotSupportedError')
    t.is(errors.length, 1)
    t.is(encoder.state, 'closed')
  })
}

// ============================================================================
// Valid Configurations
// ============================================================================

const validConfigs = [
  {
    comment: 'Opus basic',
    config: {
      codec: 'opus',
      sampleRate: 48000,
      numberOfChannels: 2,
      bitrate: 256000,
    },
  },
  {
    comment: 'Opus mono',
    config: {
      codec: 'opus',
      sampleRate: 48000,
      numberOfChannels: 1,
      bitrate: 128000,
    },
  },
  {
    comment: 'AAC basic',
    config: {
      codec: 'mp4a.40.2',
      sampleRate: 44100,
      numberOfChannels: 2,
      bitrate: 192000,
    },
  },
  {
    comment: 'MP3',
    config: {
      codec: 'mp3',
      sampleRate: 44100,
      numberOfChannels: 2,
      bitrate: 192000,
    },
  },
  {
    comment: 'FLAC',
    config: {
      codec: 'flac',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
]

for (const entry of validConfigs) {
  test(`AudioEncoder.isConfigSupported() supports: ${entry.comment}`, async (t) => {
    const config = entry.config
    const support = await AudioEncoder.isConfigSupported(config)
    t.true(support.supported)

    const newConfig = support.config
    t.is(newConfig.codec, config.codec, 'codec')
    t.is(newConfig.sampleRate, config.sampleRate, 'sampleRate')
    t.is(newConfig.numberOfChannels, config.numberOfChannels, 'numberOfChannels')
    if (config.bitrate) {
      t.is(newConfig.bitrate, config.bitrate, 'bitrate')
    }
  })
}

const validOpusConfigs = [
  { sampleRate: 8000, numberOfChannels: 1 },
  { sampleRate: 48000, numberOfChannels: 2 },
  { sampleRate: 48000, numberOfChannels: 2, bitrate: 128000, bitrateMode: 'constant', bogus: 123 },
  { sampleRate: 48000, numberOfChannels: 2, bitrate: 128000, bitrateMode: 'variable', bogus: 123 },
  {
    sampleRate: 48000,
    numberOfChannels: 2,
    opus: {
      complexity: 5,
      signal: 'music',
      application: 'audio',
      frameDuration: 20000,
      packetlossperc: 10,
      useinbandfec: true,
    },
  },
  {
    sampleRate: 48000,
    numberOfChannels: 2,
    opus: {
      format: 'opus',
      signal: 'voice',
      application: 'lowdelay',
      complexity: 10,
      frameDuration: 60000,
      packetlossperc: 20, // Irrelevant without useinbandfec, but still valid.
      usedtx: true,
      bogus: 456,
    },
  },
  { sampleRate: 48000, numberOfChannels: 2, opus: {} }, // Use default values.
  { sampleRate: 48000, numberOfChannels: 2, opus: { frameDuration: 7500 } }, // A multiple of a valid Opus duration
  { sampleRate: 48000, numberOfChannels: 2, opus: { frameDuration: 120000 } },
].map((config) => ({ codec: 'opus', ...config })) as Array<AudioEncoderConfig & { bogus?: number }>

for (const config of validOpusConfigs) {
  test(`AudioEncoder.isConfigSupported() supports: ${JSON.stringify(config)}`, async (t) => {
    const support = await AudioEncoder.isConfigSupported(config)
    t.true(support.supported)

    const echo = support.config
    t.is(echo.codec, config.codec)
    t.is(echo.sampleRate, config.sampleRate)
    t.is(echo.numberOfChannels, config.numberOfChannels)
    if (config.bitrate) t.is(echo.bitrate, config.bitrate)
    if (config.bitrateMode) t.is(echo.bitrateMode, config.bitrateMode)

    if (config.opus) {
      const opus = echo.opus!
      t.is(opus.format, config.opus.format ?? 'opus')
      t.is(opus.frameDuration, config.opus.frameDuration ?? 20000)
      t.is(opus.packetlossperc, config.opus.packetlossperc ?? 0)
      t.is(opus.useinbandfec, config.opus.useinbandfec ?? false)
      t.is(opus.usedtx, config.opus.usedtx ?? false)
      t.is(opus.signal, config.opus.signal ?? 'auto')
      t.is(opus.application, config.opus.application ?? 'audio')
      t.false(Object.hasOwn(opus, 'bogus'))
      // The default is 5 for mobile/ARM platforms, and 9 otherwise.
      t.true(config.opus.complexity ? opus.complexity === config.opus.complexity : [5, 9].includes(opus.complexity!))
    } else {
      t.false(Object.hasOwn(echo, 'opus'))
    }
    t.false(Object.hasOwn(echo, 'bogus'))
  })
}

// ============================================================================
// Construction Tests
// ============================================================================

test('AudioEncoder: constructor requires init dictionary', async (t) => {
  // Missing required fields
  t.throws(
    () => {
      // @ts-expect-error - Testing missing init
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
// Opus-Specific Configuration Tests
// ============================================================================

const opusEncoderConfigs = [
  {
    comment: 'Empty Opus config',
    opus: {},
  },
  {
    comment: 'Opus with frameDuration',
    opus: { frameDuration: 2500 },
  },
  {
    comment: 'Opus with complexity',
    opus: { complexity: 10 },
  },
  {
    comment: 'Opus with useinbandfec',
    opus: {
      packetlossperc: 15,
      useinbandfec: true,
    },
  },
  {
    comment: 'Opus with usedtx',
    opus: { usedtx: true },
  },
  {
    comment: 'Opus mixed parameters',
    opus: {
      frameDuration: 40000,
      complexity: 0,
      packetlossperc: 10,
      useinbandfec: true,
      usedtx: true,
    },
  },
]

for (const entry of opusEncoderConfigs) {
  test(`AudioEncoder.isConfigSupported() with Opus parameters: ${entry.comment}`, async (t) => {
    const config = {
      codec: 'opus',
      sampleRate: 48000,
      numberOfChannels: 2,
      bitrate: 256000,
      opus: entry.opus,
    }

    const support = await AudioEncoder.isConfigSupported(config)
    t.true(support.supported)
  })
}

// ============================================================================
// State Transition Tests
// ============================================================================

test('AudioEncoder: configure then reset then configure', async (t) => {
  const support = await AudioEncoder.isConfigSupported({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
  })

  t.true(support.supported)

  const encoder = new AudioEncoder({
    output: () => {},
    error: () => {},
  })

  encoder.configure({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
  })
  t.is(encoder.state, 'configured')

  encoder.reset()
  t.is(encoder.state, 'unconfigured')

  encoder.configure({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
  })
  t.is(encoder.state, 'configured')

  encoder.close()
})

test('AudioEncoder: reconfigure with different settings', async (t) => {
  const support = await AudioEncoder.isConfigSupported({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
  })

  t.true(support.supported)

  const encoder = new AudioEncoder({
    output: () => {},
    error: () => {},
  })

  encoder.configure({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
    bitrate: 128000,
  })
  t.is(encoder.state, 'configured')

  encoder.configure({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
    bitrate: 256000,
  })
  t.is(encoder.state, 'configured')

  encoder.close()
})
