/**
 * VP8 and VP9 carry alpha as a second stream next to the colours. VideoDecoder decodes both.
 *
 * The WebM fixtures are 6 frames of 64x48, red, with alpha = 4 * x:
 *   ffmpeg -f lavfi -i "color=c=red:s=64x48:r=30:d=0.2,format=yuva420p,
 *     geq=lum='lum(X,Y)':cb='cb(X,Y)':cr='cr(X,Y)':a='X*4'" \
 *     -c:v libvpx-vp9 -b:v 200k -auto-alt-ref 0 vp9-alpha.webm     (libvpx: vp8-alpha.webm)
 */

import test from 'ava'
import type { ExecutionContext } from 'ava'
import { readFileSync } from 'node:fs'

import { VideoFrame, WebMDemuxer } from '../index.js'
import type { EncodedVideoChunk } from '../index.js'
import { collectingDecoder, copyChunk, decodeVideo, encodeVideo, planeAverages } from './helpers/video-chunks.js'
import type { Video } from './helpers/video-chunks.js'

async function readWebm(name: string): Promise<Video> {
  const chunks: EncodedVideoChunk[] = []
  const demuxer = new WebMDemuxer({
    videoOutput: (chunk) => chunks.push(chunk),
    error: (e) => {
      throw e
    },
  })
  await demuxer.loadBuffer(readFileSync(new URL(`fixtures/${name}`, import.meta.url)))
  const config = demuxer.videoDecoderConfig!
  await demuxer.demuxAsync()
  demuxer.close()
  return { config, chunks }
}

/** Checks a row in the middle of the frame: alpha rises by 4 per pixel. */
async function assertAlphaRamp(t: ExecutionContext, frame: VideoFrame) {
  t.is(frame.format, 'I420A')
  const { codedWidth: width, codedHeight: height } = frame
  const data = new Uint8Array(frame.allocationSize())
  const planes = await frame.copyTo(data)
  t.is(planes.length, 4)
  const [y, u, v, a] = planes.map(({ offset, stride }, plane) => {
    const row = plane === 0 || plane === 3 ? height / 2 : height / 4
    return data.subarray(offset + row * stride, offset + row * stride + (stride === width ? width : width / 2))
  })
  for (let x = 0; x < width; x += 9) t.true(Math.abs(a[x] - x * 4) <= 6, `alpha ${a[x]} at ${x}`)
  // Red
  t.true(
    Math.abs(y[20] - 81) <= 3 && Math.abs(u[10] - 90) <= 3 && Math.abs(v[10] - 240) <= 3,
    `${y[20]} ${u[10]} ${v[10]}`,
  )
}

for (const codec of ['vp8', 'vp9'] as const) {
  for (const optimizeForLatency of [false, true]) {
    test(`${codec}: a WebM file with alpha decodes to I420A (optimizeForLatency ${optimizeForLatency})`, async (t) => {
      const video = await readWebm(`${codec}-alpha.webm`)
      const frames = await decodeVideo({ ...video, config: { ...video.config, optimizeForLatency } })
      t.is(frames.length, 6)
      t.deepEqual(
        frames.map((frame) => frame.timestamp),
        video.chunks.map((chunk) => chunk.timestamp),
      )
      for (const frame of frames) {
        await assertAlphaRamp(t, frame)
        frame.close()
      }
    })
  }

  test(`${codec}: only the chunks with alpha give frames with alpha`, async (t) => {
    const { config, chunks } = await readWebm(`${codec}-alpha.webm`)
    const { decoder, frames, errors, close } = collectingDecoder()
    decoder.configure(config)
    // A chunk made in JS has no alpha: WebCodecs has no member for it.
    const mixed = chunks.map((chunk, i) => (i === 2 || i === 3 ? copyChunk(chunk) : chunk))
    for (const chunk of mixed) decoder.decode(chunk)
    await decoder.flush()
    // A key frame starts both streams again after a flush.
    for (const chunk of chunks) decoder.decode(chunk)
    await decoder.flush()

    t.deepEqual(errors, [])
    t.deepEqual(
      frames.map((frame) => frame.format),
      [...mixed.map((_, i) => (i === 2 || i === 3 ? 'I420' : 'I420A')), ...chunks.map(() => 'I420A')],
    )
    for (const frame of frames.slice(6)) await assertAlphaRamp(t, frame)
    close()
  })
}

/** A gray frame whose alpha tells its number */
function frameWithAlpha(n: number, width: number, height: number): VideoFrame {
  const luma = width * height
  const data = new Uint8Array(luma * 2.5).fill(128)
  data.fill(20 + n * 40, luma * 1.5)
  return new VideoFrame(data, {
    format: 'I420A',
    codedWidth: width,
    codedHeight: height,
    timestamp: n * 1000,
  })
}

test('vp9: a stream keeps its alpha when the pictures get larger', async (t) => {
  const codec = { codec: 'vp09.00.10.08', alpha: 'keep', bitrate: 400_000 } as const
  const small = await encodeVideo({ ...codec, width: 64, height: 48 }, 3, 0, frameWithAlpha)
  const large = await encodeVideo({ ...codec, width: 1024, height: 576 }, 3, 3, frameWithAlpha)
  const frames = await decodeVideo({ config: small.config, chunks: [...small.chunks, ...large.chunks] })
  t.deepEqual(
    frames.map((frame) => [frame.timestamp, frame.codedWidth, frame.format]),
    [64, 64, 64, 1024, 1024, 1024].map((width, n) => [n * 1000, width, 'I420A']),
  )
  for (const [n, frame] of frames.entries()) {
    const averages = await planeAverages(frame)
    t.true(Math.abs(averages[3] - (20 + n * 40)) < 4, `alpha ${averages[3]} of frame ${n}`)
    frame.close()
  }
})

test('vp9: alpha survives encoding with VideoEncoder', async (t) => {
  const video = await encodeVideo(
    { codec: 'vp09.00.10.08', width: 64, height: 48, alpha: 'keep', bitrate: 400_000 },
    5,
    0,
    frameWithAlpha,
  )
  const frames = await decodeVideo(video)
  t.is(frames.length, 5)
  for (const [n, frame] of frames.entries()) {
    t.is(frame.format, 'I420A')
    const averages = await planeAverages(frame)
    t.true(Math.abs(averages[3] - (20 + n * 40)) < 4, `alpha ${averages[3]} of frame ${n}`)
    frame.close()
  }

  // A clone, and a conversion to RGBA, see the alpha too.
  const [first] = await decodeVideo({ ...video, chunks: video.chunks.slice(0, 1) })
  const clone = first.clone()
  first.close()
  const rgba = new Uint8Array(clone.allocationSize({ format: 'RGBA' }))
  await clone.copyTo(rgba, { format: 'RGBA' })
  t.true(Math.abs(rgba[3] - 20) < 4, `alpha ${rgba[3]}`)
  clone.close()
})
