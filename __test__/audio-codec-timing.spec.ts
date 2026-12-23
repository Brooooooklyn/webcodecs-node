/**
 * Timestamps, durations and completeness of audio streams: round trips, flush()
 * in the middle, and configure() on a configured codec.
 */

import test from 'ava'

import {
  AudioData,
  AudioDecoder,
  AudioEncoder,
  EncodedAudioChunk,
  type AudioDecoderConfig,
  type AudioEncoderConfig,
} from '../index.js'
import {
  audioData,
  chunkBytes,
  collectAudio,
  decodeAll,
  encodeAll,
  encodeSignal,
  signalToNoise,
  tones,
} from './helpers/audio-codec.js'

interface Codec {
  config: AudioEncoderConfig
  /** Frames of priming in front of the first input frame after decoding */
  delay: number
  /** Least signal to noise ratio in dB */
  quality: number
}

const codec = (config: Partial<AudioEncoderConfig> & { codec: string }, delay: number, quality: number): Codec => ({
  config: { sampleRate: 48000, numberOfChannels: 2, ...config },
  delay,
  quality,
})

const CODECS = [
  codec({ codec: 'opus', bitrate: 256000 }, 0, 15),
  codec({ codec: 'opus', bitrate: 256000, opus: { frameDuration: 7500 } }, 0, 15),
  codec({ codec: 'opus', bitrate: 256000, opus: { application: 'lowdelay' } }, 0, 15),
  codec({ codec: 'opus', sampleRate: 16000, numberOfChannels: 1, bitrate: 64000 }, 0, 15),
  // No description carries the priming of these, so it is part of the output
  codec({ codec: 'mp4a.40.2', bitrate: 256000 }, 1024, 20),
  codec({ codec: 'mp4a.40.2', bitrate: 256000, aac: { format: 'adts' } }, 1024, 20),
  codec({ codec: 'mp3', bitrate: 256000 }, 1105, 20),
  codec({ codec: 'vorbis', bitrate: 256000 }, 0, 20),
  codec({ codec: 'flac' }, 0, 85),
  codec({ codec: 'alac' }, 0, 85),
  codec({ codec: 'pcm-u8' }, 0, 35),
  codec({ codec: 'pcm-s16' }, 0, 85),
  codec({ codec: 'pcm-s24' }, 0, 125),
  codec({ codec: 'pcm-s32' }, 0, 125),
  codec({ codec: 'pcm-f32' }, 0, 140),
  codec({ codec: 'ulaw' }, 0, 30),
  codec({ codec: 'alaw' }, 0, 30),
]
const title = ({ config }: Codec) => JSON.stringify(config)

/** Microseconds from the first timestamp, for a position in frames */
const at = (frames: number, sampleRate: number) => (frames * 1_000_000) / sampleRate

for (const entry of CODECS) {
  const { config, delay, quality } = entry
  const { sampleRate, numberOfChannels } = config
  const frames = sampleRate / 2 + 123

  test(`round trip: ${title(entry)}`, async (t) => {
    const signal = tones(sampleRate)
    const { chunks, metadata, decoderConfig } = await encodeAll(config, signal, { frames, timestamp: 5_000_000 })

    // One decoder config, and chunks that follow each other without gaps
    t.is(decoderConfig.codec, config.codec)
    t.is(decoderConfig.sampleRate, sampleRate)
    t.is(decoderConfig.numberOfChannels, numberOfChannels)
    t.is(metadata.filter((meta) => meta?.decoderConfig).length, 1)
    t.is(chunks[0].timestamp, 5_000_000)
    for (const [i, chunk] of chunks.entries()) {
      t.true(chunk.byteLength > 0, `chunk ${i} has data`)
      t.is(chunk.type, 'key')
      const end = chunk.timestamp + chunk.duration!
      const next = chunks[i + 1]?.timestamp ?? end
      if (Math.abs(next - end) > 1) return t.fail(`chunk ${i} ends at ${end}, the next one starts at ${next}`)
    }

    const decoded = await decodeAll(decoderConfig, chunks)
    t.is(decoded.channels.length, numberOfChannels)
    t.is(decoded.outputs[0].timestamp, 5_000_000)
    const rate = decoded.sampleRate
    t.is(rate, config.codec === 'opus' ? 48000 : sampleRate)
    let position = 0
    for (const output of decoded.outputs) {
      const expected = 5_000_000 + at(position, rate)
      if (Math.abs(output.timestamp - expected) > 2) return t.fail(`output at ${output.timestamp}, not ${expected}`)
      t.is(output.duration, Math.floor(at(output.frames, rate)))
      position += output.frames
    }
    t.true(position / rate >= frames / sampleRate, `${position} frames at ${rate} Hz`)

    // The input is where the timestamps say. The end is padding or a fade.
    const reference = tones(rate)
    for (const [channel, samples] of decoded.channels.entries()) {
      const measured = signalToNoise(reference, channel, samples, delay, rate / 2 - 2000)
      t.true(measured >= quality, `channel ${channel} has ${measured} dB`)
    }
    return undefined
  })

  test(`flush() in the middle: ${title(entry)}`, async (t) => {
    const chunks: EncodedAudioChunk[] = []
    const configs: Array<AudioDecoderConfig | undefined> = []
    const errors: Error[] = []
    const encoder = new AudioEncoder({
      output: (chunk, metadata) => {
        chunks.push(chunk)
        configs.push(metadata?.decoderConfig as AudioDecoderConfig | undefined)
      },
      error: (error) => errors.push(error),
    })
    encoder.configure(config)
    await encoder.flush()
    t.is(chunks.length, 0, 'nothing went in, so nothing comes out')

    const starts: number[] = []
    for (const timestamp of [0, 1_000_000, 7_000_000]) {
      starts.push(chunks.length)
      encodeSignal(encoder, tones(sampleRate), { ...config, frames: 5000, timestamp })
      await encoder.flush()
      const segment = chunks.slice(starts.at(-1))
      t.is(segment[0].timestamp, timestamp, 'a flush starts the timestamps anew')
      const end = segment.at(-1)!.timestamp + segment.at(-1)!.duration!
      t.true(end - timestamp >= at(5000, sampleRate) - segment.length, 'no input is left behind')
      t.true(end - timestamp < at(5000 + 3 * 4608, sampleRate))
    }
    encoder.close()
    t.deepEqual(errors, [])
    t.deepEqual(
      configs.map((entry) => entry !== undefined),
      configs.map((_, i) => i === 0),
      'the decoder config did not change',
    )

    // One decoder reads them all, flushed after each
    const outputs: AudioData[] = []
    const decoder = new AudioDecoder({ output: (data) => outputs.push(data), error: (error) => errors.push(error) })
    decoder.configure(configs[0]!)
    for (const [i, start] of starts.entries()) {
      const from = outputs.length
      for (const chunk of chunks.slice(start, starts[i + 1])) decoder.decode(chunk)
      await decoder.flush()
      const segment = outputs.slice(from)
      const rate = segment[0].sampleRate
      const total = segment.reduce((sum, data) => sum + data.numberOfFrames, 0)
      if (config.codec !== 'opus' || i === 0) t.is(segment[0].timestamp, chunks[start].timestamp)
      t.true(total / rate >= 5000 / sampleRate, `segment ${i} has ${total} frames`)
    }
    decoder.close()
    t.deepEqual(errors, [])
    for (const data of outputs) data.close()
  })
}

test('Opus: the priming is dropped once, and shifts a stream that starts before zero', async (t) => {
  const config = { codec: 'opus', sampleRate: 48000, numberOfChannels: 2 }
  const { chunks, decoderConfig } = await encodeAll(config, tones(48000), { frames: 9600, timestamp: -6500 })
  t.is(chunks[0].timestamp, -6500)
  const { outputs } = await decodeAll(decoderConfig, chunks)
  // 312 frames of a 960 frame packet: the stream starts at zero
  t.deepEqual(outputs[0], { timestamp: 0, frames: 648, duration: 13500 })
  t.is(outputs[1].timestamp, chunks[1].timestamp)

  // From zero on, the first timestamp stays and the rest follows it
  const later = await encodeAll(config, tones(48000), { frames: 9600 })
  const fromZero = await decodeAll(later.decoderConfig, later.chunks)
  t.deepEqual(
    fromZero.outputs.slice(0, 3).map((output) => output.timestamp),
    [0, 13500, 33500],
  )
})

test('Opus: a stream without a description has no priming to drop', async (t) => {
  const config = { codec: 'opus', sampleRate: 48000, numberOfChannels: 2 }
  const { chunks } = await encodeAll(config, tones(48000), { frames: 9600 })
  const { outputs } = await decodeAll(config, chunks)
  t.deepEqual(
    outputs.map((output) => [output.timestamp, output.frames]),
    chunks.map((chunk) => [chunk.timestamp, 960]),
  )
})

test('PCM: samples survive unchanged', async (t) => {
  // Every value a format can hold, without rounding
  const cases: Array<[string, number, (code: number) => number[]]> = [
    ['pcm-u8', 256, (code) => [code]],
    ['pcm-s16', 65536, (code) => [code & 0xff, code >> 8]],
    ['ulaw', 256, (code) => [code]],
    ['alaw', 256, (code) => [code]],
  ]
  for (const [codec, count, encode] of cases) {
    const config = { codec, sampleRate: 8000, numberOfChannels: 1 }
    const data = Uint8Array.from(Array.from({ length: count }, (_, code) => encode(code)).flat())
    const outputs: AudioData[] = []
    const decoder = new AudioDecoder({
      output: (output) => outputs.push(output),
      error: (error) => t.fail(error.message),
    })
    decoder.configure(config)
    decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: 0, data }))
    await decoder.flush()
    decoder.close()

    const chunks: EncodedAudioChunk[] = []
    const encoder = new AudioEncoder({
      output: (chunk) => chunks.push(chunk),
      error: (error) => t.fail(error.message),
    })
    encoder.configure(config)
    for (const output of outputs) encoder.encode(output)
    await encoder.flush()
    encoder.close()
    const result = Buffer.concat(chunks.map(chunkBytes))
    // Mu-law has two codes for zero, and only one comes back
    const expected = codec === 'ulaw' ? data.map((code) => (code === 0x7f ? 0xff : code)) : data
    t.true(result.equals(expected), codec)
    for (const output of outputs) output.close()
  }
})

test('every channel stays in its place', async (t) => {
  const frequencies = [310, 470, 690, 60, 1010, 1430, 1990, 2710]
  const power = (samples: Float32Array, frequency: number) => {
    let [re, im] = [0, 0]
    for (let i = 4800; i < 19200; i++) {
      re += samples[i] * Math.cos((2 * Math.PI * frequency * i) / 48000)
      im += samples[i] * Math.sin((2 * Math.PI * frequency * i) / 48000)
    }
    return Math.hypot(re, im)
  }
  for (const codec of ['opus', 'mp4a.40.2', 'flac', 'vorbis', 'alac', 'ac-3', 'pcm-s16']) {
    for (let channels = 2; channels <= (codec === 'ac-3' ? 6 : 8); channels++) {
      const config = { codec, sampleRate: 48000, numberOfChannels: channels, bitrate: 64000 * channels }
      const signal = (frame: number, channel: number) =>
        0.3 * Math.sin((2 * Math.PI * frequencies[channel] * frame) / 48000)
      const { chunks, decoderConfig } = await encodeAll(config, signal, { frames: 24000 })
      const decoded = await decodeAll(decoderConfig, chunks)
      const order = decoded.channels.map((samples) => {
        const powers = frequencies.slice(0, channels).map((frequency) => power(samples, frequency))
        return powers.indexOf(Math.max(...powers))
      })
      t.deepEqual(order, [...order.keys()], `${codec} with ${channels} channels`)
    }
  }
})

// ============================================================================
// configure() on a configured codec
// ============================================================================

for (const entry of CODECS) {
  test(`configure() delivers everything accepted before: ${title(entry)}`, async (t) => {
    const { config } = entry
    const { sampleRate, numberOfChannels } = config
    const signal = tones(sampleRate)
    const events: Array<{ timestamp: number; duration: number; config: boolean }> = []
    const chunks: EncodedAudioChunk[][] = []
    const configs: AudioDecoderConfig[] = []
    const encoder = new AudioEncoder({
      output: (chunk, metadata) => {
        if (metadata?.decoderConfig) {
          configs.push(metadata.decoderConfig as AudioDecoderConfig)
          chunks.push([])
        }
        chunks.at(-1)!.push(chunk)
        events.push({ timestamp: chunk.timestamp, duration: chunk.duration!, config: !!metadata?.decoderConfig })
      },
      error: (error) => t.fail(error.message),
    })
    // 100 frames are less than a frame of any codec that has frames
    const parts = [
      { frames: 100, timestamp: 0 },
      { frames: 9000, timestamp: 1_000_000 },
      { frames: 100, timestamp: 2_000_000 },
    ]
    for (const part of parts) {
      encoder.configure(config)
      encodeSignal(encoder, signal, { sampleRate, numberOfChannels, ...part })
    }
    await encoder.flush()
    encoder.close()

    t.is(configs.length, 3, 'a decoder config for every configure()')
    t.deepEqual(
      chunks.map((part) => part[0].timestamp),
      parts.map((part) => part.timestamp),
    )
    t.deepEqual(
      events.map((event) => event.timestamp),
      events.map((event) => event.timestamp).sort((a, b) => a - b),
    )
    for (const [i, part] of parts.entries()) {
      const duration = chunks[i].reduce((sum, chunk) => sum + chunk.duration!, 0)
      t.true(duration >= at(part.frames, sampleRate) - chunks[i].length, `part ${i}`)
    }

    // The same with a decoder that is configured again for each part
    const outputs: AudioData[] = []
    const decoder = new AudioDecoder({
      output: (data) => outputs.push(data),
      error: (error) => t.fail(error.message),
    })
    for (const [i, part] of chunks.entries()) {
      decoder.configure(configs[i])
      for (const chunk of part) decoder.decode(chunk)
    }
    await decoder.flush()
    decoder.close()
    const separate = []
    for (const [i, part] of chunks.entries()) separate.push(...(await decodeAll(configs[i], part)).outputs)
    t.deepEqual(collectAudio(outputs).outputs, separate)
  })
}

test('configure() with another codec keeps the order of outputs', async (t) => {
  const log: string[] = []
  const encoder = new AudioEncoder({
    output: (_chunk, metadata) => log.push(metadata?.decoderConfig ? metadata.decoderConfig.codec : '.'),
    error: (error) => t.fail(error.message),
  })
  const base = { sampleRate: 48000, numberOfChannels: 2 }
  for (const codec of ['flac', 'opus', 'mp3', 'pcm-s16']) {
    encoder.configure({ ...base, codec })
    encodeSignal(encoder, tones(48000), { ...base, frames: 480 })
  }
  await encoder.flush()
  encoder.close()
  t.deepEqual(
    log.filter((entry) => entry !== '.'),
    ['flac', 'opus', 'mp3', 'pcm-s16'],
  )
})

test('a configure() that cannot be met fails after the outputs of the earlier one', async (t) => {
  const log: string[] = []
  const encoder = new AudioEncoder({
    output: (chunk) => log.push(`${chunk.timestamp}`),
    error: (error) => log.push(error.name),
  })
  encoder.configure({ codec: 'flac', sampleRate: 48000, numberOfChannels: 2 })
  encodeSignal(encoder, tones(48000), { sampleRate: 48000, numberOfChannels: 2, frames: 480 })
  // Only the encoder itself knows that MP3 has no such rate
  encoder.configure({ codec: 'mp3', sampleRate: 96000, numberOfChannels: 2 })
  await t.throwsAsync(encoder.flush(), { name: 'NotSupportedError' })
  t.deepEqual(log, ['0', 'NotSupportedError'])
  t.is(encoder.state, 'closed')
})

test('input that does not match the config is converted, and keeps its timing', async (t) => {
  const outputs: EncodedAudioChunk[] = []
  let decoderConfig: AudioDecoderConfig | undefined
  const encoder = new AudioEncoder({
    output: (chunk, metadata) => {
      outputs.push(chunk)
      decoderConfig ??= metadata?.decoderConfig as AudioDecoderConfig | undefined
    },
    error: (error) => t.fail(error.message),
  })
  encoder.configure({ codec: 'flac', sampleRate: 48000, numberOfChannels: 1 })
  // Half a second each of three kinds of input
  for (const [i, [sampleRate, numberOfChannels]] of [
    [48000, 1],
    [44100, 1],
    [16000, 2],
  ].entries()) {
    const signal = (frame: number) => 0.4 * Math.sin((2 * Math.PI * 300 * frame) / sampleRate)
    const data = audioData(signal, {
      sampleRate,
      numberOfChannels,
      frames: sampleRate / 2,
      timestamp: i * 500_000,
    })
    encoder.encode(data)
    data.close()
  }
  await encoder.flush()
  encoder.close()

  const decoded = await decodeAll(decoderConfig!, outputs)
  const [samples] = decoded.channels
  t.true(Math.abs(samples.length - 72000) <= 2, `${samples.length} frames`)
  const expected = (frame: number) => 0.4 * Math.sin((2 * Math.PI * 300 * frame) / 48000)
  for (const start of [0, 24000, 48000]) {
    // Away from the joints, which are filtered
    const part = samples.subarray(start + 200, start + 23000)
    const quality = signalToNoise((frame) => expected(frame + 200), 0, part, 0, part.length)
    t.true(quality > 25, `${quality} dB from ${start}`)
  }
})
