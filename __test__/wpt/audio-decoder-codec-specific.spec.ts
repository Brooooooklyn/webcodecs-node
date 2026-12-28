/**
 * AudioDecoder Codec-Specific Tests (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * https://github.com/web-platform-tests/wpt/blob/master/webcodecs/audioDecoder-codec-specific.https.any.js
 * https://github.com/web-platform-tests/wpt/blob/master/webcodecs/audioDecoder-codec-specific-setup.js
 */

import test from 'ava'
import { readFileSync } from 'node:fs'

import { AudioDecoder, EncodedAudioChunk, type AudioDecoderConfig } from '../../index.js'
import { testClosedCodec, waitFor } from '../helpers/wpt-utils.js'

/** Offset and size in the file */
type Range = [offset: number, size: number]

interface CodecData {
  src: string
  codec: string
  /** Parts of the description: literal bytes and ranges of the file */
  description?: Array<number | Range>
  chunks: Range[]
  /** Duration of a chunk in microseconds, and of the first if it differs */
  duration: number
  firstDuration?: number
  /** What a decoder drops from the start of the stream, in microseconds */
  discardPadding?: number
  /** Chunks that go in before the first output */
  packetDelay?: number
}

const consecutive = (offset: number, sizes: number[]): Range[] =>
  sizes.map((size) => {
    const range: Range = [offset, size]
    offset += size
    return range
  })

const PCM_PACKET_LENGTH = 1200

function pcm(codec: string, dataOffset: number, bytesPerSample = 1): CodecData {
  const src = `sfx-${codec}.wav`
  const size = readFileSync(new URL(`../fixtures/wpt/${src}`, import.meta.url)).length - dataOffset
  const sizes = Array.from({ length: Math.ceil(size / PCM_PACKET_LENGTH) }, (_, i) =>
    Math.min(PCM_PACKET_LENGTH, size - i * PCM_PACKET_LENGTH),
  )
  return {
    src,
    codec,
    chunks: consecutive(dataOffset, sizes),
    duration: (1_000_000 * PCM_PACKET_LENGTH) / 48000 / bytesPerSample,
  }
}

// The first packet only primes a Vorbis decoder. Output starts at the center of
// its window, so half of its 256-sample block is never output.
const VORBIS_FIRST_CHUNK_DURATION = Math.round((1_000_000 * 128) / 48000)

const CODECS: Record<string, CodecData> = {
  adts_aac: {
    src: 'sfx.adts',
    codec: 'mp4a.40.2',
    chunks: consecutive(0, [248, 280, 258, 125, 230, 148, 224, 166, 216, 183]),
    duration: 24000,
  },
  mp3: {
    src: 'sfx.mp3',
    codec: 'mp3',
    chunks: consecutive(
      333,
      Array.from({ length: 10 }, () => 288),
    ),
    duration: 24000,
  },
  mp4_aac: {
    src: 'sfx-aac.mp4',
    codec: 'mp4a.40.2',
    description: [[2552, 5]],
    chunks: consecutive(44, [241, 273, 251, 118, 223, 141, 217, 159, 209, 176]),
    duration: 21333,
  },
  opus: {
    src: 'sfx-opus.ogg',
    codec: 'opus',
    description: [[28, 19]],
    chunks: consecutive(185, [450, 268, 285, 296, 287, 308, 289, 286, 296, 294]),
    duration: 20000,
    discardPadding: 6500,
  },
  flac: {
    src: 'sfx.flac',
    codec: 'flac',
    description: [[0, 8287]],
    chunks: consecutive(8288, [2276, 2038, 521]),
    duration: 20000,
  },
  vorbis: {
    src: 'sfx-vorbis.ogg',
    codec: 'vorbis',
    // Xiph extradata: https://w3c.github.io/webcodecs/vorbis_codec_registration.html
    description: [2, 30, 62, [28, 30], [101, 62], [163, 3771]],
    chunks: consecutive(3968, [44, 21, 57, 37, 37, 107, 172]),
    duration: 21333,
    firstDuration: VORBIS_FIRST_CHUNK_DURATION,
    discardPadding: VORBIS_FIRST_CHUNK_DURATION,
    packetDelay: 1,
  },
  pcm_ulaw: pcm('ulaw', 0x5c),
  pcm_alaw: pcm('alaw', 0x5c),
  pcm_u8: pcm('pcm-u8', 0x4e),
  pcm_s16: pcm('pcm-s16', 0x4e, 2),
  pcm_s24: pcm('pcm-s24', 0x66, 3),
  pcm_s32: pcm('pcm-s32', 0x66, 4),
  pcm_f32: pcm('pcm-f32', 0x72, 4),
}

for (const [variant, codecData] of Object.entries(CODECS)) {
  const { packetDelay = 0, discardPadding = 0 } = codecData
  const file = readFileSync(new URL(`../fixtures/wpt/${codecData.src}`, import.meta.url))
  const bytes = ([offset, size]: Range) => new Uint8Array(file.subarray(offset, offset + size))

  const CONFIG: AudioDecoderConfig = { codec: codecData.codec, sampleRate: 48000, numberOfChannels: 1 }
  if (codecData.description) {
    CONFIG.description = new Uint8Array(
      Buffer.concat(codecData.description.map((part) => (Array.isArray(part) ? bytes(part) : Uint8Array.of(part)))),
    )
  }
  const DATA = codecData.chunks.map(bytes)
  const firstDuration = codecData.firstDuration ?? codecData.duration
  const CHUNKS = DATA.map((data, i) => {
    const timestamp = i === 0 ? 0 : firstDuration + (i - 1) * codecData.duration
    const duration = i === 0 ? firstDuration : codecData.duration
    return new EncodedAudioChunk({ type: 'key', timestamp, duration, data })
  })

  /** A decoder that logs its outputs; `flush()` fails for a decoder error */
  const createDecoder = (onOutput?: (count: number) => void) => {
    const timestamps: number[] = []
    const decoder = new AudioDecoder({
      output: (data) => {
        timestamps.push(data.timestamp)
        data.close()
        onOutput?.(timestamps.length)
      },
      error: () => {},
    })
    return { decoder, timestamps }
  }

  test(`${variant}: isConfigSupported() returns a parsed configuration`, async (t) => {
    const support = await AudioDecoder.isConfigSupported({
      ...CONFIG,
      futureConfigFeature: 'foo',
    } as AudioDecoderConfig)
    t.true(support.supported)
    const { description, ...rest } = support.config as AudioDecoderConfig
    t.deepEqual(rest, { codec: CONFIG.codec, sampleRate: 48000, numberOfChannels: 1 })
    if (CONFIG.description) {
      t.not(description, CONFIG.description)
      t.deepEqual(new Uint8Array(description as ArrayBuffer), CONFIG.description as Uint8Array)
    } else {
      t.false(Object.hasOwn(support.config, 'description'))
    }
  })

  test(`${variant}: configure()`, (t) => {
    const { decoder } = createDecoder()
    decoder.configure(CONFIG)
    t.is(decoder.state, 'configured')
    decoder.close()
  })

  test(`${variant}: closed AudioDecoder operations`, async (t) => {
    await testClosedCodec(t, createDecoder().decoder, CONFIG, CHUNKS[0])
  })

  test(`${variant}: decoding`, async (t) => {
    const { decoder, timestamps } = createDecoder()
    decoder.configure(CONFIG)
    for (const chunk of CHUNKS) decoder.decode(chunk)
    await decoder.flush()
    t.is(timestamps.length, CHUNKS.length - packetDelay)
    decoder.close()
  })

  for (const [first, expected] of [
    [-42, -42 + discardPadding],
    [42, 42],
  ]) {
    test(`${variant}: decoding from timestamp ${first}`, async (t) => {
      const { decoder, timestamps } = createDecoder()
      decoder.configure(CONFIG)
      decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: first, data: DATA[0] }))
      decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: first + firstDuration, data: DATA[1] }))
      await decoder.flush()
      t.is(timestamps[0], expected)
      t.is(timestamps.length, 2 - packetDelay)
      decoder.close()
    })
  }

  test(`${variant}: decoding after flush`, async (t) => {
    const { decoder, timestamps } = createDecoder()
    decoder.configure(CONFIG)
    decoder.decode(CHUNKS[0])
    decoder.decode(CHUNKS[1])
    await decoder.flush()
    t.is(timestamps.length, 2 - packetDelay)

    // A codec with a packet delay has to be primed again
    if (packetDelay > 0) decoder.decode(CHUNKS[0])
    decoder.decode(CHUNKS[2])
    await decoder.flush()
    t.is(timestamps.length, 3 - packetDelay)
    decoder.close()
  })

  test(`${variant}: reset during flush`, async (t) => {
    let outputs = 0
    const { decoder } = createDecoder((count) => {
      outputs = count
      decoder.reset()
    })
    decoder.configure(CONFIG)
    for (const chunk of CHUNKS.slice(0, 3)) decoder.decode(chunk)
    await t.throwsAsync(decoder.flush(), { instanceOf: DOMException, name: 'AbortError' })
    await waitFor(() => outputs > 0, 'the first output')
    t.is(outputs, 1)
    decoder.close()
  })

  test(`${variant}: decodeQueueSize`, async (t) => {
    const { decoder } = createDecoder()
    t.is(decoder.decodeQueueSize, 0)
    decoder.configure(CONFIG)
    t.is(decoder.decodeQueueSize, 0)
    let lastDequeueSize = Infinity
    decoder.ondequeue = () => {
      lastDequeueSize = decoder.decodeQueueSize
    }

    for (const chunk of CHUNKS) decoder.decode(chunk)
    t.true(decoder.decodeQueueSize <= CHUNKS.length)
    await decoder.flush()
    t.is(decoder.decodeQueueSize, 0)
    // The event for the last dequeue can run after flush() resolves
    await waitFor(() => lastDequeueSize === 0, 'a dequeue event that sees the empty queue')

    for (const chunk of CHUNKS) decoder.decode(chunk)
    decoder.reset()
    t.is(decoder.decodeQueueSize, 0)
    decoder.close()
  })
}

// RFC 7845 section 5.1: Opus is decoded at 48 kHz whatever the configured rate
test('opus: decoding with a sample rate other than 48 kHz', async (t) => {
  const rates: number[] = []
  const decoder = new AudioDecoder({
    output: (data) => {
      rates.push(data.sampleRate)
      data.close()
    },
    error: (error) => t.fail(error.message),
  })
  const file = readFileSync(new URL('../fixtures/wpt/sfx-opus.ogg', import.meta.url))
  decoder.configure({
    codec: 'opus',
    sampleRate: 44100,
    numberOfChannels: 1,
    description: new Uint8Array(file.subarray(28, 47)),
  })
  decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: 0, data: new Uint8Array(file.subarray(185, 635)) }))
  await decoder.flush()
  t.deepEqual(rates, [48000])
  decoder.close()
})

// Not in WPT, which only counts the outputs
test('every encoding of the same sound decodes to the same samples', async (t) => {
  const decode = async (variant: string) => {
    const { src, codec, chunks } = CODECS[variant]
    const file = readFileSync(new URL(`../fixtures/wpt/${src}`, import.meta.url))
    const parts: Float32Array[] = []
    const decoder = new AudioDecoder({
      output: (data) => {
        const samples = new Float32Array(data.numberOfFrames)
        data.copyTo(samples, { planeIndex: 0, format: 'f32-planar' })
        parts.push(samples)
        data.close()
      },
      error: (error) => t.fail(error.message),
    })
    decoder.configure({ codec, sampleRate: 48000, numberOfChannels: 1 })
    for (const [i, [offset, size]] of chunks.entries()) {
      const data = new Uint8Array(file.subarray(offset, offset + size))
      decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: i, data }))
    }
    await decoder.flush()
    decoder.close()
    return Float32Array.from(parts.flatMap((part) => [...part]))
  }

  const reference = await decode('pcm_f32')
  t.true(reference.length > 10000)
  t.true(reference.some((sample) => Math.abs(sample) > 0.05))
  for (const [variant, tolerance] of [
    ['pcm_s32', 2 ** -23],
    ['pcm_s24', 2 ** -22],
    ['pcm_s16', 2 ** -14],
    ['pcm_u8', 2 ** -6],
    ['pcm_ulaw', 2 ** -5],
    ['pcm_alaw', 2 ** -5],
  ] as const) {
    const samples = await decode(variant)
    t.is(samples.length, reference.length, variant)
    const worst = samples.reduce((max, sample, i) => Math.max(max, Math.abs(sample - reference[i])), 0)
    t.true(worst <= tolerance, `${variant} is off by ${worst}`)
  }
})
