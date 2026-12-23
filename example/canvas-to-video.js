/**
 * Draws an animation on a canvas and writes it to canvas.webm: VP9 with an alpha channel.
 *
 * node example/canvas-to-video.js [output directory]
 */

import { writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

import { createCanvas } from '@napi-rs/canvas'

import { drawAnimation } from './canvas-utils.js'
import { VideoEncoder, VideoFrame, WebMMuxer } from '../index.js'

const outputDirectory = process.argv[2] ?? fileURLToPath(new URL('.', import.meta.url))
const startTime = performance.now()

const codec = 'vp09.00.10.08' // VP9 Profile 0, Level 1.0, 8-bit
const width = 400
const height = 400
const fps = 30
const durationSeconds = 3
const totalFrames = fps * durationSeconds

console.log('Canvas Animation Configuration:')
console.log(`  Size: ${width}x${height}`)
console.log(`  FPS: ${fps}`)
console.log(`  Duration: ${durationSeconds}s`)
console.log(`  Total Frames: ${totalFrames}`)

const canvas = createCanvas(width, height)
const ctx = canvas.getContext('2d')

const muxer = new WebMMuxer()
// VP9 in WebM needs no description
muxer.addVideoTrack({ codec, width, height, framerate: fps, alpha: true })

let encodedFrames = 0
const encoder = new VideoEncoder({
  // The metadata has the alpha channel (metadata.alphaSideData), so pass it on with the chunk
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
  bitrate: 2_000_000, // 2 Mbps
  framerate: fps,
  alpha: 'keep', // The default, 'discard', drops the alpha channel of the frames
})

console.log('\nRendering and encoding frames...')
for (let frameIndex = 0; frameIndex < totalFrames; frameIndex++) {
  ctx.clearRect(0, 0, width, height) // Transparent
  drawAnimation(ctx, frameIndex / (totalFrames - 1))

  const frame = new VideoFrame(canvas, {
    // Microseconds, like all times of WebCodecs and of the muxers
    timestamp: Math.round((frameIndex * 1_000_000) / fps),
    duration: Math.round(1_000_000 / fps),
    alpha: 'keep', // The default. 'discard' makes this frame opaque
  })
  // One key frame per second
  encoder.encode(frame, { keyFrame: frameIndex % fps === 0 })
  frame.close()
}

await encoder.flush()
encoder.close()

const video = muxer.finalize()
muxer.close()

const outputPath = join(outputDirectory, 'canvas.webm')
writeFileSync(outputPath, video)

console.log(`\nVideo saved to: ${outputPath}`)
console.log(`File size: ${(video.byteLength / 1024 / 1024).toFixed(2)} MB`)
console.log(`Total time: ${((performance.now() - startTime) / 1000).toFixed(2)}s`)

console.log('\nTo verify alpha channel, run:')
console.log(`  ffprobe -v verbose ${outputPath} 2>&1 | grep alpha_mode`)
