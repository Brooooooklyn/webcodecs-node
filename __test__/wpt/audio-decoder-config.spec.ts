/**
 * AudioDecoder Configuration Tests (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * https://github.com/web-platform-tests/wpt
 *
 * Tests invalid configurations, unsupported configurations, and valid configurations
 * for AudioDecoder.isConfigSupported() and AudioDecoder.configure().
 */

import test, { type ExecutionContext } from 'ava'

import { AudioDecoder, resetHardwareFallbackState, type AudioDecoderConfig } from '../../index.js'
import { endAfterEventLoopTurn, getDefaultCodecInit } from '../helpers/wpt-utils.js'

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
    comment: 'Valid configuration except detached description',
    config: {
      codec: 'opus',
      sampleRate: 8000,
      numberOfChannels: 1,
      description: detachedArrayBuffer,
    },
  },
]

// Test isConfigSupported() rejects invalid configs
for (const entry of invalidConfigs) {
  test(`AudioDecoder.isConfigSupported() rejects invalid config: ${entry.comment}`, async (t) => {
    await t.throwsAsync(
      AudioDecoder.isConfigSupported(entry.config as Parameters<typeof AudioDecoder.isConfigSupported>[0]),
      { instanceOf: TypeError },
      `isConfigSupported should throw TypeError for: ${entry.comment}`,
    )
  })
}

// Test configure() throws on invalid configs
for (const entry of invalidConfigs) {
  test(`AudioDecoder.configure() throws TypeError for invalid config: ${entry.comment}`, (t) => {
    const decoder = new AudioDecoder(getDefaultCodecInit(t))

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
    config: {
      codec: 'bogus',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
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
      codec: '  mp3  ',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
]

// Test isConfigSupported() returns supported: false
for (const entry of validButUnsupportedConfigs) {
  test(`AudioDecoder.isConfigSupported() returns false for: ${entry.comment}`, async (t) => {
    const support = await AudioDecoder.isConfigSupported(entry.config)
    t.false(support.supported, `isConfigSupported should return false for: ${entry.comment}`)
  })
}

/** configure() reports NotSupportedError to the callback before flush() rejects with it */
async function assertConfigureFails(t: ExecutionContext, config: AudioDecoderConfig) {
  const errors: Error[] = []
  const decoder = new AudioDecoder({
    output: () => t.fail('unexpected output'),
    error: (e) => {
      errors.push(e)
      t.is(decoder.state, 'closed', 'closed before the error callback')
    },
  })

  decoder.configure(config)
  await t.throwsAsync(
    decoder.flush().finally(() => t.is(errors.length, 1, 'the error callback runs before flush() rejects')),
    { instanceOf: DOMException, name: 'NotSupportedError' },
  )
  t.true(errors[0] instanceof DOMException)
  t.is(errors[0].name, 'NotSupportedError')
  t.is(errors.length, 1)
  t.is(decoder.state, 'closed')
}

for (const entry of validButUnsupportedConfigs) {
  test(`AudioDecoder.configure() triggers error for: ${entry.comment}`, async (t) => {
    await assertConfigureFails(t, entry.config)
  })
}

// ============================================================================
// Configurations that require description
// ============================================================================

const supportedButErrorOnConfiguration = [
  {
    comment: 'Opus with more than two channels without description',
    config: {
      codec: 'opus',
      sampleRate: 48000,
      numberOfChannels: 3,
    },
  },
  {
    comment: 'Opus with more than two channels and short description',
    config: {
      codec: 'opus',
      sampleRate: 48000,
      numberOfChannels: 3,
      description: new Uint8Array(9), // at least 10 bytes required
    },
  },
  {
    comment: 'vorbis requires a description',
    config: {
      codec: 'vorbis',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
  {
    comment: 'flac requires a description',
    config: {
      codec: 'flac',
      sampleRate: 48000,
      numberOfChannels: 2,
    },
  },
]

for (const entry of supportedButErrorOnConfiguration) {
  test(`AudioDecoder.configure() errors for: ${entry.comment}`, async (t) => {
    const support = await AudioDecoder.isConfigSupported(entry.config)
    t.true(support.supported, 'the description is not looked at')
    await assertConfigureFails(t, entry.config)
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
    },
  },
  {
    comment: 'Opus mono',
    config: {
      codec: 'opus',
      sampleRate: 48000,
      numberOfChannels: 1,
    },
  },
  {
    comment: 'AAC basic',
    config: {
      codec: 'mp4a.40.2',
      sampleRate: 44100,
      numberOfChannels: 2,
    },
  },
  {
    comment: 'MP3',
    config: {
      codec: 'mp3',
      sampleRate: 44100,
      numberOfChannels: 2,
    },
  },
]

for (const entry of validConfigs) {
  test(`AudioDecoder.isConfigSupported() supports: ${entry.comment}`, async (t) => {
    const config = entry.config
    const support = await AudioDecoder.isConfigSupported(config)

    t.true(support.supported)
    const newConfig = support.config
    t.is(newConfig.codec, config.codec, 'codec')
    t.is(newConfig.sampleRate, config.sampleRate, 'sampleRate')
    t.is(newConfig.numberOfChannels, config.numberOfChannels, 'numberOfChannels')
  })
}

// WPT: audio-decoder.crossOriginIsolated.https.any.js
for (const useView of [false, true]) {
  test(`AudioDecoder: description in a SharedArrayBuffer${useView ? ' view' : ''}`, async (t) => {
    // AudioSpecificConfig: AAC-LC, 48 kHz, mono
    const shared = new SharedArrayBuffer(2)
    new Uint8Array(shared).set([0x11, 0x88])
    const config = {
      codec: 'mp4a.40.2',
      sampleRate: 48000,
      numberOfChannels: 1,
      description: useView ? new Uint8Array(shared) : shared,
    } as AudioDecoderConfig
    t.true((await AudioDecoder.isConfigSupported(config)).supported)

    const decoder = new AudioDecoder(getDefaultCodecInit(t))
    decoder.configure(config)
    await decoder.flush()
    t.is(decoder.state, 'configured')
    decoder.close()
  })
}

// ============================================================================
// Construction Tests
// ============================================================================

test('AudioDecoder: constructor requires init dictionary', async (t) => {
  // Missing required fields
  t.throws(
    () => {
      // @ts-expect-error - Testing missing init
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
// State Transition Tests
// ============================================================================

test('AudioDecoder: configure then reset then configure', async (t) => {
  const config = { codec: 'opus', sampleRate: 48000, numberOfChannels: 2 }
  const decoder = new AudioDecoder(getDefaultCodecInit(t))

  decoder.configure(config)
  t.is(decoder.state, 'configured')

  decoder.reset()
  t.is(decoder.state, 'unconfigured')

  decoder.configure(config)
  t.is(decoder.state, 'configured')
  await decoder.flush()
  t.is(decoder.state, 'configured')

  decoder.close()
})

// WPT: "reset() aborts in-flight failing configure() and allows reconfiguration"
test('AudioDecoder: reset() drops the failure of an earlier configure()', async (t) => {
  const badVorbisConfig = {
    codec: 'vorbis',
    sampleRate: 48000,
    numberOfChannels: 2,
    description: new Uint8Array([1, 2, 3, 4]),
  }
  t.true((await AudioDecoder.isConfigSupported(badVorbisConfig)).supported)

  const decoder = new AudioDecoder(getDefaultCodecInit(t))
  decoder.configure(badVorbisConfig)
  decoder.reset()
  t.is(decoder.state, 'unconfigured')

  decoder.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 2 })
  await decoder.flush()
  t.is(decoder.state, 'configured')
  decoder.close()
})

// ============================================================================
// Unconfigured Decoder Tests
// ============================================================================

test('AudioDecoder: unconfigured decoder operations', async (t) => {
  const decoder = new AudioDecoder(getDefaultCodecInit(t))

  t.is(decoder.state, 'unconfigured')

  // Reset on unconfigured is no-op
  decoder.reset()
  t.is(decoder.state, 'unconfigured')

  // Flush should reject
  try {
    await decoder.flush()
    t.fail('flush should reject with InvalidStateError')
  } catch (error) {
    t.true(error instanceof DOMException, 'flush error should be DOMException')
    t.is((error as DOMException).name, 'InvalidStateError')
  }

  decoder.close()
})
