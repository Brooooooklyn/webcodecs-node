/**
 * The memory of closed pictures is used again for the next ones of the same size
 * (src/codec/picture_buffer.rs). Nothing of the old ones may show in them.
 */

import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import { ImageDecoder, VideoEncoder, VideoFrame, type VideoPixelFormat } from '../index.js'
import { gif, png } from './helpers/image-files.js'

// Odd, and large enough that the memory is kept
const [width, height] = [643, 481]
const chroma = ((width + 1) / 2) * ((height + 1) / 2)
const sizes: Partial<Record<VideoPixelFormat, number>> = {
  I420: width * height + 2 * chroma,
  NV12: width * height + 2 * chroma,
  I420A: 2 * width * height + 2 * chroma,
  I444: 3 * width * height,
  RGBA: 4 * width * height,
}
const formats = Object.keys(sizes) as VideoPixelFormat[]

const frame = (format: VideoPixelFormat, data: Uint8Array, codedWidth = width, codedHeight = height) =>
  new VideoFrame(data, { format, codedWidth, codedHeight, timestamp: 0 })

/** The next pictures get the memory of these, which are all `value`. */
function leaveInMemory(value: number) {
  const pictures = formats.flatMap((format) => {
    const data = new Uint8Array(sizes[format]!).fill(value)
    return [1, 2, 3].map(() => frame(format, data))
  })
  // Of the images in the fixtures
  const image = new Uint8Array(320 * 240 * 4).fill(value)
  pictures.push(...[1, 2, 3].map(() => frame('RGBA', image, 320, 240)))
  for (const picture of pictures) picture.close()
}

const digest = (...data: Uint8Array[]) => {
  const hash = createHash('sha256')
  for (const bytes of data) hash.update(bytes)
  return hash.digest('hex')
}

function noise(length: number): Uint8Array {
  let state = 1
  return Uint8Array.from({ length }, () => {
    state = (Math.imul(state, 1103515245) + 12345) >>> 0
    return state >>> 24
  })
}

/** Whether `make` gives the same, whatever the pictures before it held */
async function same(make: () => Promise<string>): Promise<boolean> {
  const results = []
  for (const value of [0, 255, 85]) {
    leaveInMemory(value)
    results.push(await make())
  }
  return new Set(results).size === 1
}

async function pixels(picture: VideoFrame): Promise<string> {
  const data = new Uint8Array(picture.allocationSize())
  await picture.copyTo(data)
  picture.close()
  return digest(data)
}

// One after the other, because they share the memory
test.serial('a new VideoFrame holds nothing of closed ones', async (t) => {
  for (const format of formats) {
    const data = noise(sizes[format]!)
    t.true(await same(() => pixels(frame(format, data))), format)
  }
})

test.serial('an encoder gets nothing of closed pictures', async (t) => {
  for (const format of formats) {
    for (const config of [
      { width, height },
      { width, height, alpha: 'keep' as const },
      { width: 320, height: 240 },
    ]) {
      const data = noise(sizes[format]!)
      const encode = async () => {
        const chunks: Uint8Array[] = []
        const encoder = new VideoEncoder({
          output: (chunk, metadata) => {
            const bytes = new Uint8Array(chunk.byteLength)
            chunk.copyTo(bytes)
            chunks.push(bytes)
            if (metadata?.alphaSideData) chunks.push(new Uint8Array(metadata.alphaSideData))
          },
          error: (error) => t.fail(error.message),
        })
        encoder.configure({ codec: 'vp8', latencyMode: 'realtime', ...config })
        const picture = frame(format, data)
        encoder.encode(picture)
        picture.close()
        await encoder.flush()
        encoder.close()
        t.true(chunks.length > 0)
        return digest(...chunks)
      }
      t.true(await same(encode), `${format} ${JSON.stringify(config)}`)
    }
  }
})

test.serial('a decoded image holds nothing of closed pictures', async (t) => {
  const samples = noise(width * 8 * height)
  const images: [string, string, Uint8Array][] = []
  for (const [colorType, bits, channels] of [
    [0, 8, 1],
    [2, 8, 3],
    [6, 8, 4],
    [0, 16, 1],
    [4, 16, 2],
    [2, 16, 3],
    [6, 16, 4],
  ]) {
    const length = (width * channels * bits) / 8
    const rows = Array.from({ length: height }, (_, y) => [...samples.subarray(y * length, (y + 1) * length)])
    images.push([`PNG ${colorType} ${bits}`, 'image/png', png(width, height, colorType, bits, rows)])
  }
  // Most of its canvas is never drawn.
  const small = { x: 5, y: 7, width: 4, height: 2, indices: [0, 1, 0, 1, 1, 0, 1, 0] }
  const colors = [
    [255, 0, 0],
    [0, 0, 255],
  ]
  images.push(['GIF', 'image/gif', gif(width, height, colors, [small])])
  for (const type of ['png', 'gif', 'webp', 'avif', 'jpg']) {
    const file = fileURLToPath(new URL(`fixtures/wpt/four-colors.${type}`, import.meta.url))
    images.push([type, `image/${type.replace('jpg', 'jpeg')}`, readFileSync(file)])
  }
  for (const [name, type, whole] of images) {
    for (const part of [1, 0.9, 0.5]) {
      const data = whole.subarray(0, whole.length * part)
      // The size makes an RGB picture of the JPEG.
      const size = type === 'image/jpeg' ? { desiredWidth: 320, desiredHeight: 240 } : {}
      const decode = async () => {
        const decoder = new ImageDecoder({ data, type, ...size })
        try {
          return await pixels((await decoder.decode()).image)
        } catch (error) {
          t.true(part < 1, `${name}: ${String(error)}`)
          return String(error)
        } finally {
          decoder.close()
        }
      }
      t.true(await same(decode), `${name}, ${part} of the file`)
    }
  }
})
