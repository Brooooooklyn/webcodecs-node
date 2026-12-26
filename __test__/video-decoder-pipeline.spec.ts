/**
 * What goes into a VideoDecoder comes out: no frame is lost when the decoder is configured again,
 * and none is held back longer than the stream needs.
 */

import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'

import test from 'ava'

import { EncodedVideoChunk, VideoDecoder, VideoFrame } from '../index.js'
import { h264Stream } from './helpers/h264-stream.js'
import { waitFor } from './helpers/index.js'
import {
  chunkData,
  collectingDecoder,
  copyChunk,
  decodeVideo,
  encodeVideo,
  joinAnnexb,
  planeAverages,
  readVideo,
  splitAnnexb,
  videoCodecs,
  withoutVui,
} from './helpers/video-chunks.js'
import type { Video } from './helpers/video-chunks.js'

const ms = (from: number, to: number) => Array.from({ length: to - from }, (_, i) => (from + i) * 1000)

const inOrder = (timestamps: number[]) => timestamps.toSorted((a, b) => a - b)

// ============================================================================
// configure() on a configured decoder
// ============================================================================

for (const [name, codec] of Object.entries(videoCodecs)) {
  for (const optimizeForLatency of [false, true]) {
    test(`${name}: configure() outputs the frames decoded before it (optimizeForLatency ${optimizeForLatency})`, async (t) => {
      const first = await encodeVideo({ ...codec, width: 160, height: 96 }, 8)
      const second = await encodeVideo({ ...codec, width: 320, height: 192 }, 8, 8)
      const { decoder, frames, errors, timestamps, close } = collectingDecoder()

      for (const video of [first, second]) {
        decoder.configure({ ...video.config, optimizeForLatency })
        for (const chunk of video.chunks) decoder.decode(chunk)
      }
      await decoder.flush()

      t.deepEqual(errors, [])
      t.deepEqual(timestamps(), ms(0, 16))
      t.deepEqual(
        frames.map((frame) => frame.codedWidth),
        ms(0, 16).map((_, i) => (i < 8 ? 160 : 320)),
      )
      close()
    })
  }
}

test('configure() outputs reordered frames before it takes effect', async (t) => {
  const video = await readVideo('small_buck_bunny.mp4', 30)
  const vp8 = await encodeVideo(videoCodecs.vp8, 1, 1_000_000)
  const { decoder, errors, timestamps, close } = collectingDecoder()

  decoder.configure(video.config)
  for (const chunk of video.chunks) decoder.decode(chunk)
  decoder.configure(vp8.config)
  decoder.decode(vp8.chunks[0])
  await decoder.flush()

  t.deepEqual(errors, [])
  t.deepEqual(timestamps(), [...inOrder(video.chunks.map((chunk) => chunk.timestamp)), vp8.chunks[0].timestamp])
  close()
})

test('an unsupported configure() outputs the frames decoded before it, then its error', async (t) => {
  const video = await encodeVideo(videoCodecs.vp9, 8)
  const log: string[] = []
  const decoder = new VideoDecoder({
    output: (frame) => {
      log.push(`frame ${frame.timestamp}`)
      frame.close()
    },
    error: (e) => log.push(`${e.name} ${decoder.state}`),
  })
  decoder.configure(video.config)
  for (const chunk of video.chunks) decoder.decode(chunk)
  decoder.configure({ codec: 'vp09.09.99.08' })
  await t.throwsAsync(decoder.flush(), { name: 'NotSupportedError' })

  t.deepEqual(log, [...ms(0, 8).map((time) => `frame ${time}`), 'NotSupportedError closed'])
})

test('reset() drops the frames of the old configuration, configure() again after it does not', async (t) => {
  const video = await encodeVideo(videoCodecs.vp9, 8)
  const { decoder, errors, timestamps, close } = collectingDecoder()
  decoder.configure(video.config)
  for (const chunk of video.chunks) decoder.decode(chunk)
  decoder.configure(video.config)
  decoder.reset()

  const other = await encodeVideo(videoCodecs.vp9, 4, 100)
  decoder.configure(other.config)
  for (const chunk of other.chunks) decoder.decode(chunk)
  decoder.configure(other.config)
  await decoder.flush()

  t.deepEqual(errors, [])
  t.deepEqual(timestamps(), ms(100, 104))
  close()
})

test('a flush() before configure() resolves after its frames, one after it with the new ones', async (t) => {
  const first = await encodeVideo(videoCodecs.h264, 6)
  const second = await encodeVideo(videoCodecs.vp8, 6, 6)
  const { decoder, errors, timestamps, close } = collectingDecoder()
  decoder.configure(first.config)
  for (const chunk of first.chunks) decoder.decode(chunk)
  const flushed = decoder.flush().then(() => timestamps())
  decoder.configure(second.config)
  for (const chunk of second.chunks) decoder.decode(chunk)

  await decoder.flush()
  t.deepEqual((await flushed).slice(0, 6), ms(0, 6))
  t.deepEqual(timestamps(), ms(0, 12))
  t.deepEqual(errors, [])
  close()
})

// ============================================================================
// One frame per chunk
// ============================================================================

/** VP9 specification, annex B: the frames, then their sizes between two equal markers. */
function superframe(frames: Uint8Array[]): Uint8Array {
  const marker = 0b110_11_000 | (frames.length - 1)
  const sizes = Uint32Array.from(frames, (frame) => frame.length)
  return Buffer.concat([...frames, [marker], new Uint8Array(sizes.buffer), [marker]].map((part) => Buffer.from(part)))
}

for (const optimizeForLatency of [false, true]) {
  test(`vp9: a chunk with several visible frames gives the last (optimizeForLatency ${optimizeForLatency})`, async (t) => {
    const { config, chunks } = await encodeVideo(videoCodecs.vp9, 12)
    const { decoder, frames, errors, timestamps, close } = collectingDecoder()
    decoder.configure({ ...config, optimizeForLatency })
    // One, two and three frames per chunk, and one that is followed by itself: show_existing_frame
    // of the first reference slot, which the encoder writes to in every frame.
    const again = new Uint8Array([0b10_00_1_000])
    const groups = [[0], [1, 2], [3, 4, 5], [6, 7, 8]].map((group) => group.map((i) => chunkData(chunks[i])))
    groups.push([chunkData(chunks[9]), again])
    for (const [i, group] of groups.entries()) {
      const data = group.length > 1 ? superframe(group) : group[0]
      decoder.decode(new EncodedVideoChunk({ type: i === 0 ? 'key' : 'delta', timestamp: i * 1000, data }))
    }
    await decoder.flush()
    t.deepEqual(errors, [])
    t.deepEqual(timestamps(), ms(0, 5))
    const averages = async (list: VideoFrame[]) => Promise.all(list.map(async (frame) => planeAverages(frame)))
    const single = await decodeVideo({ config, chunks })
    const last = [0, 2, 5, 8, 9]
    t.deepEqual(await averages(frames), await averages(last.map((i) => single[i])))
    for (const frame of single) frame.close()
    close()
  })
}

test('vp9: spatial layers give one frame per chunk, the one Chrome gives', async (t) => {
  const fixture = JSON.parse(readFileSync(new URL('./fixtures/vp9-spatial-layers.json', import.meta.url), 'utf8')) as {
    chunks: string[]
    frames: { width: number; height: number; sha256: string }[]
  }
  const { decoder, frames, errors, timestamps, close } = collectingDecoder()
  decoder.configure({ codec: 'vp09.00.10.08', hardwareAcceleration: 'prefer-software' })
  for (const [i, data] of fixture.chunks.entries()) {
    const type = i === 0 ? 'key' : 'delta'
    decoder.decode(new EncodedVideoChunk({ type, timestamp: i * 1000, data: Buffer.from(data, 'base64') }))
  }
  await decoder.flush()
  t.deepEqual(errors, [])
  t.deepEqual(timestamps(), ms(0, fixture.chunks.length))
  const actual = await Promise.all(
    frames.map(async (frame) => {
      const data = new Uint8Array(frame.allocationSize())
      await frame.copyTo(data)
      const { width, height } = frame.visibleRect!
      return { width, height, sha256: createHash('sha256').update(data).digest('hex').slice(0, 16) }
    }),
  )
  t.deepEqual(actual, fixture.frames)
  close()
})

// ============================================================================
// Latency
// ============================================================================

/** Feeds chunks one by one and returns how many frames were out after each. */
async function outputsPerChunk(
  video: Video,
  optimizeForLatency: boolean,
  expected: (chunk: number) => number,
): Promise<{ held: number[]; timestamps: number[]; errors: Error[] }> {
  const { decoder, frames, errors, timestamps, close } = collectingDecoder()
  decoder.configure({ ...video.config, optimizeForLatency })
  const held: number[] = []
  for (const [i, chunk] of video.chunks.entries()) {
    decoder.decode(chunk)
    await waitFor(() => frames.length >= expected(i) || errors.length > 0, `output of chunk ${i}`)
    held.push(i + 1 - frames.length)
  }
  await decoder.flush()
  const result = { held, timestamps: timestamps(), errors }
  close()
  return result
}

for (const [name, codec] of Object.entries(videoCodecs)) {
  test(`${name}: optimizeForLatency gives each frame after its own chunk`, async (t) => {
    const video = await encodeVideo(codec, 12)
    const { held, timestamps, errors } = await outputsPerChunk(video, true, (i) => i + 1)
    t.deepEqual(errors, [])
    t.deepEqual(held, Array(12).fill(0))
    t.deepEqual(timestamps, ms(0, 12))
  })

  test(`${name}: a small video is held back by one frame at most`, async (t) => {
    const video = await encodeVideo(codec, 12)
    // Without a size in the config, the first key frame says it
    const { codedWidth: _, codedHeight: __, ...withoutSize } = video.config
    for (const config of [video.config, withoutSize]) {
      const { held, timestamps, errors } = await outputsPerChunk({ ...video, config }, false, (i) => i)
      t.deepEqual(errors, [])
      t.true(Math.max(...held) <= 1, `held ${held.join()}`)
      t.deepEqual(timestamps, ms(0, 12))
    }
  })
}

test('H.264 Annex B: optimizeForLatency gives each frame after its own chunk', async (t) => {
  const video = await encodeVideo({ ...videoCodecs.h264, avc: { format: 'annexb' } }, 12)
  t.is(video.config.description, undefined)
  const { held, errors } = await outputsPerChunk(video, true, (i) => i + 1)
  t.deepEqual(errors, [])
  t.deepEqual(held, Array(12).fill(0))
})

test('H.264 with B-frames: optimizeForLatency waits for the reordering the SPS announces only', async (t) => {
  const video = await readVideo('small_buck_bunny.mp4', 42)
  const { held, timestamps, errors } = await outputsPerChunk(video, true, (i) => i - 1)
  t.deepEqual(errors, [])
  t.is(Math.max(...held), 2)
  t.deepEqual(timestamps, inOrder(video.chunks.map((chunk) => chunk.timestamp)))
})

test('H.264 with a B-pyramid the SPS does not announce loses no frame', async (t) => {
  const video = await readVideo('small_buck_bunny.mp4', 42)
  video.config.description = withoutVui(video.config.description as Uint8Array)
  const expected = inOrder(video.chunks.map((chunk) => chunk.timestamp))
  const refs = 4

  // Nothing is held back until a picture skips ahead of others, then one per reference frame.
  for (const optimizeForLatency of [false, true]) {
    const comesOut = (i: number) => (optimizeForLatency ? Math.max(Math.min(i + 1, 1), i + 1 - refs) : 0)
    const { held, timestamps, errors } = await outputsPerChunk(video, optimizeForLatency, comesOut)
    t.deepEqual(errors, [])
    t.deepEqual(timestamps, expected)
    if (optimizeForLatency) t.deepEqual([held[0], Math.max(...held)], [0, refs])
  }
})

// The deepest pyramid: seven pictures wait for the first of the small ones. And one with POCs in
// steps of one, where the first picture that skips one does not stand out.
const pyramid = [0, 32, 16, 8, 4, 2, 6, 12, 10, 14, 24, 20, 18, 22, 28, 26, 30, 64, 48, 40, 36, 34, 38, 44, 42, 46]
const inStepsOfOne = [0, 2, 4, 1, 6, 3, 8, 5, 10, 7, 9]

for (const [name, pocs, options] of [
  ['a B-pyramid', pyramid, { refs: 5 }],
  ['a pyramid of a Baseline stream', pyramid, { refs: 5, profile: 66 }],
  ['more pictures out of order than reference frames', pyramid, { refs: 1 }],
  ['B-frames with POCs in steps of one', inStepsOfOne, { refs: 2 }],
] as const) {
  test(`H.264: ${name} the SPS does not announce loses no frame`, async (t) => {
    const video = { config: { codec: 'avc1.4d001e' }, chunks: h264Stream([...pocs], options) }
    const { timestamps, errors } = await outputsPerChunk(video, false, () => 0)
    t.deepEqual(errors, [])
    t.deepEqual(timestamps, inOrder(pocs.map((poc) => poc * 1000)))
  })
}

test('H.264: optimizeForLatency holds nothing back until a picture skips ahead of others', async (t) => {
  // 12 pictures in order, then a pyramid
  const pocs = [...Array.from({ length: 12 }, (_, i) => i * 2), ...pyramid.map((poc) => 24 + poc)]
  for (const [refs, profile] of [
    [5, 66],
    [5, 77],
  ]) {
    const video = { config: { codec: 'avc1.4d001e' }, chunks: h264Stream(pocs, { refs, profile }) }
    const { held, timestamps, errors } = await outputsPerChunk(video, true, (i) =>
      Math.max(Math.min(i + 1, 13), i + 1 - refs),
    )
    t.deepEqual(errors, [])
    t.deepEqual(held.slice(0, 13), Array(13).fill(0))
    t.is(Math.max(...held), refs)
    t.deepEqual(timestamps, inOrder(pocs.map((poc) => poc * 1000)))
  }
})

test('H.264: frames that optimizeForLatency loses are in the log', (t) => {
  // The pictures 1 and 3 come when 4 is out already, and nothing told that they would.
  const chunks = h264Stream(inStepsOfOne, { refs: 2 }).map((chunk) => ({
    type: chunk.type,
    timestamp: chunk.timestamp,
    data: Buffer.from(chunkData(chunk)).toString('base64'),
  }))
  const script = `
    const { writeSync } = require('node:fs')
    const { EncodedVideoChunk, VideoDecoder } = require('./index.js')
    ;(async () => {
      for (const optimizeForLatency of [false, true]) {
        let frames = 0
        const decoder = new VideoDecoder({ output: (frame) => { frames++; frame.close() }, error: console.error })
        decoder.configure({ codec: 'avc1.4d001e', optimizeForLatency })
        for (const { data, ...init } of ${JSON.stringify(chunks)})
          decoder.decode(new EncodedVideoChunk({ ...init, data: Buffer.from(data, 'base64') }))
        await decoder.flush()
        // In order with the log
        writeSync(2, 'frames ' + frames + '\\n')
      }
    })()
  `
  const { stderr } = spawnSync(process.execPath, ['-e', script], {
    encoding: 'utf8',
    timeout: 60_000,
    env: { ...process.env, WEBCODECS_LOG: 'webcodecs=warn', NO_COLOR: '1' },
  })
  const [relaxed, low] = stderr.split('frames 11\n')
  t.is(relaxed, '')
  t.regex(low, /no frame for some chunks.* chunks=2\nframes 9\n$/)
})

test('HEVC with B-frames comes out in order with optimizeForLatency', async (t) => {
  const video = await encodeVideo({ ...videoCodecs.hevc, latencyMode: 'quality' }, 24)
  const order = video.chunks.map((chunk) => chunk.timestamp)
  t.notDeepEqual(order, inOrder(order), 'the encoder made B-frames')
  const { decoder, errors, timestamps, close } = collectingDecoder()
  decoder.configure({ ...video.config, optimizeForLatency: true })
  for (const chunk of video.chunks) decoder.decode(chunk)
  await decoder.flush()
  t.deepEqual(errors, [])
  t.deepEqual(timestamps(), ms(0, 24))
  close()
})

// ============================================================================
// Resolution changes inside the stream
// ============================================================================

const inBand = {
  h264: { codec: 'avc1.42001F', avc: { format: 'annexb' } },
  hevc: { ...videoCodecs.hevc, hevc: { format: 'annexb' } },
  vp8: videoCodecs.vp8,
  vp9: videoCodecs.vp9,
  av1: videoCodecs.av1,
} as const

for (const [name, codec] of Object.entries(inBand)) {
  for (const optimizeForLatency of [false, true]) {
    test(`${name}: the size may change at a key frame without configure() (optimizeForLatency ${optimizeForLatency})`, async (t) => {
      const sizes = [
        [320, 192],
        [160, 96],
        // Enough pixels for another number of threads
        [1024, 576],
      ]
      const videos = await Promise.all(
        sizes.map(([width, height], i) => encodeVideo({ ...codec, width, height }, 5, i * 5)),
      )
      const { decoder, frames, errors, timestamps, close } = collectingDecoder()
      decoder.configure({ codec: videos[0].config.codec, optimizeForLatency })
      for (const { chunks } of videos) for (const chunk of chunks) decoder.decode(chunk)
      await decoder.flush()

      t.deepEqual(errors, [])
      t.deepEqual(timestamps(), ms(0, 15))
      const seen = (frame: VideoFrame) => [
        [frame.codedWidth, frame.codedHeight],
        [frame.visibleRect?.x, frame.visibleRect?.y],
        [frame.visibleRect?.width, frame.visibleRect?.height],
        [frame.displayWidth, frame.displayHeight],
      ]
      t.deepEqual(
        frames.map(seen),
        frames.map((_, i) => {
          const size = sizes[Math.floor(i / 5)]
          return [size, [0, 0], size, size]
        }),
      )
      close()
    })
  }
}

for (const [name, codec] of Object.entries(inBand)) {
  test(`${name}: a small video after a large one is held back by one frame at most`, async (t) => {
    const large = await encodeVideo({ ...codec, width: 1024, height: 576 }, 6)
    const small = await encodeVideo(codec, 12, 6)
    for (const flush of [false, true]) {
      const { decoder, frames, errors, timestamps, close } = collectingDecoder()
      decoder.configure({ codec: small.config.codec, hardwareAcceleration: 'prefer-software' })
      for (const chunk of large.chunks) decoder.decode(chunk)
      if (flush) await decoder.flush()
      // The second time, the timestamps jump back
      for (const [i, chunk] of [...small.chunks, ...small.chunks].entries()) {
        decoder.decode(chunk)
        await waitFor(() => frames.length >= 6 + i || errors.length > 0, `output of chunk ${i}, flush ${flush}`)
      }
      await decoder.flush()
      t.deepEqual(errors, [])
      t.deepEqual(timestamps(), [...ms(0, 18), ...ms(6, 18)])
      close()
    }
  })
}

test('hevc: a VPS that comes only once serves the whole stream', async (t) => {
  const sizes = [
    { width: 320, height: 192 },
    { width: 1024, height: 576 },
  ]
  for (const [first, second] of [sizes, sizes.toReversed()]) {
    const { config, chunks } = await encodeVideo({ ...inBand.hevc, ...first }, 3)
    const later = await encodeVideo({ ...inBand.hevc, ...second }, 3, 3)
    const nals = splitAnnexb(chunkData(later.chunks[0]))
    const isVps = (nal: Uint8Array) => nal[0] >> 1 === 32
    t.true(nals.some(isVps))
    const data = joinAnnexb(nals.filter((nal) => !isVps(nal)))
    for (const flush of [false, true]) {
      const { decoder, errors, timestamps, close } = collectingDecoder()
      decoder.configure({ codec: config.codec })
      for (const chunk of chunks) decoder.decode(chunk)
      if (flush) await decoder.flush()
      decoder.decode(copyChunk(later.chunks[0], { data }))
      for (const chunk of later.chunks.slice(1)) decoder.decode(chunk)
      await decoder.flush()
      t.deepEqual(errors, [])
      t.deepEqual(timestamps(), ms(0, 6))
      close()
    }
  }
})

test('h264: parameter sets of earlier chunks serve the whole stream', async (t) => {
  // The second video holds back more pictures than the first and has a size of its own.
  const first = h264Stream([0, 2], { refs: 1 })
  const second = h264Stream([0, 2], { refs: 4, crop: 4, id: 1 })
  const slice = splitAnnexb(chunkData(first[0])).slice(2)
  const third = [copyChunk(first[0], { data: joinAnnexb(slice) }), first[1]]
  for (const flush of [false, true]) {
    const { decoder, frames, errors, timestamps, close } = collectingDecoder()
    decoder.configure({ codec: 'avc1.4d001e' })
    const chunks = [first, second, third].flat()
    for (const [i, chunk] of chunks.entries()) {
      if (flush && i === 2) await decoder.flush()
      decoder.decode(copyChunk(chunk, { timestamp: i * 1000 }))
    }
    await decoder.flush()
    t.deepEqual(errors, [])
    t.deepEqual(timestamps(), ms(0, 6))
    t.deepEqual(
      frames.map((frame) => frame.visibleRect?.height),
      [16, 16, 12, 12, 16, 16],
    )
    close()
  }
})

test('h264: a key frame without parameter sets can go back to those before the last', async (t) => {
  // The first video reorders pictures without saying so. The second does not reorder, and its size needs
  // another number of threads.
  const [key, ...deltas] = h264Stream([0, 8, 4, 2, 6], { refs: 4, id: 1 })
  const nals = splitAnnexb(chunkData(key))
  const second = await encodeVideo({ ...inBand.h264, width: 1024, height: 576 }, 3, 10)
  const third = [copyChunk(key, { data: joinAnnexb(nals.slice(2)) }), ...deltas]
  const later = third.map((chunk) => copyChunk(chunk, { timestamp: chunk.timestamp + 20_000 }))
  for (const flush of [false, true]) {
    const { decoder, errors, timestamps, close } = collectingDecoder()
    decoder.configure({ codec: 'avc1.4d001f' })
    for (const chunks of [[key, ...deltas], second.chunks, later]) {
      for (const chunk of chunks) decoder.decode(chunk)
      if (flush) await decoder.flush()
    }
    await decoder.flush()
    t.deepEqual(errors, [])
    const shown = [0, 2, 4, 6, 8].map((time) => time * 1000)
    t.deepEqual(timestamps(), [...shown, ...ms(10, 13), ...shown.map((time) => time + 20_000)])
    close()
  }
})

test('h264: a key frame can bring the parameter sets of the next video', async (t) => {
  const [key, ...deltas] = h264Stream([0, 8, 4, 2, 6], { refs: 4, id: 1 })
  const slice = splitAnnexb(chunkData(key)).at(-1)!
  const next = await encodeVideo({ ...inBand.h264, width: 1024, height: 576 }, 3, 40)
  const sets = splitAnnexb(chunkData(next.chunks[0])).filter((nal) => [7, 8].includes(nal[0] & 31))
  t.is(sets.length, 2)
  for (const nals of [
    [...sets, slice],
    [slice, ...sets],
  ]) {
    const again = [copyChunk(key, { data: joinAnnexb(nals) }), ...deltas]
    const later = again.map((chunk) => copyChunk(chunk, { timestamp: chunk.timestamp + 20_000 }))
    const { decoder, errors, timestamps, close } = collectingDecoder()
    decoder.configure({ codec: 'avc1.4d001f' })
    for (const chunk of [key, ...deltas, ...later, ...next.chunks]) decoder.decode(chunk)
    await decoder.flush()
    t.deepEqual(errors, [])
    const shown = [0, 2, 4, 6, 8, 20, 22, 24, 26, 28].map((time) => time * 1000)
    t.deepEqual(timestamps(), [...shown, ...ms(40, 43)])
    close()
  }
})

test('the display aspect ratio of the config applies to every size of the stream', async (t) => {
  const small = await encodeVideo({ ...videoCodecs.vp8, width: 160, height: 96 }, 2)
  const large = await encodeVideo({ ...videoCodecs.vp8, width: 320, height: 192 }, 2, 2)
  const { decoder, frames, errors, close } = collectingDecoder()
  decoder.configure({ codec: 'vp8', displayAspectWidth: 2, displayAspectHeight: 1 })
  for (const chunk of [...small.chunks, ...large.chunks]) decoder.decode(chunk)
  await decoder.flush()
  t.deepEqual(errors, [])
  t.deepEqual(
    frames.map((frame) => [frame.displayWidth, frame.displayHeight]),
    [
      [192, 96],
      [192, 96],
      [384, 192],
      [384, 192],
    ],
  )
  close()
})

test('a cropped H.264 stream has its visible size', async (t) => {
  // 1088 coded lines, 1080 of them visible
  const video = await readVideo('small_buck_bunny.mp4', 1)
  const { decoder, frames, errors, close } = collectingDecoder()
  decoder.configure(video.config)
  decoder.decode(video.chunks[0])
  await decoder.flush()
  t.deepEqual(errors, [])
  const [frame] = frames
  t.deepEqual(frame.visibleRect?.toJSON(), {
    x: 0,
    y: 0,
    width: 1920,
    height: 1080,
    top: 0,
    right: 1920,
    bottom: 1080,
    left: 0,
  })
  t.deepEqual([frame.displayWidth, frame.displayHeight], [1920, 1080])
  close()
})

// ============================================================================
// Key frames and NAL unit framing
// ============================================================================

for (const [name, codec] of Object.entries(videoCodecs)) {
  test(`${name}: a delta frame marked as key is refused where a key frame is required`, async (t) => {
    const video = await encodeVideo(codec, 4)
    const { decoder, errors, timestamps, close } = collectingDecoder()
    const delta = video.chunks.findIndex((chunk) => chunk.type === 'delta')
    const wrong = copyChunk(video.chunks[delta], { type: 'key' })
    const message = /marked as type `key` but wasn't a key frame/

    decoder.configure(video.config)
    t.throws(() => decoder.decode(wrong), { name: 'DataError', message })
    t.is(decoder.decodeQueueSize, 0)
    for (const chunk of video.chunks) decoder.decode(chunk)
    await decoder.flush()
    t.throws(() => decoder.decode(wrong), { name: 'DataError', message })
    t.is(decoder.state, 'configured')

    // Only the first chunk is checked, as in Chrome.
    decoder.decode(video.chunks[delta - 1])
    decoder.decode(wrong)
    await decoder.flush()
    t.deepEqual(errors, [])
    t.deepEqual(timestamps(), [...ms(0, 4), ...ms(delta - 1, delta + 1)])
    close()
  })
}

test('h264: a recovery point is a key frame, the start of a gradual refresh is not', async (t) => {
  const { config, chunks } = await encodeVideo(videoCodecs.h264, 4)
  /** The P picture with a recovery point SEI message in front */
  const chunk = (message: number[]) =>
    copyChunk(chunks[2], {
      type: 'key',
      data: Buffer.concat([[0, 0, 0, message.length], message, chunkData(chunks[2])].map((part) => Buffer.from(part))),
    })
  const { decoder, errors, timestamps, close } = collectingDecoder()
  decoder.configure(config)
  // recovery_frame_cnt 18, as x264 writes it with intra-refresh
  t.throws(() => decoder.decode(chunk([6, 6, 2, 0x09, 0xc4, 0x80])), { name: 'DataError' })
  decoder.decode(chunk([6, 6, 1, 0xc4, 0x80]))
  await decoder.flush()
  t.deepEqual(errors, [])
  t.deepEqual(timestamps(), ms(2, 3))
  close()
})

/** Rewrites 4-byte NAL unit lengths. */
function withLengthSize(chunk: EncodedVideoChunk, size: number): EncodedVideoChunk {
  const data = chunkData(chunk)
  const view = new DataView(data.buffer)
  const out: number[] = []
  for (let offset = 0; offset < data.length;) {
    const length = view.getUint32(offset)
    for (let i = size - 1; i >= 0; i--) out.push((length >> (8 * i)) & 0xff)
    out.push(...data.subarray(offset + 4, offset + 4 + length))
    offset += 4 + length
  }
  return copyChunk(chunk, { data: Uint8Array.from(out) })
}

for (const [name, lengthSizeAt] of [
  ['h264', 4],
  ['hevc', 21],
] as const) {
  for (const size of [1, 2]) {
    test(`${name}: NAL unit lengths of ${size} byte${size === 1 ? '' : 's'}`, async (t) => {
      // Small enough for one-byte lengths, but for the SEI of the encoder
      const full = await encodeVideo({ ...videoCodecs[name], width: 64, height: 64 }, 4)
      const withoutSei = (chunk: EncodedVideoChunk) => {
        const data = chunkData(chunk)
        const view = new DataView(data.buffer)
        const kept: number[] = []
        for (let offset = 0; offset < data.length;) {
          const length = view.getUint32(offset)
          const nal = data.subarray(offset, offset + 4 + length)
          const isSei = name === 'h264' ? (nal[4] & 0x1f) === 6 : nal[4] >> 1 === 39
          if (!isSei) kept.push(...nal)
          offset += 4 + length
        }
        return copyChunk(chunk, { data: Uint8Array.from(kept) })
      }
      const description = Uint8Array.from(full.config.description as Uint8Array)
      description[lengthSizeAt] = (description[lengthSizeAt] & ~3) | (size - 1)

      const { decoder, frames, errors, timestamps, close } = collectingDecoder()
      decoder.configure({ ...full.config, description })
      for (const chunk of full.chunks) decoder.decode(withLengthSize(withoutSei(chunk), size))
      await decoder.flush()
      t.deepEqual(errors, [])
      t.deepEqual(timestamps(), ms(0, 4))
      const [luma] = await planeAverages(frames[3])
      t.true(Math.abs(luma - (32 + 3 * 8)) < 3, `luma ${luma}`)
      close()
    })
  }
}
