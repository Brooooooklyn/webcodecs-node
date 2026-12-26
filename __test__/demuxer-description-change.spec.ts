/**
 * MP4 tracks with several sample descriptions. The decoder config of a demuxer has only the first,
 * so the chunks have to bring what the others say.
 */

import test from 'ava'

import {
  EncodedVideoChunk,
  Mp4Demuxer,
  Mp4Muxer,
  VideoDecoder,
  type HardwareAcceleration,
  type VideoDecoderConfig,
  type VideoEncoderConfig,
} from '../index.js'
import { chunkData, demuxAll } from './helpers/containers.js'
import { encodeMovingFrames, FRAME_US, planarSamples, samplePsnr } from './helpers/encode.js'
import { silentAvcc } from './helpers/h264-stream.js'

const FRAME = 40_000
const FRAMES = 5
/** A first part, one of another size, and the first size again. */
const PARTS = [
  { width: 160, height: 96 },
  { width: 96, height: 64 },
  { width: 160, height: 96 },
]

interface Part {
  config: VideoDecoderConfig
  chunks: { type: 'key' | 'delta'; timestamp: number; data: Uint8Array }[]
}

async function encodeParts(
  config: Omit<VideoEncoderConfig, 'width' | 'height'>,
  hardware: HardwareAcceleration[] = [],
): Promise<Part[]> {
  const parts: Part[] = []
  for (const [index, size] of PARTS.entries()) {
    const encoderConfig: VideoEncoderConfig = { bitrate: 2_000_000, ...config, ...size }
    encoderConfig.hardwareAcceleration = hardware[index]
    const { outputs } = await encodeMovingFrames(encoderConfig, FRAMES, (i) => ({ keyFrame: i % 3 === 0 }))
    const chunks = outputs.map(({ type, data, timestamp }) => {
      const frame = index * FRAMES + Math.round(timestamp / FRAME_US)
      return { type, data, timestamp: frame * FRAME }
    })
    parts.push({ config: outputs[0].metadata!.decoderConfig as VideoDecoderConfig, chunks })
  }
  return parts
}

function mux(parts: Part[]): Uint8Array {
  const muxer = new Mp4Muxer()
  const [{ config }] = parts
  // 'hvc1' would promise that all chunks go with the first description
  const sampleEntry = config.codec.startsWith('hvc1') ? ('hev1' as const) : undefined
  muxer.addVideoTrack({ codec: config.codec, ...PARTS[0], framerate: 25, sampleEntry })
  for (const { config, chunks } of parts) {
    for (const [i, chunk] of chunks.entries()) {
      muxer.addVideoChunk(new EncodedVideoChunk(chunk), i === 0 ? { decoderConfig: config } : undefined)
    }
  }
  const file = muxer.finalize()
  muxer.close()
  return file
}

interface Picture {
  timestamp: number
  width: number
  height: number
  data: Uint8Array
}

async function decode(config: VideoDecoderConfig, chunks: EncodedVideoChunk[]): Promise<Picture[]> {
  const pictures: Promise<Picture>[] = []
  let failure: Error | undefined
  const decoder = new VideoDecoder({
    output: (frame) => {
      const { timestamp, codedWidth: width, codedHeight: height } = frame
      const data = new Uint8Array(frame.allocationSize())
      pictures.push(frame.copyTo(data).then(() => ({ timestamp, width, height, data })))
      frame.close()
    },
    error: (error) => (failure = error),
  })
  decoder.configure({ hardwareAcceleration: 'prefer-software', ...config })
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush().catch((error) => (failure ??= error))
  if (decoder.state !== 'closed') decoder.close()
  if (failure) throw failure
  return Promise.all(pictures)
}

/** What another decoder than ours sees of a chunk. */
const copyOf = (chunk: EncodedVideoChunk) =>
  new EncodedVideoChunk({ type: chunk.type, timestamp: chunk.timestamp, data: chunkData(chunk) })

/** Change a stream to lengths of 2 bytes. */
function withShortLengths({ config, chunks }: Part, lengthSizeAt: number): Part {
  const description = new Uint8Array(config.description as Uint8Array)
  description[lengthSizeAt] = (description[lengthSizeAt] & ~3) | 1
  const shorten = (data: Uint8Array) => {
    const nals: Uint8Array[] = []
    for (let at = 0; at < data.length;) {
      const end = at + 4 + Buffer.from(data).readUInt32BE(at)
      nals.push(data.subarray(at + 2, end))
      at = end
    }
    return new Uint8Array(Buffer.concat(nals))
  }
  return {
    config: { ...config, description },
    chunks: chunks.map((chunk) => ({ ...chunk, data: shorten(chunk.data) })),
  }
}

const CODECS = {
  'H.264': { codec: 'avc1.64001E', avc: { format: 'avc' as const }, lengthSizeAt: 4 },
  HEVC: { codec: 'hvc1.1.6.L93.B0', hevc: { format: 'hevc' as const }, lengthSizeAt: 21 },
  AV1: { codec: 'av01.0.04M.08', lengthSizeAt: undefined },
}

for (const [name, { lengthSizeAt, ...encoderConfig }] of Object.entries(CODECS)) {
  for (const short of lengthSizeAt === undefined ? [undefined] : [undefined, 0, 1]) {
    const title = short === undefined ? '' : `, lengths of 2 bytes in part ${short + 1}`
    test(`${name}: every part of a track with several descriptions decodes${title}`, async (t) => {
      const parts = await encodeParts(encoderConfig)
      if (short !== undefined) parts[short] = withShortLengths(parts[short], lengthSizeAt!)
      const demuxer = new Mp4Demuxer({ error: (error) => t.fail(error.message) })
      await demuxer.loadBuffer(mux(parts))
      const config = demuxer.videoDecoderConfig!

      const check = (pictures: Picture[], first: number, label: string) => {
        t.deepEqual(
          pictures.map(({ timestamp }) => timestamp),
          Array.from({ length: PARTS.length * FRAMES - first }, (_, i) => (first + i) * FRAME),
          label,
        )
        for (const [i, { width, height, data }] of pictures.entries()) {
          const index = first + i
          const size = PARTS[Math.floor(index / FRAMES)]
          t.deepEqual({ width, height }, size, `${label}: size of frame ${index}`)
          const psnr = samplePsnr(data, planarSamples('I420', width, height, index % FRAMES), 8)
          t.true(psnr > 28, `${label}: PSNR of frame ${index} is ${psnr}`)
        }
      }
      const read = async () => {
        const chunks: EncodedVideoChunk[] = []
        for await (const { videoChunk } of demuxer) if (videoChunk) chunks.push(videoChunk)
        return chunks
      }

      const chunks = await read()
      check(await decode(config, chunks), 0, 'the file')
      check(await decode(config, chunks.map(copyOf)), 0, 'copies of the chunks')
      // A new decoder has to start with the second part, then with the first
      for (const first of [FRAMES + 3, 3, 0]) {
        demuxer.seek(first * FRAME)
        check(await decode(config, (await read()).map(copyOf)), first, `from frame ${first}`)
      }
      demuxer.close()

      const muxer = new Mp4Muxer()
      const sampleEntry = name === 'HEVC' ? ('hev1' as const) : undefined
      muxer.addVideoTrack({ ...PARTS[0], ...config, framerate: 25, sampleEntry })
      for (const chunk of chunks) muxer.addVideoChunk(chunk)
      const again = await demuxAll(Mp4Demuxer, muxer.finalize())
      muxer.close()
      check(await decode(again.videoConfig!, again.video.map(copyOf)), 0, 'the file, remuxed')
    })
  }
}

// VideoToolbox reorders pictures, and nothing promises that its description says how far. x264 does not
// reorder any and says so. Elsewhere all of this is x264.
for (const hardware of [
  ['prefer-software', 'prefer-hardware', 'prefer-software'],
  ['prefer-hardware', 'prefer-software', 'prefer-hardware'],
] as const) {
  test(`H.264: parts from ${hardware.join(', ')} encoders fit into one track`, async (t) => {
    const parts = await encodeParts({ codec: 'avc1.64001E' }, [...hardware])
    const { videoConfig, video } = await demuxAll(Mp4Demuxer, mux(parts))
    const pictures = await decode(videoConfig!, video.map(copyOf))
    t.deepEqual(
      pictures.map(({ timestamp }) => timestamp),
      Array.from({ length: PARTS.length * FRAMES }, (_, i) => i * FRAME),
    )
    for (const [index, { data, width, height }] of pictures.entries()) {
      t.deepEqual({ width, height }, PARTS[Math.floor(index / FRAMES)])
      t.true(samplePsnr(data, planarSamples('I420', width, height, index % FRAMES), 8) > 28)
    }
  })
}

test('a part whose description does not say that it reorders pictures', async (t) => {
  const [plain] = await encodeParts({ codec: 'avc1.64001E' })
  const reorder = (order: number[]): Part => ({
    config: { ...plain.config, description: silentAvcc() },
    chunks: order.map((picture, i) => ({
      type: i === 0 ? 'key' : 'delta',
      timestamp: (FRAMES + picture) * FRAME,
      data: Uint8Array.of(0, 0, 0, 2, i === 0 ? 0x65 : 0x41, 0x88),
    })),
  })
  // More chunks than H.264 can reorder, and so few that the next description or the end comes first
  const long = [0, 4, 2, 1, 3, 8, 6, 5, 7, 12, 10, 9, 11, 16, 14, 13, 15, 20, 18, 17, 19, 24, 22, 21, 23]
  for (const order of [[0, 2, 1], [0, 4, 2, 1, 3], long, [0, 1, 2]]) {
    const part = reorder(order)
    const last: Part = {
      config: plain.config,
      chunks: plain.chunks.map((chunk) => ({ ...chunk, timestamp: chunk.timestamp + (FRAMES + 25) * FRAME })),
    }
    for (const parts of [
      [plain, part],
      [plain, part, last],
    ]) {
      const { video } = await demuxAll(Mp4Demuxer, mux(parts))
      t.deepEqual(
        video.map(({ timestamp }) => timestamp),
        parts.flatMap(({ chunks }) => chunks.map(({ timestamp }) => timestamp)),
      )
    }
  }
})

// FFmpeg's demuxer does not count the last two composition offsets, and with a single reordered
// picture there are no others that tell how far its decode times are off
test('a track with one reordered picture has the same times after a remux', async (t) => {
  const config = { codec: 'avc1.64001F', ...PARTS[0], description: silentAvcc() }
  const orders = [
    [0, 1, 2, 3, 4],
    [0, 2, 1, 3, 4],
    [0, 1, 2, 4, 3],
    [0, 2, 1, 4, 3],
  ]
  for (const order of orders) {
    const muxer = new Mp4Muxer()
    muxer.addVideoTrack({ ...config, framerate: 25 })
    for (const [i, picture] of order.entries()) {
      const data = Uint8Array.of(0, 0, 0, 2, i === 0 ? 0x65 : 0x41, 0x88)
      muxer.addVideoChunk(new EncodedVideoChunk({ type: i === 0 ? 'key' : 'delta', timestamp: picture * FRAME, data }))
    }
    const { videoConfig, video } = await demuxAll(Mp4Demuxer, muxer.finalize())
    const expected = order.map((picture) => picture * FRAME)
    t.deepEqual(
      video.map(({ timestamp }) => timestamp),
      expected,
    )
    for (const fragmented of [false, true]) {
      const again = new Mp4Muxer({ fragmented })
      again.addVideoTrack({ ...PARTS[0], ...videoConfig!, framerate: 25 })
      for (const chunk of video) again.addVideoChunk(chunk)
      const remuxed = await demuxAll(Mp4Demuxer, again.finalize())
      t.deepEqual(
        remuxed.video.map(({ timestamp }) => timestamp),
        expected,
        `${order.join()}, ${fragmented ? '' : 'not '}fragmented`,
      )
    }
  }
})

test('the description of a part that was read ahead is not lost by a seek', async (t) => {
  const parts = await encodeParts({ codec: 'avc1.64001E' })
  const demuxer = new Mp4Demuxer({ error: (error) => t.fail(error.message) })
  await demuxer.loadBuffer(mux(parts.slice(0, 2)))
  // The second key frame of the second part. seek() reads it, and the next one drops what was read.
  const first = FRAMES + 3
  demuxer.seek(first * FRAME)
  demuxer.seek(first * FRAME)
  const chunks: EncodedVideoChunk[] = []
  for await (const { videoChunk } of demuxer) if (videoChunk) chunks.push(videoChunk)
  const pictures = await decode(demuxer.videoDecoderConfig!, chunks.map(copyOf))
  demuxer.close()
  t.is(pictures.length, 2)
  for (const [i, { data, width, height }] of pictures.entries()) {
    t.deepEqual({ width, height }, PARTS[1])
    t.true(samplePsnr(data, planarSamples('I420', width, height, 3 + i), 8) > 28)
  }
})

/** An hvcC record with a VPS, an SPS and these PPS. */
function hvcc(pictureSets: number[][]): Uint8Array {
  const header = new Uint8Array(23)
  header.set([1, 1])
  header.set([3, 3], 21) // lengths of 4 bytes, three arrays
  const array = (type: number, sets: number[][]) => [
    type,
    sets.length >> 8,
    sets.length & 0xff,
    ...sets.flatMap((set) => [(set.length + 2) >> 8, (set.length + 2) & 0xff, type << 1, 1, ...set]),
  ]
  return Uint8Array.from([...header, ...array(32, [[7]]), ...array(33, [[7]]), ...array(34, pictureSets)])
}

/** A track of two chunks with one description each. */
function twoDescriptions(second: Uint8Array): Uint8Array {
  const muxer = new Mp4Muxer()
  muxer.addVideoTrack({ codec: 'hev1.1.6.L93.B0', width: 160, height: 96, framerate: 25, sampleEntry: 'hev1' })
  for (const [i, description] of [hvcc([[7]]), second].entries()) {
    const data = Uint8Array.of(0, 0, 0, 3, 38, 1, 9)
    const chunk = new EncodedVideoChunk({ type: 'key', timestamp: i * FRAME, data })
    muxer.addVideoChunk(chunk, { decoderConfig: { description } })
  }
  const file = muxer.finalize()
  muxer.close()
  return file
}

test('parameter sets that a description repeats go into a chunk once', async (t) => {
  // A hundred thousand of them made each chunk that much larger, and took seconds to compare
  const repeated = Array.from({ length: 1000 }, () => [8])
  const { video } = await demuxAll(Mp4Demuxer, twoDescriptions(hvcc(repeated)))
  const [vps, sps, pps] = [32, 33, 34].map((type) => [0, 0, 0, 3, type << 1, 1, type === 34 ? 8 : 7])
  t.deepEqual(Array.from(chunkData(video[1])), [...vps, ...sps, ...pps, 0, 0, 0, 3, 38, 1, 9])
})

test('parameter sets that are too large for every key chunk are an error', async (t) => {
  const large = Array.from({ length: 40 }, (_, i) => Array.from({ length: 2000 }, () => i))
  await t.throwsAsync(demuxAll(Mp4Demuxer, twoDescriptions(hvcc(large))), {
    message: /changes to one with 80254 bytes of parameter sets/,
  })
})
