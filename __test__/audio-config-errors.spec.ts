/**
 * A config that cannot work names the option at fault and what it may be, and audio at rates that
 * no config may have is refused.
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

/** What configure() reports, whether it throws or calls the error callback. */
async function refusal(kind: typeof AudioEncoder | typeof AudioDecoder, config: object): Promise<string> {
  const errors: DOMException[] = []
  const codec = new kind({ output: () => {}, error: (error) => errors.push(error) })
  try {
    codec.configure(config as AudioEncoderConfig & AudioDecoderConfig)
    await codec.flush()
  } catch (error) {
    if (error instanceof TypeError) {
      codec.close()
      return `TypeError: ${error.message}`
    }
  }
  if (codec.state !== 'closed') codec.close()
  return errors.length === 1 ? `${errors[0].name}: ${errors[0].message}` : `${errors.length} errors`
}

const LAYOUT = { sampleRate: 48000, numberOfChannels: 2 }

test('AudioEncoder: a refused config names the option and its values', async (t) => {
  for (const [config, message] of [
    [
      { codec: 'mp3', sampleRate: 96000 },
      /^NotSupportedError: sampleRate must be 8000, .* or 48000 for MP3, not 96000$/,
    ],
    [
      { codec: 'mp4a.40.2', sampleRate: 50000 },
      /^NotSupportedError: sampleRate must be 7350, .* or 96000 for AAC, not/,
    ],
    [
      { codec: 'vorbis', sampleRate: 384000 },
      /^NotSupportedError: sampleRate must be at most \d+ for Vorbis, not 384000$/,
    ],
    [{ codec: 'opus', sampleRate: 1000 }, /^NotSupportedError: sampleRate must be 3000 to 768000, not 1000$/],
    [{ codec: 'mp3', numberOfChannels: 6 }, /^NotSupportedError: numberOfChannels must be 1 or 2 for MP3, not 6$/],
    [{ codec: 'opus', numberOfChannels: 9 }, /^NotSupportedError: numberOfChannels must be 1 to 8 for Opus, not 9$/],
    [{ codec: 'flac', numberOfChannels: 9 }, /^NotSupportedError: numberOfChannels must be 1 to 8 for FLAC, not 9$/],
    [{ codec: 'ac-3', numberOfChannels: 7 }, /^NotSupportedError: numberOfChannels must be 1 to 6 for AC-3, not 7$/],
    [{ codec: 'pcm-s16', numberOfChannels: 33 }, /^NotSupportedError: numberOfChannels must be at most 32, not 33$/],
    [
      { codec: 'mp4a.40.2', numberOfChannels: 7, aac: { format: 'adts' } },
      /^NotSupportedError: numberOfChannels must be 1 to 6 or 8 for aac.format 'adts', not 7$/,
    ],
    [{ codec: 'mp4a.40.2', bitrate: 1 }, /^NotSupportedError: bitrate must be at least \d+ for AAC with .*, not 1$/],
    [
      { codec: 'vorbis', bitrate: 1e6 },
      /^NotSupportedError: bitrate must be at most \d+ for Vorbis with .*, not 1000000$/,
    ],
    [
      { codec: 'ac-3', numberOfChannels: 6, bitrate: 32000 },
      /^NotSupportedError: bitrate must be at least 64000 for AC-3/,
    ],
    [{ codec: 'opus', bitrate: 100 }, /^TypeError: bitrate must be at least 500 for Opus$/],
    [{ codec: 'flac', bitrateMode: 'constant' }, /^NotSupportedError: bitrateMode must be 'variable' for FLAC$/],
    [
      { codec: 'opus', opus: { frameDuration: 3000 } },
      /^TypeError: opus.frameDuration must be a multiple of 2500 from 2500/,
    ],
    [
      { codec: 'opus', numberOfChannels: 6, opus: { frameDuration: 7500 } },
      /^NotSupportedError: opus.frameDuration must be one of 2500, 5000, .* for more than 2 channels, not 7500$/,
    ],
  ] as const) {
    t.regex(await refusal(AudioEncoder, { ...LAYOUT, ...config }), message, JSON.stringify(config))
  }
})

test('AudioEncoder: the limit in the message works', async (t) => {
  for (const config of [
    { codec: 'mp4a.40.2', bitrate: 1 },
    { codec: 'vorbis', bitrate: 1e6 },
    { codec: 'vorbis', bitrate: 600 },
    { codec: 'vorbis', bitrate: 1e6, bitrateMode: 'constant', numberOfChannels: 1, sampleRate: 8000 },
  ] as const) {
    const limit = /bitrate must be at (?:least|most) (\d+)/.exec(await refusal(AudioEncoder, { ...LAYOUT, ...config }))
    if (!limit) return t.fail(JSON.stringify(config))
    const { supported } = await AudioEncoder.isConfigSupported({ ...LAYOUT, ...config, bitrate: Number(limit[1]) })
    t.true(supported, `${JSON.stringify(config)}: ${limit[1]}`)
  }
})

test('AudioDecoder: a refused config names the option and its values', async (t) => {
  const description = new Uint8Array(20).fill(7)
  for (const [config, message] of [
    [{ codec: 'vorbis', description }, /^NotSupportedError: description is not the three Vorbis headers/],
    [{ codec: 'flac', description }, /^NotSupportedError: description is not the bytes 'fLaC'/],
    [{ codec: 'alac', description }, /^NotSupportedError: description is not an ALAC magic cookie/],
    [{ codec: 'opus', description }, /^NotSupportedError: description is not an Opus identification header$/],
    [{ codec: 'mp4a.40.2', description }, /^NotSupportedError: description is not an AudioSpecificConfig/],
    [{ codec: 'vorbis' }, /^NotSupportedError: description is required for Vorbis$/],
    [{ codec: 'alac' }, /^NotSupportedError: description is required for ALAC$/],
    [{ codec: 'opus', numberOfChannels: 3 }, /^NotSupportedError: description is required for Opus with more than 2/],
    [
      { codec: 'mp4a.40.2', sampleRate: 768000 },
      /^NotSupportedError: sampleRate must be at most \d+ for AAC, not 768000$/,
    ],
  ] as const) {
    t.regex(await refusal(AudioDecoder, { ...LAYOUT, ...config }), message, JSON.stringify(config))
  }
})

test('AudioDecoder: isConfigSupported knows the rates that the decoder refuses', async (t) => {
  const supported = async (sampleRate: number) =>
    (await AudioDecoder.isConfigSupported({ codec: 'mp4a.40.2', numberOfChannels: 2, sampleRate })).supported
  t.true(await supported(48000))
  t.false(await supported(768000))
})

/** A FLAC frame of 1000 silent samples, with this sample rate in its header, and what it needs to decode. */
function flacAtRate(sampleRate: number) {
  const crc = (bytes: number[], polynomial: number, width: number) => {
    let value = 0
    for (const byte of bytes) {
      value ^= byte << (width - 8)
      for (let bit = 0; bit < 8; bit++) {
        value = value & (1 << (width - 1)) ? (value << 1) ^ polynomial : value << 1
        value &= 2 ** width - 1
      }
    }
    return value
  }
  const frame = [0xff, 0xf8, 0x7d, 0x08, 0, 999 >> 8, 999 & 255, sampleRate >> 8, sampleRate & 255]
  frame.push(crc(frame, 7, 8), 0, 0, 0)
  const check = crc(frame, 0x8005, 16)
  const info = Buffer.alloc(34)
  info.writeUInt16BE(16, 0)
  info.writeUInt16BE(65535, 2)
  info.writeUInt32BE(((48000 << 12) | (15 << 4)) >>> 0, 10)
  return {
    data: Uint8Array.from([...frame, check >> 8, check & 255]),
    description: Buffer.concat([Buffer.from('fLaC'), Buffer.from([0x80, 0, 0, 34]), info]),
  }
}

test('AudioDecoder: a stream that jumps to an absurd rate is an error', async (t) => {
  for (const [sampleRate, rates] of [
    [44100, [44100]],
    [1, []],
  ] as const) {
    const errors: DOMException[] = []
    const output: number[] = []
    const decoder = new AudioDecoder({
      output: (data) => {
        output.push(data.sampleRate)
        data.close()
      },
      error: (error) => errors.push(error),
    })
    const { data, description } = flacAtRate(sampleRate)
    decoder.configure({ codec: 'flac', sampleRate: 48000, numberOfChannels: 1, description })
    decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: 0, data }))
    await decoder.flush().catch(() => {})
    t.deepEqual(output, [...rates])
    t.deepEqual(
      errors.map((error) => error.name),
      rates.length ? [] : ['EncodingError'],
    )
    if (errors.length) t.regex(errors[0].message, /sample rate of 1 Hz, not 3000 to 768000/)
  }
})

test('AudioEncoder: audio at an absurd rate is an error', async (t) => {
  for (const sampleRate of [1, 1e6]) {
    const errors: DOMException[] = []
    let chunks = 0
    const encoder = new AudioEncoder({ output: () => chunks++, error: (error) => errors.push(error) })
    encoder.configure({ codec: 'opus', ...LAYOUT })
    const data = new Uint8Array(1000)
    encoder.encode(
      new AudioData({ format: 'u8', sampleRate, numberOfChannels: 1, numberOfFrames: 1000, timestamp: 0, data }),
    )
    await t.throwsAsync(encoder.flush(), { name: 'EncodingError' })
    t.is(chunks, 0)
    t.is(errors.length, 1)
    t.regex(errors[0].message, /sampleRate/)
  }
})
