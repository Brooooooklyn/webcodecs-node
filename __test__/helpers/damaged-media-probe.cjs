/**
 * Decodes the pictures of the JSON file argv[2] and prints a hash of each frame.
 * Run by damaged-media.spec.ts, with a malloc that fills what it returns.
 */
const { createHash } = require('node:crypto')
const { readFileSync } = require('node:fs')

const { EncodedVideoChunk, ImageDecoder, VideoDecoder } = require('../../index.js')

async function hash(frame, format) {
  const options = { rect: { x: 0, y: 0, width: frame.codedWidth, height: frame.codedHeight }, format }
  const bytes = new Uint8Array(frame.allocationSize(options))
  await frame.copyTo(bytes, options)
  return createHash('sha256').update(bytes).digest('hex').slice(0, 16)
}

async function decode({ image, config, data }) {
  const bytes = Buffer.from(data, 'base64')
  const frames = []
  if (image) {
    const decoder = new ImageDecoder({ type: image, data: bytes })
    frames.push((await decoder.decode()).image)
  } else {
    const decoder = new VideoDecoder({ output: (frame) => frames.push(frame), error() {} })
    const description = config.description && Buffer.from(config.description, 'base64')
    decoder.configure({ ...config, description: description || undefined })
    decoder.decode(new EncodedVideoChunk({ type: 'key', timestamp: 0, data: bytes }))
    // A decoder that refuses the picture closes, and flush() rejects.
    await decoder.flush().catch(() => {})
  }
  const hashes = []
  for (const frame of frames) {
    hashes.push(await hash(frame), await hash(frame, 'RGBA'))
    frame.close()
  }
  return hashes
}

async function main() {
  const results = {}
  for (const [name, picture] of Object.entries(JSON.parse(readFileSync(process.argv[2], 'utf8')))) {
    results[name] = await decode(picture).catch((error) => [error.name])
  }
  process.stdout.write(JSON.stringify(results))
}

void main()
