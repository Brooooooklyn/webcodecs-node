/**
 * VideoDecoder.isConfigSupported() answers what configure() does.
 */

import test from 'ava'
import type { ExecutionContext } from 'ava'

import { EncodedVideoChunk, VideoDecoder } from '../index.js'
import type { VideoDecoderConfig } from '../index.js'
import {
  chunkData,
  collectingDecoder,
  encodeVideo,
  videoCodecs,
  withoutVui,
  decodeVideo,
  readVideo,
} from './helpers/video-chunks.js'

/** What configure() makes of a config: a decoder that works, or the name of the error. */
async function configure(config: VideoDecoderConfig): Promise<string> {
  let reported: Error | undefined
  const decoder = new VideoDecoder({
    output: (frame) => frame.close(),
    error: (e) => (reported = e),
  })
  try {
    decoder.configure(config)
  } catch (e) {
    return `throws ${(e as Error).name}`
  }
  await decoder.flush().catch(() => {})
  const state = decoder.state
  if (state !== 'closed') decoder.close()
  return reported ? `${reported.name}, ${state}` : state
}

async function isSupported(config: VideoDecoderConfig): Promise<string> {
  try {
    return String((await VideoDecoder.isConfigSupported(config)).supported)
  } catch (e) {
    return `rejects ${(e as Error).name}`
  }
}

const invalid: [string, VideoDecoderConfig][] = [
  ['no codec', {} as VideoDecoderConfig],
  ['an empty codec', { codec: '' }],
  ['codedWidth without codedHeight', { codec: 'vp8', codedWidth: 64 }],
  ['codedHeight without codedWidth', { codec: 'vp8', codedHeight: 64 }],
  ['a zero codedHeight', { codec: 'vp8', codedWidth: 64, codedHeight: 0 }],
  ['displayAspectWidth without displayAspectHeight', { codec: 'vp8', displayAspectWidth: 4 }],
  ['displayAspectHeight without displayAspectWidth', { codec: 'vp8', displayAspectHeight: 3 }],
  ['a zero displayAspectHeight', { codec: 'vp8', displayAspectWidth: 4, displayAspectHeight: 0 }],
  // Validity comes first: this one is not supported either.
  ['half a size of an unknown codec', { codec: 'bogus', codedWidth: 64 }],
]

for (const [name, config] of invalid) {
  test(`a config with ${name} is a TypeError`, async (t) => {
    t.is(await isSupported(config), 'rejects TypeError')
    t.is(await configure(config), 'throws TypeError')
  })
}

const unsupported: VideoDecoderConfig[] = [
  'bogus',
  'VP8',
  'vp8 ',
  'vp08.00.10.08',
  // Truncated or with fields that do not exist
  'avc1.42001',
  'avc1.42001E.1',
  'avc1.FF000b',
  'hvc1.1.6',
  'hev1.1.6.93.B0',
  'vp09.00.10',
  'vp09.04.10.08',
  'vp09.00.12.08',
  'vp09.00.10.09',
  'av01.0.04M',
  'av01.3.04M.08',
  'av01.9.99M.08',
  'av01.0.04M.09',
  // Screen content coding and multiview HEVC, which no software decoder here can do
  'hvc1.9.200.L93.B0',
  'hvc1.6.40.L93.B0',
].map((codec) => ({ codec }))
unsupported.push(
  { codec: 'avc1.42001E', description: new Uint8Array([9, 9, 9]) },
  { codec: 'hvc1.1.6.L93.B0', description: new Uint8Array(23) },
  { codec: 'vp09.00.10.08', codedWidth: 32768, codedHeight: 16 },
  { codec: 'vp09.00.10.08', codedWidth: 32767, codedHeight: 32767 },
)

for (const config of unsupported) {
  const { description, ...shown } = config
  test(`${JSON.stringify(shown)}${description ? ' with a broken description' : ''} is not supported`, async (t) => {
    t.is(await isSupported(config), 'false')
    t.is(await configure(config), 'NotSupportedError, closed')
  })
}

for (const codec of [
  'avc1.42001E',
  'avc3.64001F',
  'avc1.6E001E', // 10 bit
  'avc1.7A001E', // 4:2:2
  'avc1.F4001E', // 4:4:4
  'hvc1.1.6.L93.B0',
  'hev1.2.4.H150',
  'hvc1.4.10.L93.B0',
  'vp8',
  'vp09.00.10.08',
  'vp09.01.10.08.03',
  'vp09.02.10.10.01.09.16.09.01',
  'vp09.03.62.12',
  'av01.0.04M.08',
  'av01.0.31H.10.0.112.09.16.09.0',
  'av01.2.15M.12.0.100',
]) {
  test(`${codec} is supported`, async (t) => {
    t.is(await isSupported({ codec }), 'true')
    t.is(await configure({ codec }), 'configured')
  })
}

test('hardware that is not there does not make a config unsupported', async (t) => {
  for (const { codec } of Object.values(videoCodecs)) {
    const config = { codec, hardwareAcceleration: 'prefer-hardware' } as const
    t.is(await isSupported(config), 'true')
    t.is(await configure(config), 'configured')
  }
})

/**
 * Decodes with prefer-hardware. The decoder of the Macs of CI, which are virtual machines, sometimes
 * refuses a valid picture ("vt decoder cb: output image buffer is null: -12909"). Software takes over for
 * the first picture. For a later one it is an error, as in Chrome, and the application has to decode again.
 */
async function decodeOnHardware(t: ExecutionContext, { config, chunks }: Parameters<typeof decodeVideo>[0]) {
  const video = { config: { ...config, hardwareAcceleration: 'prefer-hardware' as const }, chunks }
  for (let attempt = 1; ; attempt++) {
    try {
      return await decodeVideo(video)
    } catch (error) {
      // AVERROR_UNKNOWN, what FFmpeg makes of it
      const refused = process.platform === 'darwin' && String(error).includes('FFmpeg error -1313558101')
      if (!refused || attempt === 3) throw error
      t.log(`Attempt ${attempt}: ${String(error)}`)
    }
  }
}

for (const [name, codec] of Object.entries(videoCodecs)) {
  test(`${name}: prefer-hardware decodes, on hardware or not`, async (t) => {
    const { config, chunks } = await encodeVideo(codec, 12)
    for (const count of [12, 3]) {
      const video = { config, chunks: chunks.slice(0, count) }
      const frames = await decodeOnHardware(t, video)
      t.deepEqual(
        frames.map((frame) => frame.timestamp),
        video.chunks.map((chunk) => chunk.timestamp),
      )
      for (const frame of frames) frame.close()
    }
  })
}

test('a detached description is a TypeError', async (t) => {
  const { config } = await encodeVideo(videoCodecs.h264, 1)
  const description = Uint8Array.from(config.description as Uint8Array)
  structuredClone(description.buffer, { transfer: [description.buffer] })
  t.is(await isSupported({ ...config, description }), 'rejects TypeError')
  t.is(await configure({ ...config, description }), 'throws TypeError')
})

test('isConfigSupported() returns the config it understood', async (t) => {
  const { config } = await readVideo('small_buck_bunny.mp4', 1)
  const description = withoutVui(config.description as Uint8Array)
  const input = {
    codec: config.codec,
    description,
    codedWidth: 1920,
    codedHeight: 1080,
    optimizeForLatency: true,
    unknown: 1,
  }
  const result = await VideoDecoder.isConfigSupported(input)
  t.true(result.supported)
  const copy = result.config.description as Uint8Array
  t.deepEqual(new Uint8Array(copy), description)
  t.not(copy.buffer, description.buffer)
  t.false('unknown' in result.config)
  t.is(result.config.codedWidth, 1920)
  t.is(result.config.optimizeForLatency, true)
})

for (const name of ['vp8', 'vp9', 'av1'] as const) {
  test(`${name}: a first chunk that is no ${name} key frame is a DataError`, async (t) => {
    const video = await encodeVideo(videoCodecs[name], 1)
    const other = await encodeVideo(videoCodecs[name === 'vp8' ? 'vp9' : 'vp8'], 1)
    const { decoder, frames, errors, close } = collectingDecoder()
    decoder.configure(video.config)
    const noise = new Uint8Array(64).fill(0xff)
    for (const data of [chunkData(other.chunks[0]), noise, noise.subarray(0, 1)]) {
      const chunk = new EncodedVideoChunk({ type: 'key', timestamp: 0, data })
      t.throws(() => decoder.decode(chunk), { name: 'DataError' })
    }
    // Nothing happened to the decoder.
    decoder.decode(video.chunks[0])
    await decoder.flush()
    t.deepEqual(errors, [])
    t.is(frames.length, 1)
    close()
  })
}
