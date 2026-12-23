/**
 * AudioEncoder options: every member of a config changes the stream, or the
 * config is refused.
 */

import { execFileSync } from 'node:child_process'
import test, { type ExecutionContext } from 'ava'

import { AudioEncoder, AudioDecoder, type AudioDecoderConfig, type AudioEncoderConfig } from '../index.js'
import { chunkBytes, decodeAll, encodeAll, noise, signalToNoise, tones } from './helpers/audio-codec.js'
import { hasPatchedEncoders } from './helpers/ffmpeg-archive.js'

const OPUS = { codec: 'opus', sampleRate: 48000, numberOfChannels: 2, bitrate: 64000 }
const FLAC = { codec: 'flac', sampleRate: 48000, numberOfChannels: 2 }
const AAC = { codec: 'mp4a.40.2', sampleRate: 48000, numberOfChannels: 2, bitrate: 128000 }

/** Configuration number of an Opus packet (RFC 6716, table 2) */
const opusMode = (packet: Uint8Array) => {
  const config = packet[0] >> 3
  return config < 12 ? 'silk' : config < 16 ? 'hybrid' : 'celt'
}
const preSkip = (description: NonNullable<AudioDecoderConfig['description']>) => {
  const head = new Uint8Array(description as ArrayBuffer)
  return head[10] | (head[11] << 8)
}
const bytes = async (config: AudioEncoderConfig, signal = tones(config.sampleRate), frames = config.sampleRate) => {
  const { chunks } = await encodeAll(config, signal, { frames })
  return Buffer.concat(chunks.map(chunkBytes))
}

async function isRefused(t: ExecutionContext, config: AudioEncoderConfig) {
  t.false((await AudioEncoder.isConfigSupported(config)).supported, 'isConfigSupported')
  const errors: Error[] = []
  const encoder = new AudioEncoder({ output: () => t.fail(), error: (error) => errors.push(error) })
  encoder.configure(config)
  await t.throwsAsync(encoder.flush(), { instanceOf: DOMException, name: 'NotSupportedError' })
  t.deepEqual(
    errors.map((error) => error.name),
    ['NotSupportedError'],
  )
  t.is(encoder.state, 'closed')
}

// ============================================================================
// Opus
// ============================================================================

test('Opus: application chooses the coding mode', async (t) => {
  const speech = { codec: 'opus', sampleRate: 16000, numberOfChannels: 1, bitrate: 16000 }
  const modes: Record<string, Set<string>> = {}
  const skips: Record<string, number> = {}
  for (const application of ['voip', 'audio', 'lowdelay'] as const) {
    const { chunks, decoderConfig } = await encodeAll({ ...speech, opus: { application } }, tones(16000), {
      frames: 16000,
    })
    modes[application] = new Set(chunks.map((chunk) => opusMode(chunkBytes(chunk))))
    skips[application] = preSkip(decoderConfig.description!)
  }
  t.true(modes.voip.has('silk'), 'voip uses SILK for speech rates')
  t.deepEqual([...modes.lowdelay], ['celt'], 'lowdelay never does')
  // 2.5 ms of lookahead, against 6.5 ms
  t.is(skips.lowdelay, 120)
  t.is(skips.audio, 312)
})

test('Opus: frameDuration is the duration of every chunk', async (t) => {
  for (const frameDuration of [2500, 5000, 10000, 20000, 40000, 60000, 80000, 100000, 120000, 12500, 50000]) {
    const { chunks } = await encodeAll({ ...OPUS, opus: { frameDuration } }, tones(48000), { frames: 24000 })
    t.deepEqual(
      chunks.map((chunk) => [chunk.timestamp, chunk.duration]),
      chunks.map((_, i) => [i * frameDuration, frameDuration]),
      `${frameDuration}`,
    )
    t.true(chunks.length * frameDuration >= 500_000)
  }
})

test('Opus: complexity, packetlossperc and useinbandfec reach the encoder', async (t) => {
  const speech = { ...OPUS, numberOfChannels: 1, bitrate: 24000 }
  const encode = (opus: AudioEncoderConfig['opus']) => bytes({ ...speech, opus: { application: 'voip', ...opus } })
  const plain = await encode({})
  t.deepEqual(await encode({}), plain, 'encoding is deterministic')
  t.notDeepEqual(await encode({ complexity: 0 }), plain, 'complexity')
  const lossy = await encode({ packetlossperc: 25 })
  const fec = await encode({ packetlossperc: 25, useinbandfec: true })
  t.notDeepEqual(fec, lossy, 'useinbandfec')
  t.notDeepEqual(await encode({ packetlossperc: 1, useinbandfec: true }), fec, 'packetlossperc')
})

test('Opus: constant bitrate gives chunks of one size', async (t) => {
  const encode = (bitrateMode: 'constant' | 'variable') =>
    encodeAll({ ...OPUS, bitrateMode }, noise(), { frames: 48000 }).then(
      ({ chunks }) => new Set(chunks.map((chunk) => chunk.byteLength)),
    )
  t.deepEqual([...(await encode('constant'))], [(64000 * 0.02) / 8])
  t.true((await encode('variable')).size > 1)
})

test('Opus: signal is passed on, or reported as ignored', (t) => {
  // In a child process, for its log. The hint needs an option that FFmpeg only
  // has when it was patched.
  const script = `
    const { AudioData, AudioEncoder } = require('./index.js')
    const { createHash } = require('node:crypto')
    ;(async () => {
      for (const signal of ['auto', 'voice']) {
        const hash = createHash('sha256')
        const encoder = new AudioEncoder({
          output: (chunk) => { const b = new Uint8Array(chunk.byteLength); chunk.copyTo(b); hash.update(b) },
          error: (error) => { throw error },
        })
        encoder.configure({ codec: 'opus', sampleRate: 16000, numberOfChannels: 1, bitrate: 20000, opus: { signal } })
        const data = Float32Array.from({ length: 16000 }, (_, i) => Math.sin(i / 7) * Math.sin(i / 900) * 0.5)
        encoder.encode(new AudioData({ format: 'f32', sampleRate: 16000, numberOfFrames: 16000, numberOfChannels: 1, timestamp: 0, data }))
        await encoder.flush()
        console.log('result ' + hash.digest('hex'))
      }
    })()
  `
  const output = execFileSync(process.execPath, ['-e', script], {
    encoding: 'utf8',
    timeout: 60_000,
    env: { ...process.env, WEBCODECS_LOG: 'webcodecs=warn' },
    stdio: ['ignore', 'pipe', 'inherit'],
  })
  const [auto, voice] = [...output.matchAll(/result (\w+)/g)].map((match) => match[1])
  const warned = /signal/i.test(output.replaceAll(/result \w+/g, ''))
  t.is(auto !== voice, hasPatchedEncoders(), 'an effect')
  t.is(warned, !hasPatchedEncoders(), 'a warning')
})

test('Opus: more than two channels take native frame durations only', async (t) => {
  const surround = { ...OPUS, numberOfChannels: 6, bitrate: 256000 }
  t.true((await AudioEncoder.isConfigSupported({ ...surround, opus: { frameDuration: 60000 } })).supported)
  await isRefused(t, { ...surround, opus: { frameDuration: 7500 } })
})

// ============================================================================
// FLAC, AAC, MP3, Vorbis
// ============================================================================

test('FLAC: blockSize and compressLevel reach the encoder', async (t) => {
  const { chunks, decoderConfig } = await encodeAll({ ...FLAC, flac: { blockSize: 576 } }, tones(48000), {
    frames: 5760,
  })
  t.deepEqual(
    chunks.map((chunk) => chunk.duration),
    chunks.map(() => 12000),
  )
  t.is(chunks.length, 10)
  const info = new DataView((decoderConfig.description as Uint8Array).slice().buffer, 8)
  t.deepEqual([info.getUint16(0), info.getUint16(2)], [576, 576], 'block size in STREAMINFO')

  const size = async (compressLevel: number) => (await bytes({ ...FLAC, flac: { compressLevel } })).length
  const [fast, best] = [await size(0), await size(8)]
  t.true(best < fast * 0.95, `level 8 has ${best} bytes, level 0 has ${fast}`)
})

test('FLAC: invalid options are a TypeError', async (t) => {
  for (const flac of [{ blockSize: 15 }, { blockSize: 65536 }, { compressLevel: 9 }]) {
    const config = { ...FLAC, flac }
    await t.throwsAsync(AudioEncoder.isConfigSupported(config), { instanceOf: TypeError })
    const encoder = new AudioEncoder({ output: () => t.fail(), error: () => t.fail() })
    t.throws(() => encoder.configure(config), { instanceOf: TypeError })
    t.is(encoder.state, 'unconfigured')
    encoder.close()
  }
})

test('AAC: adts frames decode without a description', async (t) => {
  for (const [sampleRate, numberOfChannels] of [
    [48000, 2],
    [44100, 1],
    [8000, 1],
    [48000, 6],
  ]) {
    const bitrate = 64000 * numberOfChannels
    const config = { ...AAC, sampleRate, numberOfChannels, bitrate, aac: { format: 'adts' as const } }
    const signal = tones(sampleRate)
    const { chunks, decoderConfig } = await encodeAll(config, signal, { frames: sampleRate })
    t.is(decoderConfig.description, undefined)
    for (const chunk of chunks) {
      const header = chunkBytes(chunk)
      t.is((header[0] << 8) | (header[1] & 0xf0), 0xfff0)
      t.is(((header[3] & 3) << 11) | (header[4] << 3) | (header[5] >> 5), chunk.byteLength, 'frame length')
    }
    const decoded = await decodeAll(decoderConfig, chunks)
    t.is(decoded.sampleRate, sampleRate)
    t.is(decoded.channels.length, numberOfChannels)
    const quality = signalToNoise(signal, 0, decoded.channels[0], 1024, sampleRate - 1024)
    t.true(quality > 15, `${quality} dB at ${sampleRate} Hz with ${numberOfChannels} channels`)
  }
  // Its header has no code for seven channels
  await isRefused(t, { ...AAC, numberOfChannels: 7, aac: { format: 'adts' } })
})

test('AAC: only LC can be encoded, and every object type decoded', async (t) => {
  for (const codec of [
    'mp4a.40.5',
    'mp4a.40.29',
    'mp4a.40.05',
    'mp4a.40.1',
    'mp4a.40.23',
    'mp4a.40.39',
    'mp4a.40.42',
  ]) {
    await isRefused(t, { ...AAC, codec })
  }
  for (const codec of ['mp4a.40.2', 'mp4a.40.02', 'mp4a.40.5', 'mp4a.40.05', 'mp4a.40.29', 'mp4a.67']) {
    const support = await AudioDecoder.isConfigSupported({ codec, sampleRate: 48000, numberOfChannels: 2 })
    t.true(support.supported, codec)
  }
})

test('AAC: rates outside the MPEG-4 table are not supported', async (t) => {
  await isRefused(t, { ...AAC, sampleRate: 47000 })
  t.true((await AudioEncoder.isConfigSupported({ ...AAC, sampleRate: 7350 })).supported)
})

test('MP3 and Vorbis: constant bitrate holds the rate', async (t) => {
  const encode = (config: AudioEncoderConfig) => encodeAll(config, noise(0.2), { frames: 48000 * 2 })
  const mp3 = { ...AAC, codec: 'mp3' }
  const sizes = async (bitrateMode: 'constant' | 'variable') =>
    new Set((await encode({ ...mp3, bitrateMode })).chunks.map((chunk) => chunk.byteLength))
  t.deepEqual([...(await sizes('constant'))], [(128000 * 1152) / 48000 / 8])
  t.true((await sizes('variable')).size > 1)

  const vorbis = await bytes({ ...AAC, codec: 'vorbis', bitrateMode: 'constant' }, noise(0.2), 48000 * 4)
  const average = await bytes({ ...AAC, codec: 'vorbis', bitrateMode: 'variable' }, noise(0.2), 48000 * 4)
  t.notDeepEqual(vorbis, average)
  t.true(Math.abs(vorbis.length / 4 / 16000 - 1) < 0.05, `${vorbis.length * 2} bit/s`)
})

test('Vorbis: every rate and channel count works without a bitrate', async (t) => {
  for (const sampleRate of [8000, 22050, 48000, 96000]) {
    for (const numberOfChannels of [1, 2, 6]) {
      const config = { codec: 'vorbis', sampleRate, numberOfChannels }
      t.true((await AudioEncoder.isConfigSupported(config)).supported, `${sampleRate} Hz, ${numberOfChannels} channels`)
      const { chunks } = await encodeAll(config, tones(sampleRate), { frames: 4000 })
      t.true(chunks.length > 0)
    }
  }
})

test('lossless codecs have no constant bitrate', async (t) => {
  await isRefused(t, { ...FLAC, bitrateMode: 'constant' })
  await isRefused(t, { ...FLAC, codec: 'alac', bitrateMode: 'constant' })
})

// ============================================================================
// isConfigSupported and configure agree
// ============================================================================

test('the dictionary of another codec is ignored', async (t) => {
  const config = { ...AAC, codec: 'mp3', opus: { complexity: 11 }, flac: { compressLevel: 9 } }
  t.true((await AudioEncoder.isConfigSupported(config)).supported)
  const { chunks } = await encodeAll(config, tones(48000), { frames: 4800 })
  t.true(chunks.length > 0)
})

test('an unknown enum value is a TypeError, not an ignored option', async (t) => {
  for (const extra of [
    { bitrateMode: 'quantizer' },
    { opus: { signal: 'speech' } },
    { opus: { application: 'music' } },
    { opus: { format: 'webm' } },
    { aac: { format: 'latm' } },
  ]) {
    const config = { ...OPUS, ...extra } as AudioEncoderConfig
    const support = AudioEncoder.isConfigSupported(config)
    await t.throwsAsync(support, { instanceOf: TypeError }, JSON.stringify(extra))
    const encoder = new AudioEncoder({ output: () => t.fail(), error: () => t.fail() })
    t.throws(() => encoder.configure(config), { instanceOf: TypeError }, JSON.stringify(extra))
    encoder.close()
  }
})

test('isConfigSupported reports the values an encoder would use', async (t) => {
  const { config } = await AudioEncoder.isConfigSupported({ ...FLAC, flac: {} })
  t.deepEqual(config, { ...FLAC, bitrateMode: 'variable', flac: { blockSize: 0, compressLevel: 5 } })
  const aac = await AudioEncoder.isConfigSupported({ ...AAC, aac: {} })
  t.deepEqual(aac.config, { ...AAC, bitrateMode: 'variable', aac: { format: 'aac' } })
})

test('a config is supported exactly if an encoder works with it', async (t) => {
  let supported = 0
  let refused = 0
  for (const codec of ['opus', 'mp4a.40.2', 'mp3', 'flac', 'vorbis', 'alac', 'ac-3', 'pcm-s16', 'ulaw']) {
    for (const sampleRate of [8000, 22050, 44100, 48000, 96000]) {
      for (const numberOfChannels of [1, 2, 5, 6, 8]) {
        for (const bitrate of [undefined, 32000, 320000]) {
          const config = { codec, sampleRate, numberOfChannels, bitrate }
          const support = await AudioEncoder.isConfigSupported(config)
          const frames = 3000
          const result = await encodeAll(config, tones(sampleRate), { frames }).catch((error: Error) => error)
          if (support.supported) {
            supported++
            if (result instanceof Error) return t.fail(`${JSON.stringify(config)}: ${result.message}`)
            const decoded = await decodeAll(result.decoderConfig, result.chunks)
            const duration = decoded.channels[0].length / decoded.sampleRate
            if (decoded.channels.length !== numberOfChannels || duration < frames / sampleRate) {
              return t.fail(`${JSON.stringify(config)}: ${duration} s of ${decoded.channels.length} channels`)
            }
          } else {
            refused++
            if (!(result instanceof Error)) return t.fail(`${JSON.stringify(config)}: works`)
          }
        }
      }
    }
  }
  t.true(supported > 300 && refused > 100, `${supported} supported, ${refused} refused`)
})
