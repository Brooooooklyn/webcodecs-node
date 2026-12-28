/**
 * How pictures are to be shown (rotation, flip and display aspect ratio), from a decoder config
 * into a file and back, and as other programs write and read it.
 */

import { readFileSync } from 'node:fs'
import { join } from 'node:path'

import test from 'ava'
import {
  ALL_FORMATS,
  BufferSource,
  BufferTarget,
  EncodedPacket,
  EncodedVideoPacketSource,
  Input,
  MkvOutputFormat,
  Mp4OutputFormat,
  Output,
  WebMOutputFormat,
} from 'mediabunny'

import {
  type DemuxerVideoDecoderConfig,
  type EncodedVideoChunk,
  EncodedAudioChunk,
  ImageDecoder,
  MkvDemuxer,
  MkvMuxer,
  Mp4Demuxer,
  Mp4Muxer,
  type VideoColorSpaceInit,
  VideoDecoder,
  type VideoDecoderConfig,
  VideoEncoder,
  type VideoFrame,
  WebMDemuxer,
  WebMMuxer,
} from '../index.js'
import { chunkData, demuxAll, element, findBox, matroska, uintElement } from './helpers/containers.js'
import { h264Stream } from './helpers/h264-stream.js'
import { jpegWithExif, orientationExif } from './helpers/image-orientation.js'
import { encodeVideo, FRAME_DURATION, HEIGHT, WIDTH } from './helpers/media.js'

const fixture = (name: string) => readFileSync(join(import.meta.dirname, 'fixtures', name))

const H264 = 'avc1.42001E'
const mp4 = { Muxer: Mp4Muxer, Demuxer: Mp4Demuxer, Format: Mp4OutputFormat, codec: H264, name: 'avc' }
const webm = { Muxer: WebMMuxer, Demuxer: WebMDemuxer, Format: WebMOutputFormat, codec: 'vp8', name: 'vp8' }
const mkv = { Muxer: MkvMuxer, Demuxer: MkvDemuxer, Format: MkvOutputFormat, codec: H264, name: 'avc' }

const LAYOUTS = [
  { ...mp4, layout: 'MP4', options: {} },
  { ...mp4, layout: 'fast start MP4', options: { fastStart: true } },
  { ...mp4, layout: 'fragmented MP4', options: { fragmented: true } },
  { ...webm, layout: 'WebM', options: {} },
  { ...webm, layout: 'live WebM', options: { live: true } },
  { ...mkv, layout: 'MKV', options: {} },
  { ...mkv, layout: 'live MKV', options: { live: true } },
] as const

const ORIENTATIONS = ([0, 90, 180, 270] as const).flatMap((rotation) => [
  { rotation, flip: false },
  { rotation, flip: true },
])

/** What of a config is not the default */
interface Shown {
  rotation?: number
  flip?: boolean
  displayAspectWidth?: number
  displayAspectHeight?: number
}

function shown({ rotation, flip, displayAspectWidth, displayAspectHeight }: DemuxerVideoDecoderConfig): Shown {
  const all = { rotation, flip, displayAspectWidth, displayAspectHeight }
  return Object.fromEntries(Object.entries(all).filter(([, value]) => value !== undefined))
}

/** The members that a config has for an orientation: none for an upright picture */
const members = ({ rotation, flip }: { rotation: number; flip: boolean }): Shown => ({
  ...(rotation ? { rotation } : {}),
  ...(flip ? { flip } : {}),
})

const aspect = (displayAspectWidth: number, displayAspectHeight: number) => ({
  displayAspectWidth,
  displayAspectHeight,
})

const cache = new Map<string, ReturnType<typeof encodeVideo>>()
/** Two pictures of 160x96 */
function pictures(codec: string) {
  if (!cache.has(codec)) {
    const avc = codec === H264 ? { avc: { format: 'avc' } as const } : {}
    cache.set(codec, encodeVideo({ codec, ...avc }, { timestamps: [0, FRAME_DURATION] }))
  }
  return cache.get(codec)!
}

type AnyMuxer = Mp4Muxer | WebMMuxer | MkvMuxer

/** A file whose first chunk comes with `config`. */
async function mux(muxer: AnyMuxer, codec: string, config: Shown): Promise<Uint8Array> {
  muxer.addVideoTrack({ codec, width: WIDTH, height: HEIGHT })
  for (const { chunk, metadata } of await pictures(codec)) {
    const decoderConfig = metadata?.decoderConfig && { ...metadata.decoderConfig, ...config }
    muxer.addVideoChunk(chunk, { decoderConfig })
  }
  const file = muxer.finalize()
  muxer.close()
  return file
}

interface MediabunnyMetadata {
  rotation?: 0 | 90 | 180 | 270
  flip?: boolean
}

/** The same with another implementation. */
async function muxWithMediabunny(
  { Format, codec, name }: { Format: typeof Mp4OutputFormat | typeof MkvOutputFormat; codec: string; name: string },
  metadata: MediabunnyMetadata,
  config: Shown = {},
): Promise<Uint8Array> {
  const target = new BufferTarget()
  const output = new Output({ format: new Format(), target })
  const source = new EncodedVideoPacketSource(name as 'avc' | 'vp8')
  output.addVideoTrack(source, metadata)
  await output.start()
  for (const [i, { chunk, metadata }] of (await pictures(codec)).entries()) {
    const packet = new EncodedPacket(chunkData(chunk), chunk.type, chunk.timestamp / 1e6, FRAME_DURATION / 1e6)
    const { description, codedWidth, codedHeight, colorSpace } = { ...metadata?.decoderConfig }
    const decoderConfig = { codec, description, codedWidth, codedHeight, colorSpace, ...config }
    await source.add(packet, i === 0 ? { decoderConfig: decoderConfig as globalThis.VideoDecoderConfig } : undefined)
  }
  await output.finalize()
  return new Uint8Array(target.buffer!)
}

/** What another implementation reads. */
async function readWithMediabunny(file: Uint8Array) {
  const input = new Input({ source: new BufferSource(new Uint8Array(file)), formats: ALL_FORMATS })
  const track = (await input.getPrimaryVideoTrack())!
  const { num, den } = await track.getPixelAspectRatio()
  const flip = await track.getFlip()
  return { rotation: await track.getRotation(), flip, pixelAspect: num / den }
}

/** [displayWidth, displayHeight, rotation, flip] of every frame that a decoder makes of the chunks. */
async function decode(config: VideoDecoderConfig, chunks: EncodedVideoChunk[]) {
  const frames: [number, number, number, boolean][] = []
  const decoder = new VideoDecoder({
    output: (frame) => {
      frames.push([frame.displayWidth, frame.displayHeight, frame.rotation, frame.flip])
      frame.close()
    },
    error: (error) => {
      throw error
    },
  })
  decoder.configure(config)
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush()
  decoder.close()
  return frames
}

// ============================================================================
// Rotation and flip
// ============================================================================

for (const { layout, Muxer, Demuxer, options, codec } of LAYOUTS) {
  test(`${layout}: every rotation and flip comes back`, async (t) => {
    for (const orientation of ORIENTATIONS) {
      const label = JSON.stringify(orientation)
      const file = await mux(new Muxer(options), codec, orientation)
      t.deepEqual(await readWithMediabunny(file), { ...orientation, pixelAspect: 1 }, `${label} elsewhere`)

      const { videoConfig, video } = await demuxAll(Demuxer, file)
      t.deepEqual(shown(videoConfig!), members(orientation), label)
      t.true((await VideoDecoder.isConfigSupported(videoConfig!)).supported, label)
      const [width, height] = orientation.rotation % 180 ? [HEIGHT, WIDTH] : [WIDTH, HEIGHT]
      const expected = [width, height, orientation.rotation, orientation.flip]
      t.deepEqual(await decode(videoConfig!, video), [expected, expected], label)
    }
  })
}

for (const container of [mp4, webm, mkv]) {
  test(`${container.Demuxer.name}: every rotation and flip of a file from another program`, async (t) => {
    for (const orientation of ORIENTATIONS) {
      const file = await muxWithMediabunny(container, orientation)
      const { videoConfig } = await demuxAll(container.Demuxer, file)
      t.deepEqual(shown(videoConfig!), members(orientation), JSON.stringify(orientation))
    }
  })
}

test('Muxers round a rotation like VideoFrame', async (t) => {
  for (const [rotation, expected] of [
    [-90, 270],
    [450, 90],
    [44, undefined],
    [45, 90],
  ]) {
    const file = await mux(new Mp4Muxer(), H264, { rotation })
    t.is((await demuxAll(Mp4Demuxer, file)).videoConfig!.rotation, expected, `${rotation}`)
  }
})

const ONE = 0x10000

/** `a b u, c d v, x y w` in the box at `path`, before `after` bytes at its end */
function withMatrix(file: Uint8Array, path: string, after: number, matrix: number[]): Uint8Array {
  const data = Buffer.from(file)
  const { end } = findBox(data, path)!
  matrix.forEach((value, i) => data.writeInt32BE(value, end - after - 36 + i * 4))
  return data
}
/** After the matrix come the width and the height. */
const withTrackMatrix = (file: Uint8Array, matrix: number[]) => withMatrix(file, 'moov/trak/tkhd', 8, matrix)
/** After it come 24 bytes that mean nothing, and the next track number. */
const withMovieMatrix = (file: Uint8Array, matrix: number[]) => withMatrix(file, 'moov/mvhd', 28, matrix)

test('Mp4Demuxer: display matrices as cameras and others write them', async (t) => {
  const file = await mux(new Mp4Muxer(), H264, {})
  const w = 1 << 30
  for (const [label, matrix, expected] of [
    ['upright', [ONE, 0, 0, 0, ONE, 0, 0, 0, w], {}],
    // MPEG4Writer of Android, for a phone that is held upright
    ['Android', [0, ONE, 0, -ONE, 0, 0, 0, 0, w], { rotation: 90 }],
    // The picture moved back to where it can be seen, as iPhones do
    ['iPhone', [0, ONE, 0, -ONE, 0, 0, HEIGHT * ONE, 0, w], { rotation: 90 }],
    ['iPhone front camera', [0, ONE, 0, ONE, 0, 0, 0, 0, w], { rotation: 90, flip: true }],
    ['twice the size', [0, -2 * ONE, 0, 2 * ONE, 0, 0, 0, 0, w], { rotation: 270 }],
    ['half the size', [-ONE / 2, 0, 0, 0, -ONE / 2, 0, 0, 0, w], { rotation: 180 }],
    ['twice as wide', [2 * ONE, 0, 0, 0, ONE, 0, 0, 0, w], aspect(10, 3)],
    ['rounded', [-3, 65_534, 0, -65_535, 2, 0, 0, 0, w], { rotation: 90 }],
    // Which players cannot do with the size of the picture
    ['45 degrees', [46_341, 46_341, 0, -46_341, 46_341, 0, 0, 0, w], {}],
    ['one degree', [65_526, 1144, 0, -1144, 65_526, 0, 0, 0, w], {}],
    ['sheared', [ONE, ONE / 50, 0, 0, ONE, 0, 0, 0, w], {}],
    ['nothing', [0, 0, 0, 0, 0, 0, 0, 0, 0], {}],
    ['a line', [0, ONE, 0, 0, 0, 0, 0, 0, w], {}],
    ['a perspective', [0, ONE, 1 << 28, -ONE, 0, 0, 0, 0, w], {}],
    ['huge', Array.from({ length: 9 }, () => 2 ** 31 - 1), {}],
    ['negative', Array.from({ length: 9 }, () => -(2 ** 31)), {}],
  ] as const) {
    const changed = withTrackMatrix(file, [...matrix])
    const { videoConfig, video } = await demuxAll(Mp4Demuxer, changed)
    t.deepEqual(shown(videoConfig!), expected, label)
    t.is((await decode(videoConfig!, video)).length, 2, label)
  }

  // The movie can be turned as well, after its tracks
  const quarter = [0, ONE, 0, -ONE, 0, 0, 0, 0, w]
  const flipped = [-ONE, 0, 0, 0, ONE, 0, 0, 0, w]
  for (const [track, movie, expected] of [
    [quarter, quarter, { rotation: 180 }],
    [quarter, flipped, { rotation: 90, flip: true }],
    [flipped, quarter, { rotation: 270, flip: true }],
  ] as const) {
    const changed = withMovieMatrix(withTrackMatrix(file, track), movie)
    t.deepEqual(shown((await demuxAll(Mp4Demuxer, changed)).videoConfig!), expected)
  }
})

const float = (value: number) => {
  const data = Buffer.alloc(8)
  data.writeDoubleBE(value)
  return data
}

/** A file with one VP8 picture of 64x48, whose track has these elements */
async function vp8File(...video: Uint8Array[]): Promise<Uint8Array> {
  const [{ chunk }] = await encodeVideo({ codec: 'vp8', width: 64, height: 48 }, { timestamps: [0] })
  const size = [uintElement(0xb0, 64), uintElement(0xba, 48)]
  const extra = [element(0xe0, ...size, ...video)]
  return matroska(
    [{ number: 1, type: 'video', codec: 'V_VP8', extra }],
    [{ time: 0, blocks: [{ track: 1, data: chunkData(chunk) }] }],
  )
}

test('MkvDemuxer: projections as files have them, and broken ones', async (t) => {
  for (const [[yaw, pitch, roll], expected] of [
    // Anticlockwise
    [[0, 0, 90], { rotation: 270 }],
    [[0, 0, -90], { rotation: 90 }],
    [[0, 0, -180], { rotation: 180 }],
    [[0, 0, 89.9999], { rotation: 270 }],
    // Mirrored first, then turned
    [[180, 0, 90], { rotation: 90, flip: true }],
    [[-180, 0, 0], { flip: true }],
    [[0, 0, 45], {}],
    [[0, 0, Number.NaN], {}],
    [[0, 0, Number.POSITIVE_INFINITY], {}],
    [[90, 0, 0], {}],
    [[0, 30, 90], {}],
  ] as const) {
    const angles = [element(0x7673, float(yaw)), element(0x7674, float(pitch)), element(0x7675, float(roll))]
    const { videoConfig, video } = await demuxAll(MkvDemuxer, await vp8File(element(0x7670, ...angles)))
    t.deepEqual(shown(videoConfig!), expected, `yaw ${yaw}, pitch ${pitch}, roll ${roll}`)
    t.is((await decode(videoConfig!, video)).length, 1)
  }
})

// ============================================================================
// Aspect ratio
// ============================================================================

for (const { layout, Muxer, Demuxer, options, codec } of LAYOUTS) {
  test(`${layout}: the display aspect ratio comes back`, async (t) => {
    // The size in which 160x96 is shown. WebM has it in whole pixels, 77x96 for 4:5.
    for (const [config, expected, size, rounded = expected, roundedSize = size] of [
      [aspect(320, 96), aspect(10, 3), [320, 96]],
      [aspect(4, 5), aspect(4, 5), [160, 200], aspect(77, 96), [160, 199]],
      [aspect(16, 9), aspect(16, 9), [171, 96], aspect(57, 32)],
      // Square pixels, and as square as whole pixels can be
      [aspect(5, 3), {}, [160, 96]],
      [aspect(1000, 601), {}, [160, 96]],
      // The ratio is that of the picture before it is turned
      [{ ...aspect(320, 96), rotation: 90 }, { ...aspect(10, 3), rotation: 90 }, [96, 320]],
      [{ ...aspect(1, 1), rotation: 270, flip: true }, { ...aspect(1, 1), rotation: 270, flip: true }, [160, 160]],
    ] as const) {
      const label = JSON.stringify(config)
      const file = await mux(new Muxer(options), codec, config)
      const { videoConfig, video } = await demuxAll(Demuxer, file)
      t.deepEqual(shown(videoConfig!), Demuxer === WebMDemuxer ? rounded : expected, label)
      t.true((await VideoDecoder.isConfigSupported(videoConfig!)).supported, label)
      for (const [displayWidth, displayHeight] of await decode(videoConfig!, video)) {
        t.deepEqual([displayWidth, displayHeight], Demuxer === WebMDemuxer ? [...roundedSize] : [...size], label)
      }
      const { pixelAspect } = await readWithMediabunny(file)
      const ratio = config.displayAspectWidth / config.displayAspectHeight / (WIDTH / HEIGHT)
      t.true(Math.abs(pixelAspect / ratio - 1) < 0.01, `${label}: ${pixelAspect} elsewhere`)
    }
  })
}

for (const container of [mp4, webm, mkv]) {
  test(`${container.Demuxer.name}: the aspect ratio of a file from another program`, async (t) => {
    const file = await muxWithMediabunny(container, { rotation: 90 }, aspect(16, 9))
    const { videoConfig, video } = await demuxAll(container.Demuxer, file)
    t.deepEqual(shown(videoConfig!), { ...aspect(16, 9), rotation: 90 })
    t.deepEqual((await decode(videoConfig!, video))[0], [96, 171, 90, false])
  })
}

test('MkvDemuxer: display sizes of all kinds', async (t) => {
  const display = (width: number | bigint, height: number | bigint, unit?: number) => [
    uintElement(0x54b0, width),
    uintElement(0x54ba, height),
    ...(unit === undefined ? [] : [uintElement(0x54b2, unit)]),
  ]
  for (const [label, elements, expected] of [
    ['pixels', display(128, 48), aspect(8, 3)],
    ['centimeters', display(20, 10, 1), aspect(2, 1)],
    ['a ratio', display(16, 9, 3), aspect(16, 9)],
    ['a ratio that means square pixels', display(4, 3, 3), {}],
    ['another scale', display(1920, 1440), {}],
    ['rounded', display(1919, 1440), {}],
    ['one column more', display(65, 48), {}],
    ['two rows less', display(64, 46), aspect(32, 23)],
    ['unknown', display(128, 48, 4), {}],
    ['nothing', display(0, 0), {}],
    ['a height of nothing', display(64, 0), {}],
    ['more than a frame can have', display(1, 1_000_000_000), {}],
    ['a line', display(1_000_000_000, 1), {}],
    ['huge', display(2n ** 63n, 1), {}],
    ['more than huge', display(2n ** 64n - 1n, 2n ** 64n - 2n), {}],
  ] as const) {
    const { videoConfig, video } = await demuxAll(MkvDemuxer, await vp8File(...elements))
    t.deepEqual(shown(videoConfig!), expected, label)
    t.is((await decode(videoConfig!, video)).length, 1, label)
  }
})

test('The shape of a pixel in the bitstream counts once, and that of the container before it', async (t) => {
  // Pictures of 16x16 whose last four rows are cropped off, with pixels of 4:3: shown as 16:9
  const chunks = h264Stream([0, 2], { refs: 1, crop: 4, pixelAspect: 14 })
  const file = (muxer: AnyMuxer, height: number, config?: Shown, video = chunks) => {
    muxer.addVideoTrack({ codec: H264, width: 16, height })
    video.forEach((chunk, i) => muxer.addVideoChunk(chunk, i === 0 ? { decoderConfig: config } : undefined))
    const data = muxer.finalize()
    muxer.close()
    return data
  }
  for (const { Muxer, Demuxer } of [mp4, mkv]) {
    for (const [label, height, config, expected, width] of [
      ['only the bitstream says it', 12, undefined, aspect(16, 9), 21],
      ['both say the same', 12, aspect(16, 9), aspect(16, 9), 21],
      ['the container says another', 12, aspect(2, 1), aspect(2, 1), 24],
      // The container has the size before cropping, and its ratio is about that
      ['of the size before cropping', 16, aspect(16, 9), aspect(16, 9), 21],
      // It corrects the bitstream, so its ratio is there although it is that of the picture
      ['square pixels after cropping', 16, aspect(4, 3), aspect(4, 3), 16],
      ['the container says square pixels', 12, aspect(16, 12), aspect(4, 3), 16],
    ] as const) {
      const { videoConfig, video } = await demuxAll(Demuxer, file(new Muxer(), height, config))
      t.like(videoConfig, { codedWidth: 16, codedHeight: 12 }, `${Muxer.name}: ${label}`)
      t.deepEqual(shown(videoConfig!), expected, `${Muxer.name}: ${label}`)
      t.deepEqual((await decode(videoConfig!, video))[0], [width, 12, 0, false], `${Muxer.name}: ${label}`)
      const copy = await demuxAll(Demuxer, file(new Muxer(), 12, videoConfig!, video))
      t.deepEqual(shown(copy.videoConfig!), expected, `${Muxer.name}: a copy, ${label}`)
    }
  }
})

// ============================================================================
// What a file cannot hold
// ============================================================================

test('A rotation, flip or aspect ratio that changes is an error, and its chunk leaves no trace', async (t) => {
  for (const { layout, Muxer, Demuxer, options, codec } of LAYOUTS) {
    const [first, second] = await pictures(codec)
    const { decoderConfig } = first.metadata!
    const start = { ...aspect(16, 9), rotation: 90 }
    for (const [config, message] of [
      [{ ...start, rotation: 180 }, /rotation or flip changed mid-stream/],
      [{ ...start, flip: true }, /rotation or flip changed mid-stream/],
      [aspect(16, 9), /rotation or flip changed mid-stream/],
      [{ ...start, displayAspectWidth: 15 }, /display aspect changed mid-stream/],
      [{ rotation: 90 }, /display aspect changed mid-stream/],
    ] as const) {
      const muxer = new Muxer(options)
      muxer.addVideoTrack({ codec, width: WIDTH, height: HEIGHT })
      muxer.addVideoChunk(first.chunk, { decoderConfig: { ...decoderConfig, ...start } })
      const other = { decoderConfig: { ...decoderConfig, ...config } }
      t.throws(() => muxer.addVideoChunk(second.chunk, other), { message }, `${layout} ${JSON.stringify(config)}`)
      // The same said in another way, and nothing said
      const same = { ...aspect(320, 180), rotation: -270, flip: false }
      muxer.addVideoChunk(second.chunk, { decoderConfig: { ...decoderConfig, ...same } })
      const { videoConfig, video } = await demuxAll(Demuxer, muxer.finalize())
      muxer.close()
      t.is(video.length, 2)
      t.is(videoConfig!.rotation, 90)
    }
  }
})

test('Another size with square pixels is no other aspect ratio', async (t) => {
  // Matroska cannot hold a second description, which VP8 does not need
  for (const { Muxer, Demuxer, codec } of [mp4, webm, { ...mkv, codec: 'vp8' }]) {
    // With and without the size that they are shown in, which the encoder makes the aspect ratio of
    for (const says of [
      [false, false],
      [true, true],
      [false, true],
      [true, false],
    ]) {
      const label = `${Muxer.name}, says it: ${says.join()}`
      const muxer = new Muxer()
      muxer.addVideoTrack({ codec, width: WIDTH, height: HEIGHT })
      for (const [i, [width, height]] of [
        [WIDTH, HEIGHT],
        [320, 240],
      ].entries()) {
        const display = says[i] ? { displayWidth: width, displayHeight: height } : {}
        const config = { codec, width, height, ...display }
        for (const { chunk, metadata } of await encodeVideo(config, { timestamps: [i * FRAME_DURATION] })) {
          t.is(metadata?.decoderConfig?.displayAspectWidth, says[i] ? width : undefined, label)
          t.notThrows(() => muxer.addVideoChunk(chunk, metadata), label)
        }
      }
      const { videoConfig, video } = await demuxAll(Demuxer, muxer.finalize())
      muxer.close()
      t.deepEqual(shown(videoConfig!), {}, label)
      const sizes = (await decode(videoConfig!, video)).map(([width, height]) => [width, height])
      t.deepEqual(
        sizes,
        [
          [WIDTH, HEIGHT],
          [320, 240],
        ],
        label,
      )
    }
  }
})

test('Muxers refuse an aspect ratio that means nothing, or that no file can hold', async (t) => {
  for (const { Muxer, Demuxer, codec } of [mp4, webm, mkv]) {
    const [{ chunk, metadata }] = await pictures(codec)
    const muxer = new Muxer()
    muxer.addVideoTrack({ codec, width: WIDTH, height: HEIGHT })
    for (const [config, message] of [
      [{ displayAspectWidth: 16 }, /displayAspectWidth and displayAspectHeight/],
      [{ displayAspectHeight: 9 }, /displayAspectWidth and displayAspectHeight/],
      [aspect(16, 0), /displayAspectWidth and displayAspectHeight/],
      [aspect(0, 9), /displayAspectWidth and displayAspectHeight/],
      [aspect(1, 1_000_000_000), /Invalid display aspect 1:1000000000/],
      [aspect(2 ** 32 - 1, 1), /Invalid display aspect 4294967295:1/],
      [aspect(700, 1), /Invalid display aspect 700:1/],
      [{ rotation: Number.NaN }, /rotation/],
    ] as const) {
      const decoderConfig = { ...metadata!.decoderConfig, ...config }
      t.throws(() => muxer.addVideoChunk(chunk, { decoderConfig }), { message }, JSON.stringify(config))
    }
    muxer.addVideoChunk(chunk, { decoderConfig: { ...metadata!.decoderConfig, ...aspect(600, 1) } })
    const { videoConfig } = await demuxAll(Demuxer, muxer.finalize())
    muxer.close()
    // A file, but not one that a VideoFrame can be shown with
    t.deepEqual(shown(videoConfig!), {})
  }
})

test('A video whose first chunk comes long after the audio', async (t) => {
  const [{ chunk, metadata }] = await encodeVideo({ codec: H264, avc: { format: 'avc' } }, { timestamps: [20_000_000] })
  const colorSpace: VideoColorSpaceInit = {
    primaries: 'bt2020',
    transfer: 'pq',
    matrix: 'bt2020-ncl',
    fullRange: false,
  }
  const config = { rotation: 90, flip: true, ...aspect(16, 9) }
  const decoderConfig = { ...metadata!.decoderConfig, colorSpace, ...config }
  const start = (muxer: Mp4Muxer | MkvMuxer) => {
    const { description } = metadata!.decoderConfig!
    muxer.addVideoTrack({ codec: H264, width: WIDTH, height: HEIGHT, description })
    muxer.addAudioTrack({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 2 })
    for (let i = 0; i < 40; i++) {
      const data = Uint8Array.from([0xfc, 0xff, 0xfe])
      muxer.addAudioChunk(new EncodedAudioChunk({ type: 'key', timestamp: i * 500_000, data }))
    }
    return muxer
  }

  // The headers of this file come last
  const mp4 = start(new Mp4Muxer())
  mp4.addVideoChunk(chunk, { decoderConfig })
  const { videoConfig } = await demuxAll(Mp4Demuxer, mp4.finalize())
  mp4.close()
  t.deepEqual(shown(videoConfig!), config)
  t.like(videoConfig!.colorSpace, colorSpace)

  for (const muxer of [start(new Mp4Muxer({ fragmented: true })), start(new MkvMuxer())]) {
    t.throws(() => muxer.addVideoChunk(chunk, { decoderConfig }), { message: /header was written.*rotation or flip/ })
    const upright = { ...metadata!.decoderConfig, ...aspect(16, 9) }
    t.throws(() => muxer.addVideoChunk(chunk, { decoderConfig: upright }), { message: /header was .*display aspect/ })
    t.notThrows(() => muxer.addVideoChunk(chunk, metadata))
    muxer.close()
  }
})

// ============================================================================
// The whole way
// ============================================================================

/** The colours in the corners of a frame as it is shown: top left, top right, bottom left, bottom right */
async function cornersAsShown(frame: VideoFrame): Promise<string[]> {
  const { codedWidth: width, codedHeight: height } = frame
  const data = new Uint8Array(width * height * 4)
  await frame.copyTo(data, { format: 'RGBA' })
  const { rotation, flip } = frame
  return [
    [0.25, 0.25],
    [0.75, 0.25],
    [0.25, 0.75],
    [0.75, 0.75],
  ].map(([x, y]) => {
    // Undo the flip, then the rotation
    if (flip) x = 1 - x
    if (rotation === 90) [x, y] = [y, 1 - x]
    else if (rotation === 180) [x, y] = [1 - x, 1 - y]
    else if (rotation === 270) [x, y] = [1 - y, x]
    const at = (Math.floor(y * height) * width + Math.floor(x * width)) * 4
    const [red, green, blue] = [...data.subarray(at, at + 3)].map((value) => value > 128)
    return red ? (green ? 'yellow' : 'red') : green ? 'green' : blue ? 'blue' : 'black'
  })
}

async function decodeFrames(config: VideoDecoderConfig, chunks: EncodedVideoChunk[]): Promise<VideoFrame[]> {
  const frames: VideoFrame[] = []
  const decoder = new VideoDecoder({
    output: (frame) => void frames.push(frame),
    error: (error) => {
      throw error
    },
  })
  decoder.configure(config)
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush()
  decoder.close()
  return frames
}

/** Encode frames and write them into a file, as the README does. */
async function record(
  { Muxer, codec }: { Muxer: typeof Mp4Muxer | typeof MkvMuxer; codec: string },
  frames: VideoFrame[],
): Promise<Uint8Array> {
  const { codedWidth: width, codedHeight: height } = frames[0]
  const muxer = new Muxer()
  muxer.addVideoTrack({ codec, width, height })
  const encoder = new VideoEncoder({
    output: (chunk, metadata) => muxer.addVideoChunk(chunk, metadata),
    error: (error) => {
      throw error
    },
  })
  encoder.configure({ codec, width, height, bitrate: 2_000_000 })
  for (const frame of frames) {
    encoder.encode(frame)
    frame.close()
  }
  await encoder.flush()
  encoder.close()
  const file = muxer.finalize()
  muxer.close()
  return file
}

test('A photo and a video that were taken with a turned camera stay upright until the end', async (t) => {
  // 320x240, stored as the sensor saw it
  const photo = jpegWithExif(fixture('wpt/four-colors.jpg'), orientationExif(6))
  const images = new ImageDecoder({ data: photo, type: 'image/jpeg' })
  const { image } = await images.decode()
  const expected = await cornersAsShown(image)
  t.deepEqual(expected, ['blue', 'yellow', 'green', 'red'])
  images.close()

  // MP4 to the decoder and from there into the next file, like a video from a phone
  let frames = [image]
  for (const container of [mp4, webm, mkv, mp4]) {
    const file = await record(container, frames)
    t.is((await readWithMediabunny(file)).rotation, 90)
    const { videoConfig, video } = await demuxAll(container.Demuxer, file)
    t.like(videoConfig, { codedWidth: 320, codedHeight: 240, rotation: 90 })
    frames = await decodeFrames(videoConfig!, video)
    const [{ displayWidth, displayHeight, rotation }] = frames
    t.deepEqual([displayWidth, displayHeight, rotation], [240, 320, 90])
    t.deepEqual(await cornersAsShown(frames[0]), expected)
  }
  frames.forEach((frame) => frame.close())
})
