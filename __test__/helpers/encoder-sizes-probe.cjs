/**
 * Child process of video-encoder-sizes.spec.ts: `node encoder-sizes-probe.cjs <configs as JSON>`
 *
 * Encodes 30 pictures with each config. Prints a line before each config, so that the parent knows
 * which one a crash belongs to, and one with the result after it.
 */
const { writeSync } = require('node:fs')

const { VideoEncoder, VideoFrame } = require('../../index.js')

const FRAMES = 30

/** A textured picture that moves and changes a bit with `index`. */
function picture(width, height, index, format) {
  const chroma = ((width + 1) >> 1) * ((height + 1) >> 1)
  const samples = new Uint8Array(width * height + 2 * chroma + (format === 'I420A' ? width * height : 0))
  for (let i = 0; i < samples.length; i++) {
    const x = (i % width) + 2 * index
    const y = Math.floor(i / width) + index
    samples[i] = 128 + 60 * Math.sin(x / 9) * Math.cos(y / 13) + ((Math.imul(x * 7 + y, 2654435761) >>> 24) & 31)
  }
  return new VideoFrame(samples, {
    format,
    codedWidth: width,
    codedHeight: height,
    timestamp: index * 33_333,
  })
}

async function encode(config) {
  const { supported } = await VideoEncoder.isConfigSupported(config)
  let chunks = 0
  let error
  const encoder = new VideoEncoder({ output: () => chunks++, error: (reason) => (error = reason.message) })
  encoder.configure(config)
  for (let i = 0; i < FRAMES && encoder.state === 'configured'; i++) {
    const frame = picture(config.width, config.height, i, config.alpha === 'keep' ? 'I420A' : 'I420')
    encoder.encode(frame, { keyFrame: i === 17 })
    frame.close()
  }
  await encoder.flush().catch((reason) => (error ??= reason.message))
  if (encoder.state !== 'closed') encoder.close()
  return { supported, chunks, error }
}

async function main() {
  for (const config of JSON.parse(process.argv[2])) {
    writeSync(1, `${JSON.stringify({ config })}\n`)
    writeSync(1, `${JSON.stringify(await encode(config))}\n`)
  }
}

void main()
