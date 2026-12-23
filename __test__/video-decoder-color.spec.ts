/**
 * Colour space of decoded frames: from the config when it has one, else from the stream.
 *
 * hevc-hdr.mp4 and av1-hdr.mp4 are 3 gray 10-bit frames, made with FFmpeg's libx265 and libaom
 * from a `setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv` source.
 */

import test from 'ava'

import type { VideoColorSpaceInit, VideoDecoderConfig } from '../index.js'
import { chunkData, copyChunk, decodeVideo, encodeVideo, readVideo } from './helpers/video-chunks.js'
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

test('the colour space of the config wins over the one of the stream', async (t) => {
  const video = await readVideo('hevc-hdr.mp4')
  const { color } = await firstFrame(video, { primaries: 'bt709', matrix: 'bt709' })
  t.deepEqual(color, { primaries: 'bt709', transfer: null, matrix: 'bt709', fullRange: null })
  // An empty one says nothing.
  t.deepEqual((await firstFrame(video, {})).color, hdr)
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
  for (const [space, color] of [
    [0, { primaries: null, transfer: null, matrix: null }],
    [1, smpte170m],
    [2, { primaries: 'bt709', transfer: 'bt709', matrix: 'bt709' }],
    [3, smpte170m],
    [5, { primaries: 'bt2020', transfer: 'bt709', matrix: 'bt2020-ncl' }],
  ] as const) {
    for (const fullRange of [false, true]) {
      t.deepEqual((await tagged(space, fullRange)).color, { ...color, fullRange }, `color_space ${space}`)
    }
  }
})
