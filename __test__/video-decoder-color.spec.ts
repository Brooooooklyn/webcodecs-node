/**
 * Colour space of decoded frames: from a complete `colorSpace` in the config, else from the stream,
 * else from what the config or the codec string says, else BT.709. The unit tests of
 * video_decoder/color.rs have the whole table.
 *
 * hevc-hdr.mp4 and av1-hdr.mp4 are 3 gray 10-bit frames, made with FFmpeg's libx265 and libaom
 * from a `setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv` source.
 */

import test from 'ava'

import { VideoFrame } from '../index.js'
import type { VideoColorSpaceInit, VideoDecoderConfig } from '../index.js'
import { chunkData, copyChunk, decodeVideo, encodeVideo, readVideo, videoCodecs } from './helpers/video-chunks.js'
import type { Video } from './helpers/video-chunks.js'

async function firstFrame({ config, chunks }: Video, colorSpace?: VideoColorSpaceInit) {
  const { colorSpace: _, ...rest } = config
  const frames = await decodeVideo({ config: { ...rest, colorSpace } as VideoDecoderConfig, chunks })
  const { format } = frames[0]
  const color = frames[0].colorSpace.toJSON()
  for (const frame of frames) frame.close()
  return { format, color }
}

const hdr = { primaries: 'bt2020', transfer: 'pq', matrix: 'bt2020-ncl', fullRange: false }

for (const [fixture, format, color] of [
  ['small_buck_bunny.mp4', 'I420', { primaries: 'bt709', transfer: 'bt709', matrix: 'bt709', fullRange: false }],
  ['h264_p3.mp4', 'I420', { primaries: 'smpte432', transfer: 'iec61966-2-1', matrix: 'bt709', fullRange: false }],
  ['hevc-hdr.mp4', 'I420P10', hdr],
  ['av1-hdr.mp4', 'I420P10', hdr],
] as const) {
  test(`${fixture}: the colour space of the stream`, async (t) => {
    t.deepEqual(await firstFrame(await readVideo(fixture, 3)), { format, color })
  })
}

test('a complete colour space in the config wins over the one of the stream', async (t) => {
  const p3 = { primaries: 'smpte432', transfer: 'iec61966-2-1', matrix: 'bt709', fullRange: true } as const
  for (const fixture of ['hevc-hdr.mp4', 'av1-hdr.mp4']) {
    const video = await readVideo(fixture)
    t.deepEqual((await firstFrame(video, p3)).color, p3)
    // One with gaps does not, as in Chrome.
    t.deepEqual((await firstFrame(video, { primaries: 'bt709', matrix: 'bt709' })).color, hdr)
    t.deepEqual((await firstFrame(video, {})).color, hdr)
  }
})

/** A red frame. `colorSpace: {}` makes the encoders write no colour description. */
function red(n: number, width: number, height: number, colorSpace?: VideoColorSpaceInit) {
  const luma = width * height
  const data = new Uint8Array(luma + (luma >> 1)).fill(76, 0, luma)
  data.fill(85, luma, luma + (luma >> 2))
  data.fill(255, luma + (luma >> 2))
  return new VideoFrame(data, {
    format: 'I420',
    codedWidth: width,
    codedHeight: height,
    timestamp: n * 1000,
    colorSpace,
  })
}

async function firstPixel(frame: VideoFrame) {
  const data = new Uint8Array(frame.allocationSize({ format: 'RGBA' }))
  await frame.copyTo(data, { format: 'RGBA' })
  return data.subarray(0, 3)
}

for (const [name, { codec }] of Object.entries(videoCodecs)) {
  test(`${name}: a stream that says nothing about colours is BT.709, like a new VideoFrame`, async (t) => {
    const frame = red(0, 64, 64)
    const expected = await firstPixel(frame)
    const bt709 = { primaries: 'bt709', transfer: 'bt709', matrix: 'bt709', fullRange: false }
    t.deepEqual(frame.colorSpace.toJSON(), bt709)
    frame.close()

    const { config, chunks } = await encodeVideo({ codec, width: 64, height: 64 }, 1, 0, (n, width, height) =>
      red(n, width, height, {}),
    )
    const [decoded] = await decodeVideo({ config: { ...config, colorSpace: undefined }, chunks })
    t.deepEqual(decoded.colorSpace.toJSON(), bt709)
    const pixel = await firstPixel(decoded)
    const difference = Math.max(...pixel.map((value, i) => Math.abs(value - expected[i])))
    t.true(difference <= 6, `${pixel.join()} instead of ${expected.join()}`)
    decoded.close()

    // Then a config with gaps counts, as it is.
    const { color } = await firstFrame({ config, chunks }, { matrix: 'smpte170m' })
    t.like(color, { primaries: null, transfer: null, matrix: 'smpte170m' })
  })
}

test('vp9: the codec string can say what the stream cannot', async (t) => {
  const video = await encodeVideo({ codec: 'vp09.00.10.08', width: 64, height: 64 }, 1)
  const config = { ...video.config, codec: 'vp09.00.10.08.01.09.16.09.00' }
  t.deepEqual((await firstFrame({ ...video, config })).color, hdr)
})

test('vp9: the colour space of the stream stands for primaries, transfer and matrix', async (t) => {
  const video = await encodeVideo({ codec: 'vp09.00.10.08', width: 64, height: 64 }, 1)
  // Profile 0 key frame: byte 4 starts with color_space (3 bits) and color_range (1 bit)
  // (VP9 spec, 6.2).
  const tagged = (space: number, fullRange: boolean) => {
    const data = chunkData(video.chunks[0])
    t.deepEqual([...data.subarray(1, 4)], [0x49, 0x83, 0x42], 'frame_sync_code')
    data[4] = (data[4] & 0x0f) | (space << 5) | (Number(fullRange) << 4)
    return firstFrame({ ...video, chunks: [copyChunk(video.chunks[0], { data })] })
  }
  const smpte170m = { primaries: 'smpte170m', transfer: 'smpte170m', matrix: 'smpte170m' }
  const bt709 = { primaries: 'bt709', transfer: 'bt709', matrix: 'bt709' }
  // CS_UNKNOWN: BT.709, or JPEG when the range is full
  t.deepEqual((await tagged(0, false)).color, { ...bt709, fullRange: false })
  t.deepEqual((await tagged(0, true)).color, {
    primaries: 'bt709',
    transfer: 'iec61966-2-1',
    matrix: 'smpte170m',
    fullRange: true,
  })
  for (const [space, color] of [
    [1, smpte170m],
    [2, bt709],
    [3, smpte170m],
    [5, { primaries: 'bt2020', transfer: 'bt709', matrix: 'bt2020-ncl' }],
  ] as const) {
    for (const fullRange of [false, true]) {
      t.deepEqual((await tagged(space, fullRange)).color, { ...color, fullRange }, `color_space ${space}`)
    }
  }
})
