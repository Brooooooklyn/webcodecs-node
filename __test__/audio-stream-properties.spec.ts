/**
 * What has to hold for every audio stream, over many lengths, rates, channel
 * counts and formats: chunks follow each other, their durations add up to the
 * input, and every sample is decoded again, in its place.
 */

import test, { type ExecutionContext } from 'ava'

import {
  AudioData,
  AudioDecoder,
  AudioEncoder,
  EncodedAudioChunk,
  type AudioDecoderConfig,
  type AudioEncoderConfig,
  type AudioSampleFormat,
} from '../index.js'
import { underAsan } from './helpers/asan.js'
import { audioData, chunkBytes, collectAudio, decodeAll, encodeAll, noise } from './helpers/audio-codec.js'
import { hasOpusPrediction } from './helpers/ffmpeg-archive.js'

/** Lets no shift go unnoticed: no two stretches of it are alike */
const FREQUENCIES = [211.3, 307.7, 433.1, 577.9, 701.3, 877.7, 1013.9, 1201.1]
const sound = (seconds: number) =>
  FREQUENCIES.reduce((sum, frequency, i) => sum + Math.sin(2 * Math.PI * frequency * seconds + i * i), 0) * 0.09

const sounds = new Map<number, Float64Array>()
/** The first samples of the sound at a rate */
function reference(sampleRate: number): Float64Array {
  const known = sounds.get(sampleRate)
  if (known) return known
  const samples = Float64Array.from({ length: 40_000 }, (_, i) => sound(i / sampleRate))
  sounds.set(sampleRate, samples)
  return samples
}

interface Codec {
  config: Partial<AudioEncoderConfig> & { codec: string }
  rates: number[]
  /** Encoder delay in samples, which no decoder drops without a description */
  delay: number
  /** Least and most samples that the chunks last longer than the input */
  extra: (sampleRate: number) => [number, number]
  /** Least signal to noise ratio in dB; samples are exact without one */
  quality?: number
}

// libopus goes on from the segment before while the decoder starts over. Without our patch the first
// 20 ms are only roughly alike, in Chrome too.
const OPUS_QUALITY = hasOpusPrediction() ? 15 : 2

const EXACT = { delay: 0, extra: (): [number, number] => [0, 0] }
const CODECS: Codec[] = [
  // The priming of 6.5 ms, and silence to fill the last 20 ms or 60 ms
  {
    config: { codec: 'opus', bitrate: 256000 },
    rates: [48000, 16000],
    delay: 0,
    extra: (rate) => [rate * 0.0065, rate * 0.0265],
    quality: OPUS_QUALITY,
  },
  {
    config: { codec: 'opus', bitrate: 256000, opus: { frameDuration: 60000 } },
    rates: [48000, 24000],
    delay: 0,
    extra: (rate) => [rate * 0.0065, rate * 0.0665],
    quality: OPUS_QUALITY,
  },
  {
    config: { codec: 'mp4a.40.2', bitrate: 128000 },
    rates: [48000, 44100, 24000],
    delay: 1024,
    extra: () => [1024, 1024],
    quality: 8,
  },
  // LAME ends with at least 288 samples of silence
  {
    config: { codec: 'mp3', bitrate: 128000 },
    rates: [48000, 44100, 24000],
    delay: 1105,
    extra: (rate) => [1105, 1105 + 288 + (rate < 32000 ? 576 : 1152)],
    quality: 8,
  },
  // The first block only primes the second one
  { config: { codec: 'vorbis' }, rates: [48000, 44100, 8000], delay: 0, extra: () => [0, 256], quality: 8 },
  {
    config: { codec: 'ac-3', bitrate: 448000 },
    rates: [48000, 44100, 32000],
    delay: 256,
    extra: () => [256, 256 + 1536],
    quality: 8,
  },
  { config: { codec: 'flac' }, rates: [48000, 44100], ...EXACT },
  { config: { codec: 'flac', flac: { blockSize: 64 } }, rates: [48000], ...EXACT },
  { config: { codec: 'alac' }, rates: [48000, 44100], ...EXACT },
  { config: { codec: 'pcm-s16' }, rates: [48000, 8000], ...EXACT },
  { config: { codec: 'pcm-f32' }, rates: [48000, 8000], ...EXACT },
]

interface Piece {
  frames: number
  sampleRate: number
  numberOfChannels: number
  format?: AudioSampleFormat
}

/** Values of an integer format for full scale, and the one for silence */
const FORMATS = {
  u8: [Uint8Array, 127, 128],
  s16: [Int16Array, 32767, 0],
  s32: [Int32Array, 2 ** 31 - 128, 0],
  f32: [Float32Array, 1, 0],
} as const

/** The sound from `seconds` on in any format, the same in every channel */
function pieceOfSound(piece: Piece, seconds: number, timestamp: number): AudioData {
  const { frames, sampleRate, numberOfChannels, format = 'f32' } = piece
  const [SampleArray, scale, silence] = FORMATS[format.split('-')[0] as keyof typeof FORMATS]
  const data = new SampleArray(frames * numberOfChannels)
  for (let i = 0; i < frames; i++) {
    const value = sound(seconds + i / sampleRate) * scale + silence
    for (let channel = 0; channel < numberOfChannels; channel++) {
      data[format.endsWith('planar') ? channel * frames + i : i * numberOfChannels + channel] = value
    }
  }
  return new AudioData({ format, sampleRate, numberOfFrames: frames, numberOfChannels, timestamp, data })
}

/** An encoder and a decoder that are flushed after every segment */
class RoundTrip {
  errors: Error[] = []
  private chunks: EncodedAudioChunk[] = []
  private outputs: AudioData[] = []
  private decoderConfig?: AudioDecoderConfig
  private encoder = new AudioEncoder({
    output: (chunk, metadata) => {
      this.chunks.push(chunk)
      if (metadata?.decoderConfig) this.decoderConfig = metadata.decoderConfig as AudioDecoderConfig
    },
    error: (error) => this.errors.push(error),
  })
  private decoder = new AudioDecoder({
    output: (data) => this.outputs.push(data),
    error: (error) => this.errors.push(error),
  })

  constructor(config: AudioEncoderConfig) {
    this.encoder.configure(config)
  }

  async segment(pieces: Piece[], timestamp: number) {
    this.chunks = []
    this.outputs = []
    let seconds = 0
    for (const piece of pieces) {
      const data = pieceOfSound(piece, seconds, timestamp + Math.round(seconds * 1_000_000))
      this.encoder.encode(data)
      data.close()
      seconds += piece.frames / piece.sampleRate
    }
    await this.encoder.flush()
    // Decoding from the first timestamp again starts the stream over
    if (this.decoder.state === 'unconfigured' && this.decoderConfig) this.decoder.configure(this.decoderConfig)
    for (const chunk of this.chunks) this.decoder.decode(chunk)
    await this.decoder.flush()
    return { seconds, chunks: this.chunks, decoded: collectAudio(this.outputs) }
  }

  close() {
    this.encoder.close()
    this.decoder.close()
  }
}

/** Ratio of the sound to the error of `samples`, which start `delay` samples early */
function quality(samples: Float32Array, sampleRate: number, delay: number, from: number, to: number) {
  const expected = reference(sampleRate)
  let [power, error] = [0, 0]
  for (let i = from; i < to; i++) {
    power += expected[i] ** 2
    error += (expected[i] - (samples[i + delay] ?? 0)) ** 2
  }
  return 10 * Math.log10(power / error)
}

/** Check a segment that starts at `timestamp` against the pieces it is made of */
function check(
  t: ExecutionContext,
  codec: Codec,
  config: AudioEncoderConfig,
  pieces: Piece[],
  timestamp: number,
  { seconds, chunks, decoded }: Awaited<ReturnType<RoundTrip['segment']>>,
) {
  const label = `${JSON.stringify(config)} ${JSON.stringify(pieces)}`
  const { sampleRate } = config
  const frames = seconds * sampleRate
  // Converting the rate rounds the length of each run of equal pieces up
  const converted = pieces.filter((piece) => piece.sampleRate !== sampleRate).length

  if (chunks.length === 0) return t.fail(`no chunks: ${label}`)
  t.is(chunks[0].timestamp, timestamp, label)
  let end = timestamp
  for (const chunk of chunks) {
    if (Math.abs(chunk.timestamp - end) > 1) return t.fail(`a chunk at ${chunk.timestamp}, not ${end}: ${label}`)
    end = chunk.timestamp + chunk.duration!
  }
  const [least, most] = codec.extra(sampleRate)
  const extra = ((end - timestamp) * sampleRate) / 1_000_000 - frames
  const rounding = (2 * sampleRate) / 1_000_000 + 0.01
  t.true(
    extra >= least - rounding && extra <= most + converted + rounding,
    `${extra} samples more than the input, not ${least} to ${most}: ${label}`,
  )

  t.is(decoded.outputs[0]?.timestamp, timestamp, label)
  let position = 0
  const rate = decoded.sampleRate
  for (const output of decoded.outputs) {
    const expected = timestamp + (position * 1_000_000) / rate
    if (Math.abs(output.timestamp - expected) > 2)
      return t.fail(`audio at ${output.timestamp}, not ${expected}: ${label}`)
    position += output.frames
  }
  const total = seconds * rate
  t.true(position >= Math.floor(total + 1e-6) + codec.delay, `${position} samples decoded: ${label}`)
  if (!codec.quality) t.true(position <= Math.ceil(total) + converted, `${position} samples decoded: ${label}`)
  return undefined
}

const shuffled = (frames: number, seed: number): number[] => {
  const pieces: number[] = []
  for (let left = frames; left > 0; left -= pieces.at(-1)!) {
    seed = (seed * 48271) % 2147483647
    pieces.push(Math.min(left, 1 + (seed % 1500)))
  }
  return pieces
}

const name = ({ config }: Codec) => `${config.codec} ${JSON.stringify({ ...config, codec: undefined })}`

for (const codec of CODECS) {
  test(`streams of any length: ${name(codec)}`, async (t) => {
    // Around the frame sizes of 512, 576, 960, 1024, 1152, 1536 and 2880
    const lengths = [1, 2, 100, 511, 577, 960, 1024, 1025, 1153, 1164, 1536, 2305, 2311, 2880, 3072, 4096, 9216]
    for (const sampleRate of codec.rates) {
      for (const numberOfChannels of [1, 2]) {
        const config = { ...codec.config, sampleRate, numberOfChannels }
        const stream = new RoundTrip(config)
        // The segments share their timestamp, so that each is a stream of its own
        for (const [seed, frames] of lengths.entries()) {
          const pieces = shuffled(frames, seed + 1).map((size) => ({ frames: size, sampleRate, numberOfChannels }))
          const result = await stream.segment(pieces, 5_000_000)
          check(t, codec, config, pieces, 5_000_000, result)
          const rate = result.decoded.sampleRate
          const length = Math.floor((frames * rate) / sampleRate)
          for (const samples of result.decoded.channels) {
            if (!codec.quality) {
              t.true(quality(samples, rate, 0, 0, length) > 75, `${frames} samples are not the same`)
              continue
            }
            if (length < 2000) continue
            // A shift by one sample or a lost end is worse than what the codec does
            const [early, exact, late] = [-1, 0, 1].map((shift) =>
              quality(samples, rate, codec.delay + shift, 60, length - 60),
            )
            const text = `${frames} samples at ${sampleRate} Hz: ${early}, ${exact}, ${late} dB`
            t.true(exact > codec.quality && exact >= Math.max(early, late), text)
            const tail = quality(samples, rate, codec.delay, length - 100, length - 2)
            t.true(tail > 3, `the last of ${text}: ${tail} dB`)
          }
        }
        stream.close()
        t.deepEqual(stream.errors, [])
      }
    }
  })

  test(`streams of any length at another rate: ${name(codec)}`, async (t) => {
    const [sampleRate] = codec.rates
    const config = { ...codec.config, sampleRate, numberOfChannels: 1 }
    const stream = new RoundTrip(config)
    for (const inputRate of [8000, 44100, 96000]) {
      const lengths = [1, 2, 7, 20, 100, 400]
      for (let frames = 1000; frames < 5000; frames += 131) lengths.push(frames)
      for (const [seed, frames] of lengths.entries()) {
        const pieces = shuffled(frames, seed + 1).map((size) => ({
          frames: size,
          sampleRate: inputRate,
          numberOfChannels: 1,
        }))
        const result = await stream.segment(pieces, 0)
        check(t, codec, config, pieces, 0, result)
        const rate = result.decoded.sampleRate
        const length = Math.floor((frames * rate) / inputRate)
        if (length < 2000) continue
        const [samples] = result.decoded.channels
        const [early, exact, late] = [-1, 0, 1].map((shift) =>
          quality(samples, rate, codec.delay + shift, 200, length - 200),
        )
        const text = `${frames} samples at ${inputRate} Hz: ${early}, ${exact}, ${late} dB`
        t.true(exact > (codec.quality ?? 40) && exact >= Math.max(early, late), text)
      }
    }
    stream.close()
    t.deepEqual(stream.errors, [])
  })

  test(`input that changes in the middle: ${name(codec)}`, async (t) => {
    const [sampleRate] = codec.rates
    const config = { ...codec.config, sampleRate, numberOfChannels: 2 }
    const stream = new RoundTrip(config)
    const formats: AudioSampleFormat[] = ['u8', 's16', 's32', 'f32', 'u8-planar', 's16-planar', 's32-planar']
    for (const lengths of [
      [1, 1, 1, 1, 1, 1, 1],
      [3000, 1, 700, 2, 1500, 30, 1000],
      [960, 1024, 1152, 1536, 576, 512, 4096],
    ]) {
      const pieces = formats.map((format, i) => ({
        format,
        frames: lengths[i],
        sampleRate: [sampleRate, 44100, 8000][i % 3],
        numberOfChannels: 1 + (i % 2),
      }))
      check(t, codec, config, pieces, 0, await stream.segment(pieces, 0))
    }
    stream.close()
    t.deepEqual(stream.errors, [])
  })
}

test('mono and stereo input keep their level', async (t) => {
  // Floats have room above full scale, integers do not; both have to come out alike
  for (const codec of ['pcm-f32', 'pcm-s16']) {
    for (const [from, to] of [
      [1, 2],
      [2, 1],
    ]) {
      const config = { codec, sampleRate: 48000, numberOfChannels: to }
      const { chunks, decoded } = await new RoundTrip(config).segment(
        [{ frames: 4800, sampleRate: 48000, numberOfChannels: from }],
        0,
      )
      t.true(chunks.length > 0)
      for (const samples of decoded.channels) {
        t.true(quality(samples, 48000, 0, 0, 4800) > 60, `${codec} from ${from} to ${to} channels`)
      }
    }
  }
})

test('timestamps with gaps and overlaps: chunks go on from the first one, as in Chrome', async (t) => {
  for (const codec of ['opus', 'mp4a.40.2', 'mp3', 'vorbis', 'flac', 'pcm-s16']) {
    const chunks: EncodedAudioChunk[] = []
    const encoder = new AudioEncoder({
      output: (chunk) => chunks.push(chunk),
      error: (error) => t.fail(error.message),
    })
    encoder.configure({ codec, sampleRate: 48000, numberOfChannels: 1 })
    for (const timestamp of [70_000, 90_000, 2_000_000, 100_000, 0, 120_000]) {
      const data = pieceOfSound({ frames: 960, sampleRate: 48000, numberOfChannels: 1 }, 0, timestamp)
      encoder.encode(data)
      data.close()
    }
    await encoder.flush()
    encoder.close()
    t.is(chunks[0].timestamp, 70_000, codec)
    for (const [i, chunk] of chunks.entries()) {
      const next = chunks[i + 1]
      if (next) t.true(Math.abs(chunk.timestamp + chunk.duration! - next.timestamp) <= 1, `${codec} chunk ${i}`)
    }
  }
})

test('a decoder gives the start of a stream the same way after every flush', async (t) => {
  const signal = (frame: number) => sound(frame / 48000)
  for (const config of [
    { codec: 'opus' },
    { codec: 'mp4a.40.2' },
    { codec: 'mp3' },
    { codec: 'vorbis' },
    { codec: 'flac' },
    { codec: 'pcm-s16' },
  ]) {
    const { chunks, decoderConfig } = await encodeAll({ ...config, sampleRate: 48000, numberOfChannels: 1 }, signal, {
      frames: 24_000,
    })
    // An Info frame, as LAME writes it into files, tells the encoder delay
    if (config.codec === 'mp3') chunks.unshift(infoFrame(chunks[0]))
    const first = await decodeAll(decoderConfig, chunks)
    t.is(first.outputs[0].timestamp, 0)

    const outputs: AudioData[] = []
    const decoder = new AudioDecoder({ output: (data) => outputs.push(data), error: (error) => t.fail(error.message) })
    decoder.configure(decoderConfig)
    for (let pass = 0; pass < 3; pass++) {
      for (const chunk of chunks) decoder.decode(chunk)
      await decoder.flush()
      const again = collectAudio(outputs.splice(0))
      t.deepEqual(again.outputs, first.outputs, `${config.codec}, pass ${pass}`)
      const difference = first.channels[0].reduce(
        (most, value, i) => Math.max(most, Math.abs(value - again.channels[0][i])),
        0,
      )
      // AAC decoders make up noise, which is new every time
      t.true(difference <= (config.codec === 'mp4a.40.2' ? 0.02 : 0), `${config.codec}: ${difference}`)
    }
    // From the middle on the audio starts with the first chunk too, as in Chrome
    for (const chunk of chunks.slice(3)) decoder.decode(chunk)
    await decoder.flush()
    t.is(outputs[0].timestamp, chunks[3].timestamp, config.codec)
    for (const data of outputs) data.close()
    decoder.close()
  }
})

/** An MP3 frame with a LAME header and no audio, one frame before `first` */
function infoFrame(first: EncodedAudioChunk): EncodedAudioChunk {
  const data = chunkBytes(first).fill(0, 4)
  // MPEG-1 mono: the header follows 17 bytes of side information
  data.set(Buffer.from('Info'), 4 + 17)
  data.set([0, 0, 0, 0], 4 + 17 + 4)
  data.set(Buffer.from('LAME3.100'), 4 + 17 + 8)
  // Delay of 576 samples and padding of 1000, 12 bits each
  data.set([0x24, 0x03, 0xe8], 4 + 17 + 8 + 21)
  return new EncodedAudioChunk({ type: 'key', timestamp: 0, duration: 24000, data })
}

test('Opus: decoding on after a flush loses nothing', async (t) => {
  const config = { codec: 'opus', sampleRate: 48000, numberOfChannels: 1 }
  const { chunks, decoderConfig } = await encodeAll(config, (frame) => sound(frame / 48000), { frames: 9600 })
  const outputs: AudioData[] = []
  const decoder = new AudioDecoder({ output: (data) => outputs.push(data), error: (error) => t.fail(error.message) })
  decoder.configure(decoderConfig)
  for (const chunk of chunks) {
    decoder.decode(chunk)
    await decoder.flush()
  }
  decoder.close()
  t.deepEqual(
    outputs.map((data) => [data.timestamp, data.numberOfFrames]),
    chunks.map((chunk, i) => [chunk.timestamp, i === 0 ? 648 : 960]),
  )
  for (const data of outputs) data.close()
})

const testOpusRestart = hasOpusPrediction() ? test : test.failing
testOpusRestart('Opus: a decoder can start with the first packet after a flush', async (t) => {
  // A click after silence, which the decoder knows nothing about
  const click = (frame: number) => (frame === 0 ? 1 : 0)
  for (const frameDuration of [2500, 20000, 60000]) {
    const config = { codec: 'opus', sampleRate: 48000, numberOfChannels: 1, bitrate: 128000, opus: { frameDuration } }
    const segments: EncodedAudioChunk[][] = []
    const encoder = new AudioEncoder({
      output: (chunk) => segments.at(-1)!.push(chunk),
      error: (error) => t.fail(error.message),
    })
    encoder.configure(config)
    for (let segment = 0; segment < 3; segment++) {
      segments.push([])
      const data = audioData(click, { ...config, frames: 12000, timestamp: segment * 1_000_000 })
      encoder.encode(data)
      data.close()
      await encoder.flush()
    }
    encoder.close()
    const decoderConfig = { codec: 'opus', sampleRate: 48000, numberOfChannels: 1 }
    const together = await decodeAll(decoderConfig, segments.flat())
    for (const [name, decoded] of [
      ['all segments', together],
      ['the second one', await decodeAll(decoderConfig, segments[1])],
      ['the third one', await decodeAll(decoderConfig, segments[2])],
    ] as const) {
      const peak = decoded.channels[0].reduce((most, sample) => Math.max(most, Math.abs(sample)), 0)
      t.true(peak > 0.5 && peak < 1.2, `${name} in packets of ${frameDuration / 1000} ms: a peak of ${peak}`)
    }
  }
})

// Alone, because it measures the memory of the process
test.serial('held audio needs little more memory than its samples', async (t) => {
  // 2.5 ms of a codec whose decoder makes room for 120 ms at a time
  const config = { codec: 'opus', sampleRate: 48000, numberOfChannels: 2, opus: { frameDuration: 2500 } }
  const { chunks, decoderConfig } = await encodeAll(config, (frame) => sound(frame / 48000), { frames: 48000 })
  const outputs: AudioData[] = []
  const decoder = new AudioDecoder({ output: (data) => outputs.push(data), error: (error) => t.fail(error.message) })
  decoder.configure(decoderConfig)
  const before = process.memoryUsage().rss
  for (let pass = 0; pass < 20; pass++) {
    for (const chunk of chunks) decoder.decode(chunk)
    await decoder.flush()
  }
  const held = process.memoryUsage().rss - before
  t.true(outputs.length > 7000)
  // 120 samples of 8 bytes, and the objects around them
  const each = held / outputs.length
  t.true(underAsan || each < 10_000, `${each} bytes for each output of 960`)
  for (const data of outputs) data.close()
  decoder.close()
})

test('tiny inputs add up', async (t) => {
  for (const codec of ['flac', 'opus', 'pcm-s16']) {
    const chunks: EncodedAudioChunk[] = []
    const encoder = new AudioEncoder({
      output: (chunk) => chunks.push(chunk),
      error: (error) => t.fail(error.message),
    })
    encoder.configure({ codec, sampleRate: 48000, numberOfChannels: 1 })
    for (let i = 0; i < 4800; i++) {
      const data = audioData((frame) => sound(frame / 48000), {
        sampleRate: 48000,
        numberOfChannels: 1,
        start: i,
        frames: 1,
        timestamp: Math.round((i * 1_000_000) / 48000),
      })
      encoder.encode(data)
      data.close()
    }
    await encoder.flush()
    encoder.close()
    const last = chunks.at(-1)!
    const end = last.timestamp + last.duration!
    t.true(codec === 'opus' ? end === 120_000 : Math.abs(end - 100_000) <= 1, `${codec} ends at ${end}`)
  }
})

/** FFmpeg's ALAC encoder has too little room for 3 or more channels with up to 3 samples, and ends the process. */
test('a last chunk with a few samples of every number of channels is lossless too', async (t) => {
  for (const codec of ['alac', 'flac']) {
    for (let numberOfChannels = 1; numberOfChannels <= 8; numberOfChannels++) {
      for (const frames of [1, 2, 3, 4, 7, 15, 16, 17, 33, 4097, 4098, 4099, 4111]) {
        const signal = noise(1, frames)
        const { chunks, decoderConfig } = await encodeAll({ codec, sampleRate: 48000, numberOfChannels }, signal, {
          frames,
        })
        const { channels } = await decodeAll(decoderConfig, chunks)
        const label = `${codec}, ${numberOfChannels} channels, ${frames} samples`
        t.deepEqual(
          channels.map((samples) => samples.length),
          Array(numberOfChannels).fill(frames),
          label,
        )
        const difference = channels.flatMap((samples, c) =>
          [...samples].map((value, i) => Math.abs(value - signal(i, c))),
        )
        // They have 24 bits.
        t.true(Math.max(...difference) < 1.01 / 2 ** 23, `${Math.max(...difference)}: ${label}`)
      }
    }
  }
})

// Loud and quiet samples, up to full scale and with more than 24 bits
const DEEP = Int32Array.from({ length: 30_000 }, (_, i) => Math.trunc(sound(i / 48000) * 2 ** (31 - (i % 24))))
DEEP.set([2 ** 31 - 1, -(2 ** 31), 256, -256, 0])

/** Encodes `parts` one after the other, and gives the bits per sample and the samples that come out. */
async function lossless(
  codec: string,
  parts: { format: AudioSampleFormat; data: Int32Array | Int16Array | Float32Array }[],
) {
  const chunks: EncodedAudioChunk[] = []
  const configs: AudioDecoderConfig[] = []
  const errors: Error[] = []
  const encoder = new AudioEncoder({
    output: (chunk, metadata) => {
      chunks.push(chunk)
      if (metadata?.decoderConfig) configs.push(metadata.decoderConfig as AudioDecoderConfig)
    },
    error: (error) => errors.push(error),
  })
  encoder.configure({ codec, sampleRate: 48000, numberOfChannels: 2 })
  for (const [i, { format, data }] of parts.entries()) {
    const numberOfFrames = DEEP.length / 2
    const timestamp = i * 312_500
    encoder.encode(new AudioData({ format, sampleRate: 48000, numberOfChannels: 2, numberOfFrames, timestamp, data }))
  }
  await encoder.flush()
  encoder.close()
  const outputs: AudioData[] = []
  const decoder = new AudioDecoder({
    output: (data) => outputs.push(data),
    error: (error) => errors.push(error),
  })
  decoder.configure(configs[0])
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush()
  decoder.close()
  if (errors.length > 0) throw errors[0]
  if (configs.length !== 1) throw new Error(`${configs.length} decoder configs`)
  const samples = outputs.flatMap((data) => {
    const part = new Int32Array(data.numberOfFrames * 2)
    data.copyTo(part, { planeIndex: 0, format: 's32' })
    return [...part]
  })
  const description = Buffer.from(configs[0].description as Uint8Array)
  // STREAMINFO of FLAC, and the last 24 bytes of the magic cookie of ALAC
  const bits = codec === 'flac' ? ((description.readUInt32BE(8 + 10) >> 4) & 31) + 1 : description.at(-24 + 5)
  return { bits, samples }
}

for (const codec of ['flac', 'alac']) {
  test(`${codec}: 24 bits of s32 and f32 input come back, and s16 stays s16`, async (t) => {
    const deep = DEEP.map((value) => value & ~255)
    const flat = DEEP.map((value) => value & ~65535)
    const s32 = { format: 's32' as const, data: DEEP }
    const f32 = { format: 'f32' as const, data: Float32Array.from(deep, (value) => value / 2 ** 31) }
    const s16 = { format: 's16' as const, data: Int16Array.from(DEEP, (value) => value >> 16) }
    for (const { parts, bits, expected } of [
      { parts: [s32], bits: 24, expected: deep },
      { parts: [f32], bits: 24, expected: deep },
      { parts: [s16], bits: 16, expected: flat },
      // The first input decides for the stream
      { parts: [s32, s16], bits: 24, expected: [...deep, ...flat] },
    ]) {
      const label = parts.map(({ format }) => format).join(', ')
      const found = await lossless(codec, parts)
      t.is(found.bits, bits, label)
      t.is(found.samples.length, expected.length, label)
      const wrong = found.samples.findIndex((value, i) => value !== expected[i])
      t.is(wrong, -1, `${label}: sample ${wrong} is ${found.samples[wrong]}, not ${expected[wrong]}`)
    }
    t.is((await lossless(codec, [s16, s32])).bits, 16)
  })
}
