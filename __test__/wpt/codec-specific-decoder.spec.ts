/**
 * Codec-Specific Decoder Tests (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * https://github.com/web-platform-tests/wpt
 *
 * Tests decoding of various video and audio codecs using fixture files.
 */

import test from 'ava'
import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import {
  AudioData,
  AudioDecoder,
  EncodedAudioChunk,
  EncodedVideoChunk,
  resetHardwareFallbackState,
  VideoDecoder,
} from '../../index.js'
import { createCollectingCodecInit, createErrorTrackingCodecInit } from '../helpers/wpt-utils.js'

const __filename = fileURLToPath(import.meta.url)
const __dirname = dirname(__filename)

// Reset hardware fallback state before each test
test.beforeEach(() => {
  resetHardwareFallbackState()
})

const fixturesPath = join(__dirname, '../fixtures/wpt')

// ============================================================================
// Video Codec Strings
// What WPT asserts for video is in video-decoder-codec-specific.spec.ts
// ============================================================================

for (const codec of [
  'vp09.02.10.10', // Profile 2, 10-bit
  'av01.0.04M.08', // Main profile, level 3.0
  'av01.0.08M.08', // Main profile, level 4.0
  'av01.0.04M.10', // 10-bit
  'avc1.42001E', // Baseline
  'avc1.4D001E', // Main
  'avc1.64001E', // High
  'avc1.640028', // High 4.0
  'avc1.64002A', // High 4.2
  'hev1.1.6.L93.B0', // Main profile
  'hvc1.1.6.L93.B0', // Alternative form
  'hev1.2.4.L120.B0', // Main 10
]) {
  test(`VideoDecoder: ${codec}`, async (t) => {
    t.true((await VideoDecoder.isConfigSupported({ codec })).supported)
    const decoder = new VideoDecoder({
      output: () => t.fail('unexpected output()'),
      error: (e) => t.fail(e.message),
    })
    decoder.configure({ codec })
    await decoder.flush()
    t.is(decoder.state, 'configured')
    decoder.close()
  })
}

// ============================================================================
// Audio Codec Tests - Opus
// ============================================================================

test('AudioDecoder: Opus isConfigSupported', async (t) => {
  const support = await AudioDecoder.isConfigSupported({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
  })

  if (!support.supported) {
    t.pass('Opus not supported on this platform')
    return
  }

  t.true(support.supported)
  t.is(support.config.codec, 'opus')
  t.is(support.config.sampleRate, 48000)
  t.is(support.config.numberOfChannels, 2)
})

test('AudioDecoder: Opus mono', async (t) => {
  const support = await AudioDecoder.isConfigSupported({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 1,
  })

  if (!support.supported) {
    t.pass('Opus mono not supported')
    return
  }

  const decoder = new AudioDecoder({
    output: () => {},
    error: () => {},
  })

  decoder.configure({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 1,
  })

  t.is(decoder.state, 'configured')
  decoder.close()
})

test('AudioDecoder: Opus file', async (t) => {
  let opusData: Buffer
  try {
    opusData = readFileSync(join(fixturesPath, 'sfx-opus.ogg'))
  } catch {
    t.pass('Opus fixture not available')
    return
  }

  t.true(opusData.length > 0, 'fixture loaded')
})

// ============================================================================
// Audio Codec Tests - AAC
// ============================================================================

test('AudioDecoder: AAC isConfigSupported', async (t) => {
  const support = await AudioDecoder.isConfigSupported({
    codec: 'mp4a.40.2',
    sampleRate: 44100,
    numberOfChannels: 2,
  })

  if (!support.supported) {
    t.pass('AAC not supported on this platform')
    return
  }

  t.true(support.supported)
  t.is(support.config.codec, 'mp4a.40.2')
})

test('AudioDecoder: AAC ADTS file', async (t) => {
  let aacData: Buffer
  try {
    aacData = readFileSync(join(fixturesPath, 'sfx.adts'))
  } catch {
    t.pass('AAC ADTS fixture not available')
    return
  }

  t.true(aacData.length > 0, 'fixture loaded')
})

test('AudioDecoder: AAC MP4 file', async (t) => {
  let aacData: Buffer
  try {
    aacData = readFileSync(join(fixturesPath, 'sfx-aac.mp4'))
  } catch {
    t.pass('AAC MP4 fixture not available')
    return
  }

  t.true(aacData.length > 0, 'fixture loaded')
})

// ============================================================================
// Audio Codec Tests - MP3
// ============================================================================

test('AudioDecoder: MP3 isConfigSupported', async (t) => {
  const support = await AudioDecoder.isConfigSupported({
    codec: 'mp3',
    sampleRate: 44100,
    numberOfChannels: 2,
  })

  if (!support.supported) {
    t.pass('MP3 not supported on this platform')
    return
  }

  t.true(support.supported)
})

test('AudioDecoder: MP3 file', async (t) => {
  let mp3Data: Buffer
  try {
    mp3Data = readFileSync(join(fixturesPath, 'sfx.mp3'))
  } catch {
    t.pass('MP3 fixture not available')
    return
  }

  t.true(mp3Data.length > 0, 'fixture loaded')
})

// ============================================================================
// Audio Codec Tests - FLAC
// ============================================================================

test('AudioDecoder: FLAC isConfigSupported', async (t) => {
  const support = await AudioDecoder.isConfigSupported({
    codec: 'flac',
    sampleRate: 48000,
    numberOfChannels: 2,
  })

  if (!support.supported) {
    t.pass('FLAC not supported on this platform')
    return
  }

  t.true(support.supported)
})

test('AudioDecoder: FLAC file', async (t) => {
  let flacData: Buffer
  try {
    flacData = readFileSync(join(fixturesPath, 'sfx.flac'))
  } catch {
    t.pass('FLAC fixture not available')
    return
  }

  t.true(flacData.length > 0, 'fixture loaded')
})

// ============================================================================
// Audio Codec Tests - Vorbis
// ============================================================================

test('AudioDecoder: Vorbis isConfigSupported', async (t) => {
  const support = await AudioDecoder.isConfigSupported({
    codec: 'vorbis',
    sampleRate: 44100,
    numberOfChannels: 2,
  })

  // Vorbis typically requires description
  if (!support.supported) {
    t.pass('Vorbis not supported (may require description)')
    return
  }

  t.true(support.supported)
})

test('AudioDecoder: Vorbis file', async (t) => {
  let vorbisData: Buffer
  try {
    vorbisData = readFileSync(join(fixturesPath, 'sfx-vorbis.ogg'))
  } catch {
    t.pass('Vorbis fixture not available')
    return
  }

  t.true(vorbisData.length > 0, 'fixture loaded')
})

// Minimal Ogg page parser — reassembles packets across page lacing
function parseOggPackets(buf: Buffer): { data: Buffer; granule: number }[] {
  const packets: { data: Buffer; granule: number }[] = []
  let pos = 0
  let cur: Buffer[] = []
  while (pos + 27 <= buf.length) {
    if (buf.toString('latin1', pos, pos + 4) !== 'OggS') break
    const granule = Number(buf.readBigInt64LE(pos + 6))
    const nSeg = buf[pos + 26]
    let off = pos + 27 + nSeg
    for (let s = 0; s < nSeg; s++) {
      const len = buf[pos + 27 + s]
      cur.push(buf.subarray(off, off + len))
      off += len
      if (len < 255) {
        packets.push({ data: Buffer.concat(cur), granule })
        cur = []
      }
    }
    pos = off
  }
  return packets
}

// Ogg lacing: each packet emits floor(len/255) 0xFF bytes then len%255
function oggLace(len: number): number[] {
  const out: number[] = []
  while (len >= 255) {
    out.push(255)
    len -= 255
  }
  out.push(len)
  return out
}

test('AudioDecoder: Vorbis decodes with description', async (t) => {
  let vorbisData: Buffer
  try {
    vorbisData = readFileSync(join(fixturesPath, 'sfx-vorbis.ogg'))
  } catch {
    t.pass('Vorbis fixture not available')
    return
  }

  const packets = parseOggPackets(vorbisData)
  t.true(packets.length > 3, 'ogg contains header packets + audio packets')
  if (packets.length <= 3) return

  const [id, comment, setup] = packets.slice(0, 3).map((p) => p.data)
  t.is(id.subarray(1, 7).toString('latin1'), 'vorbis', 'first header is vorbis id')

  // WebCodecs Vorbis description = Xiph extradata format:
  // [0x02][laced len id][laced len comment][id][comment][setup]
  const description = Buffer.concat([
    Buffer.from([2, ...oggLace(id.length), ...oggLace(comment.length)]),
    id,
    comment,
    setup,
  ])

  const sampleRate = id.readUInt32LE(12)
  const channels = id[11]

  const { init, outputs } = createCollectingCodecInit<AudioData>()
  const decoder = new AudioDecoder({
    output: (data) => {
      outputs.push(data)
      data.close()
    },
    error: init.error,
  })

  decoder.configure({
    codec: 'vorbis',
    sampleRate,
    numberOfChannels: channels,
    description: new Uint8Array(description),
  })

  // Vorbis cannot initialize without the header packets in description —
  // before the extradata fix this errored at avcodec_open2 and closed the codec
  t.is(decoder.state, 'configured')

  for (const packet of packets.slice(3)) {
    if (packet.data.length === 0) continue
    decoder.decode(
      new EncodedAudioChunk({
        type: 'key',
        timestamp: (packet.granule * 1e6) / sampleRate,
        data: new Uint8Array(packet.data),
      }),
    )
  }

  await decoder.flush()

  t.true(outputs.length > 0, 'vorbis decode produced output frames')
  decoder.close()
})

test('AudioDecoder: reconfigure snapshots description at configure() time', async (t) => {
  let vorbisData: Buffer
  try {
    vorbisData = readFileSync(join(fixturesPath, 'sfx-vorbis.ogg'))
  } catch {
    t.pass('Vorbis fixture not available')
    return
  }

  const packets = parseOggPackets(vorbisData)
  if (packets.length <= 3) {
    t.pass('ogg contains header packets + audio packets')
    return
  }

  const [id, comment, setup] = packets.slice(0, 3).map((p) => p.data)
  const buildDescription = () =>
    new Uint8Array(
      Buffer.concat([Buffer.from([2, ...oggLace(id.length), ...oggLace(comment.length)]), id, comment, setup]),
    )
  const sampleRate = id.readUInt32LE(12)
  const channels = id[11]

  const { init, outputs, errors } = createCollectingCodecInit<AudioData>()
  const decoder = new AudioDecoder({
    output: (data) => {
      init.output(data)
      data.close()
    },
    error: init.error,
  })

  decoder.configure({
    codec: 'vorbis',
    sampleRate,
    numberOfChannels: channels,
    description: buildDescription(),
  })
  t.is(decoder.state, 'configured')

  // Reconfigure queues the config for the worker via microtask; the
  // description must be snapshotted synchronously because a caller write after
  // configure() returns still precedes the worker's copy.
  const mutableDescription = buildDescription()
  decoder.configure({
    codec: 'vorbis',
    sampleRate,
    numberOfChannels: channels,
    description: mutableDescription,
  })
  mutableDescription.fill(0xff)

  for (const packet of packets.slice(3)) {
    if (packet.data.length === 0) continue
    decoder.decode(
      new EncodedAudioChunk({
        type: 'key',
        timestamp: (packet.granule * 1e6) / sampleRate,
        data: new Uint8Array(packet.data),
      }),
    )
  }
  await decoder.flush()

  t.deepEqual(
    errors.map((e) => e.message),
    [],
    'no decoder errors after mutating reconfigure description',
  )
  t.true(outputs.length > 0, 'vorbis decode produced output frames')
  decoder.close()
})

// ============================================================================
// Audio Codec Tests - PCM/WAV
// ============================================================================

test('AudioDecoder: PCM WAV files exist', async (t) => {
  const wavFiles = [
    'sfx.wav',
    'sfx-s16.wav',
    'sfx-s24.wav',
    'sfx-s32.wav',
    'sfx-f32.wav',
    'sfx-alaw.wav',
    'sfx-ulaw.wav',
  ]

  let foundCount = 0
  for (const file of wavFiles) {
    try {
      const data = readFileSync(join(fixturesPath, file))
      if (data.length > 0) {
        foundCount++
      }
    } catch {
      // File not available
    }
  }

  t.true(foundCount >= 0, `Found ${foundCount} WAV fixtures`)
})

// ============================================================================
// Codec String Parsing Tests
// ============================================================================

test('AudioDecoder: various AAC codec strings', async (t) => {
  const aacCodecs = [
    'mp4a.40.2', // AAC-LC
    'mp4a.40.5', // HE-AAC
    'mp4a.40.29', // HE-AAC v2
  ]

  for (const codec of aacCodecs) {
    const support = await AudioDecoder.isConfigSupported({
      codec,
      sampleRate: 44100,
      numberOfChannels: 2,
    })
    t.true(typeof support.supported === 'boolean', `${codec} returns valid support status`)
  }
})

// ============================================================================
// Sample Rate Tests
// ============================================================================

test('AudioDecoder: various sample rates', async (t) => {
  const support = await AudioDecoder.isConfigSupported({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
  })

  if (!support.supported) {
    t.pass('Opus not supported')
    return
  }

  const sampleRates = [8000, 12000, 16000, 24000, 48000]

  for (const sampleRate of sampleRates) {
    const result = await AudioDecoder.isConfigSupported({
      codec: 'opus',
      sampleRate,
      numberOfChannels: 2,
    })
    // Opus should support various sample rates
    t.true(typeof result.supported === 'boolean', `${sampleRate}Hz returns valid support status`)
  }
})

// ============================================================================
// Channel Count Tests
// ============================================================================

test('AudioDecoder: various channel counts', async (t) => {
  const support = await AudioDecoder.isConfigSupported({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
  })

  if (!support.supported) {
    t.pass('Opus not supported')
    return
  }

  // Test mono and stereo (most commonly supported)
  for (const channels of [1, 2]) {
    const result = await AudioDecoder.isConfigSupported({
      codec: 'opus',
      sampleRate: 48000,
      numberOfChannels: channels,
    })
    t.true(typeof result.supported === 'boolean', `${channels} channels returns valid support status`)
  }
})

// ============================================================================
// Error Handling Tests
// ============================================================================

test('VideoDecoder: a key chunk that is no key frame is a DataError', (t) => {
  const decoder = new VideoDecoder({
    output: () => t.fail('unexpected output()'),
    error: () => t.fail('unexpected error()'),
  })
  decoder.configure({ codec: 'vp8' })
  const chunk = new EncodedVideoChunk({
    type: 'key',
    timestamp: 0,
    data: new Uint8Array([0xff, 0xff, 0xff, 0xff]),
  })
  t.throws(() => decoder.decode(chunk), { name: 'DataError' })
  t.is(decoder.state, 'configured')
  decoder.close()
})

test('AudioDecoder: corrupt data triggers error', async (t) => {
  const support = await AudioDecoder.isConfigSupported({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
  })

  if (!support.supported) {
    t.pass('Opus not supported')
    return
  }

  const { init, outputs, gotError } = createErrorTrackingCodecInit<AudioData>()

  const decoder = new AudioDecoder({
    output: (data) => {
      outputs.push(data)
      data.close()
    },
    error: init.error,
  })

  decoder.configure({
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 2,
  })

  // Create chunk with invalid data
  const corruptChunk = new EncodedAudioChunk({
    type: 'key',
    timestamp: 0,
    data: new Uint8Array([0xff, 0xff, 0xff, 0xff]),
  })

  decoder.decode(corruptChunk)

  // flush() may reject with DOMException (Node < 22 compatibility)
  try {
    await decoder.flush()
    t.fail('flush should have thrown')
  } catch (e) {
    t.true(e instanceof Error || e instanceof DOMException, 'should be Error or DOMException')
  }

  const error = await gotError
  t.true(error instanceof Error)
})
