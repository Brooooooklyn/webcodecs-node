/**
 * Runs the scripts in example/, and reads the videos they write. (example/video.html is for browsers.)
 */

import { execFileSync } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import { Mp4Demuxer, VideoDecoder, WebMDemuxer } from '../index.js'
import { demuxAll } from './helpers/containers.js'

const EXAMPLES = [
  { script: 'canvas-to-hevc.js', output: 'canvas-hevc.mp4', Demuxer: Mp4Demuxer, size: 400, frames: 90, fps: 30 },
  { script: 'canvas-to-video.js', output: 'canvas.webm', Demuxer: WebMDemuxer, size: 400, frames: 90, fps: 30 },
  { script: 'lottie-to-video.js', output: 'lottie.webm', Demuxer: WebMDemuxer, size: 512, frames: 151, fps: 29.97 },
]

for (const { script, output, Demuxer, size, frames, fps } of EXAMPLES) {
  test(`${script} writes a video that is as long as the animation`, async (t) => {
    const directory = mkdtempSync(join(tmpdir(), 'webcodecs-example-'))
    try {
      const path = fileURLToPath(new URL(`../example/${script}`, import.meta.url))
      execFileSync(process.execPath, [path, directory], { stdio: 'pipe', timeout: 240_000 })
      const { video, duration, videoConfig } = await demuxAll(Demuxer, join(directory, output))
      const times = video.map((chunk) => chunk.timestamp).sort((a, b) => a - b)
      t.is(times.length, frames)
      // Matroska has milliseconds
      const wrong = times.filter((time, i) => Math.abs(time - (i * 1e6) / fps) > 1000)
      t.deepEqual(wrong, [])
      t.true(Math.abs(duration! - (frames * 1e6) / fps) <= 1000, `${duration} us`)

      const formats: (string | null)[] = []
      const decoder = new VideoDecoder({
        output(frame) {
          formats.push(frame.format)
          t.deepEqual([frame.codedWidth, frame.codedHeight], [size, size])
          frame.close()
        },
        error: (error) => t.fail(error.message),
      })
      decoder.configure({ ...videoConfig!, hardwareAcceleration: 'prefer-software' })
      decoder.decode(video[0])
      await decoder.flush()
      decoder.close()
      t.deepEqual(formats, [output.endsWith('.webm') ? 'I420A' : 'I420'])
    } finally {
      rmSync(directory, { recursive: true, force: true })
    }
  })
}
