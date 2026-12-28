/**
 * Renders a Lottie animation and writes it to lottie.webm: VP9 with an alpha channel.
 *
 * node example/lottie-to-video.js [output directory]
 */

import { readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

import { createCanvas, LottieAnimation } from '@napi-rs/canvas'

import { VideoEncoder, VideoFrame, WebMMuxer } from '../index.js'

const outputDirectory = process.argv[2] ?? fileURLToPath(new URL('.', import.meta.url))
const startTime = performance.now()

const animation = LottieAnimation.loadFromData(readFileSync(new URL('Christmas.json', import.meta.url), 'utf-8'))

console.log('Lottie Info:')
console.log(`  Duration: ${animation.duration.toFixed(2)}s`)
console.log(`  FPS: ${animation.fps}`)
console.log(`  Frames: ${animation.frames}`)
console.log(`  Resolution: ${animation.width}x${animation.height}`)
console.log(`  Version: ${animation.version}`)

const codec = 'vp09.00.10.08' // VP9 Profile 0, Level 1.0, 8-bit
const width = 512
const height = 512
const { fps } = animation
const totalFrames = Math.round(animation.frames)
console.log(`\nVideo resolution: ${width}x${height}`)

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
  bitrate: 5_000_000, // 5 Mbps
  framerate: fps,
  alpha: 'keep', // The default, 'discard', drops the alpha channel of the frames
})

console.log('\nEncoding frames...')
for (let frameIndex = 0; frameIndex < totalFrames; frameIndex++) {
  animation.seekFrame(frameIndex)
  ctx.clearRect(0, 0, width, height) // Transparent
  // ctx.scale() doesn't affect Skottie rendering, the destination rect does
  animation.render(ctx, { x: 0, y: 0, width, height })

  const frame = new VideoFrame(canvas, {
    // Microseconds, like all times of WebCodecs and of the muxers
    timestamp: Math.round((frameIndex * 1_000_000) / fps),
    duration: Math.round(1_000_000 / fps),
  })
  // A key frame every 2 seconds
  encoder.encode(frame, { keyFrame: frameIndex % Math.round(fps * 2) === 0 })
  frame.close()
}

await encoder.flush()
encoder.close()

const video = muxer.finalize()
muxer.close()

const outputPath = join(outputDirectory, 'lottie.webm')
writeFileSync(outputPath, video)

console.log(`\nVideo saved to: ${outputPath}`)
console.log(`File size: ${(video.byteLength / 1024 / 1024).toFixed(2)} MB`)
console.log(`Total time: ${((performance.now() - startTime) / 1000).toFixed(2)}s`)
