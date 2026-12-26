/**
 * Draws an animation on a canvas and writes it to canvas-hevc.mp4: HEVC (H.265) in MP4.
 *
 * node example/canvas-to-hevc.js [output directory]
 */

import { writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

import { createCanvas } from '@napi-rs/canvas'

import { drawAnimation } from './canvas-utils.js'
import { Mp4Muxer, VideoEncoder, VideoFrame } from '../index.js'

const outputDirectory = process.argv[2] ?? fileURLToPath(new URL('.', import.meta.url))
const startTime = performance.now()

// HEVC codec strings are hev1.P.C.TLL.CC or hvc1.P.C.TLL.CC
// - hvc1: the parameter sets are only in the description, which Safari needs. hev1: also in the chunks
// - P: profile (1=Main, 2=Main10)
// - C: compatible profiles, as hexadecimal flags
// - TLL: tier and level (L93=Main tier, level 3.1; L120=4.0; L150=5.0)
// - CC: constraint flags
const codec = 'hvc1.1.6.L93.B0'
const width = 400
const height = 400
const fps = 30
const durationSeconds = 3
const totalFrames = fps * durationSeconds

console.log('Canvas Animation Configuration (HEVC/H.265):')
console.log(`  Size: ${width}x${height}`)
console.log(`  FPS: ${fps}`)
console.log(`  Duration: ${durationSeconds}s`)
console.log(`  Total Frames: ${totalFrames}`)

const canvas = createCanvas(width, height)
const ctx = canvas.getContext('2d')

const muxer = new Mp4Muxer({ fastStart: true })
muxer.addVideoTrack({ codec, width, height, framerate: fps })

let encodedFrames = 0
const encoder = new VideoEncoder({
  // The metadata of the first chunk has the description, which the muxer takes from there
  output: (chunk, metadata) => {
    muxer.addVideoChunk(chunk, metadata)
    if (++encodedFrames % 30 === 0) console.log(`  Encoded ${encodedFrames}/${totalFrames} frames`)
  },
  error: (error) => console.error('Encoder error:', error),
})
encoder.configure({
  codec,
  width,
  height,
  bitrate: 600_000, // 600 Kbps
  framerate: fps,
  hardwareAcceleration: 'prefer-hardware', // 'no-preference' | 'prefer-hardware' | 'prefer-software'
  latencyMode: 'quality', // 'quality' | 'realtime', which has no B-frames
})

console.log('\nRendering and encoding frames...')
for (let frameIndex = 0; frameIndex < totalFrames; frameIndex++) {
  ctx.fillStyle = '#1a1a2e'
  ctx.fillRect(0, 0, width, height)
  drawAnimation(ctx, frameIndex / (totalFrames - 1))

  const frame = new VideoFrame(canvas, {
    // Microseconds, like all times of WebCodecs and of the muxers
    timestamp: Math.round((frameIndex * 1_000_000) / fps),
    duration: Math.round(1_000_000 / fps),
  })
  // One key frame per second
  encoder.encode(frame, { keyFrame: frameIndex % fps === 0 })
  frame.close()
}

await encoder.flush()
encoder.close()

const video = muxer.finalize()
muxer.close()

const outputPath = join(outputDirectory, 'canvas-hevc.mp4')
writeFileSync(outputPath, video)

console.log(`\nVideo saved to: ${outputPath}`)
console.log(`File size: ${(video.byteLength / 1024 / 1024).toFixed(2)} MB`)
console.log(`Total time: ${((performance.now() - startTime) / 1000).toFixed(2)}s`)

console.log('\nTo verify HEVC codec, run:')
console.log(`  ffprobe -v quiet -show_streams ${outputPath} | grep codec_name`)
