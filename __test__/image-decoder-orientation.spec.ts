/**
 * ImageDecoder: the orientation of JPEG, PNG and AVIF files. The expected results are Chrome 159's:
 * the pixels stay as they are stored, and the VideoFrame has the rotation, the flip and the
 * display size.
 */

import test from 'ava'
import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import { ImageDecoder, VideoDecoder, VideoEncoder, type VideoFrame } from '../index.js'
import { png } from './helpers/image-files.js'
import {
  avifWithProperties,
  exif,
  type ExifEntry,
  jpegWithExif,
  LONG,
  ORIENTATION,
  orientationExif,
  pngWithExif,
  SHORT,
} from './helpers/image-orientation.js'

const fixture = (name: string) =>
  new Uint8Array(readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'fixtures', name)))
const jpeg = fixture('jpeg/420-37x9.jpg')
const stillPng = png(3, 2, 2, 8, [
  [255, 0, 0, 0, 255, 0, 0, 0, 255],
  [0, 0, 0, 90, 90, 90, 255, 255, 255],
])

/** [rotation, flip] of the Exif values 1 to 8 */
const TURNS: [number, boolean][] = [
  [0, false],
  [0, true],
  [180, false],
  [180, true],
  [90, true],
  [90, false],
  [270, true],
  [270, false],
]

async function decode(data: Uint8Array | ReadableStream, type: string, init = {}, frameIndex = 0) {
  const decoder = new ImageDecoder({ data, type, ...init })
  const { image } = await decoder.decode({ frameIndex })
  decoder.close()
  return image
}

async function pixels(image: VideoFrame) {
  const bytes = new Uint8Array(image.allocationSize())
  await image.copyTo(bytes)
  return bytes
}

const turn = (image: VideoFrame) => [image.rotation, image.flip]

const streamOf = (data: Uint8Array) =>
  new ReadableStream<Uint8Array>({
    start(controller) {
      for (let at = 0; at < data.length; at += 200) controller.enqueue(data.slice(at, at + 200))
      controller.close()
    },
  })

for (const [name, type, plain, withExif, init] of [
  ['JPEG', 'image/jpeg', jpeg, (data: Uint8Array) => jpegWithExif(jpeg, data), {}],
  [
    'JPEG at half its size',
    'image/jpeg',
    jpeg,
    (data: Uint8Array) => jpegWithExif(jpeg, data),
    { desiredWidth: 19, desiredHeight: 5 },
  ],
  ['PNG', 'image/png', stillPng, (data: Uint8Array) => pngWithExif(stillPng, data), {}],
] as const) {
  test(`ImageDecoder: the Exif orientation of a ${name} turns its VideoFrame, like Chrome`, async (t) => {
    const stored = await decode(plain, type, init)
    const { codedWidth, codedHeight } = stored
    t.deepEqual(turn(stored), [0, false])
    for (const littleEndian of [true, false]) {
      for (const [i, expected] of TURNS.entries()) {
        const label = `orientation ${i + 1}, ${littleEndian ? 'little' : 'big'} endian`
        const data = withExif(orientationExif(i + 1, littleEndian))
        for (const source of [data, streamOf(data)]) {
          const image = await decode(source, type, init)
          t.deepEqual(turn(image), expected, label)
          t.deepEqual([image.codedWidth, image.codedHeight], [codedWidth, codedHeight], label)
          t.deepEqual(image.visibleRect!.toJSON(), stored.visibleRect!.toJSON(), label)
          t.deepEqual(
            [image.displayWidth, image.displayHeight],
            expected[0] % 180 ? [codedHeight, codedWidth] : [codedWidth, codedHeight],
            label,
          )
          // As stored. A JPEG from a stream can be RGB.
          if (source === data) t.deepEqual(await pixels(image), await pixels(stored), label)
          const clone = image.clone()
          t.deepEqual([turn(clone), clone.displayWidth], [expected, image.displayWidth], label)
          clone.close()
          image.close()
        }
      }
    }
    stored.close()
  })
}

test('ImageDecoder: odd Exif data gives the orientation that Chrome reads from it', async (t) => {
  const six: ExifEntry = [ORIENTATION, SHORT, 1, 6]
  const directory = (entries: ExifEntry[]) => exif(entries).subarray(8)
  const cases: [string, Uint8Array, number][] = [
    ['value 0, then 6', exif([[ORIENTATION, SHORT, 1, 0], six]), 6],
    ['value 9', exif([[ORIENTATION, SHORT, 1, 9]]), 1],
    ['a LONG', exif([[ORIENTATION, LONG, 1, 6]]), 1],
    ['two values', exif([[ORIENTATION, SHORT, 2, 6]]), 1],
    ['in the Exif directory', Buffer.concat([exif([[0x8769, LONG, 1, 26]]), directory([six])]), 6],
    ['an Exif directory past the end', exif([[0x8769, LONG, 1, 0xffffffff], six]), 6],
    ['a directory that leads to itself', exif([[0x8769, LONG, 1, 8]]), 1],
    ['more entries than there is data for', Buffer.from(exif([six])).fill(0xff, 8, 10), 6],
    ['cut in the value', exif([six]).subarray(0, 19), 1],
    ['cut in the header', exif([six]).subarray(0, 7), 1],
    ['a directory past the end', Buffer.from(exif([six])).fill(0xff, 4, 8), 1],
    ['another byte order', Buffer.concat([Buffer.from('IM'), exif([six]).subarray(2)]), 1],
    // 65 KB, which each entry leads through again
    ['many directories', exif(Array.from({ length: 5400 }, () => [0x8769, LONG, 1, 8])), 1],
  ]
  for (const [label, data, value] of cases) {
    for (const [type, file] of [
      ['image/jpeg', jpegWithExif(jpeg, data)],
      ['image/png', pngWithExif(stillPng, data)],
    ] as const) {
      const image = await decode(file, type)
      t.deepEqual(turn(image), TURNS[value - 1], `${type}: ${label}`)
      image.close()
    }
  }
  // Only the first Exif segment counts, and one without data is none
  for (const [segments, value] of [
    [[orientationExif(3), orientationExif(6)], 3],
    [[exif([]), orientationExif(6)], 1],
    [[new Uint8Array(0), orientationExif(6)], 6],
  ] as const) {
    const image = await decode(jpegWithExif(jpeg, ...segments), 'image/jpeg')
    t.deepEqual(turn(image), TURNS[value - 1])
    image.close()
  }
})

test('ImageDecoder: every frame of an animated PNG has its orientation, like Chrome', async (t) => {
  const data = pngWithExif(fixture('png-webp/apng-3f-inf.png'), orientationExif(5))
  const decoder = new ImageDecoder({ data, type: 'image/png' })
  for (const frameIndex of [2, 0, 1]) {
    const { image } = await decoder.decode({ frameIndex })
    t.deepEqual(turn(image), [90, true])
    t.deepEqual([image.displayWidth, image.displayHeight], [image.codedHeight, image.codedWidth])
    image.close()
  }
  decoder.close()
})

const irot = (angle: number) => ({ type: 'irot', data: [angle] })
const imir = (axis: number) => ({ type: 'imir', data: [axis] })

test('ImageDecoder: irot and imir turn the VideoFrame of an AVIF, like Chrome', async (t) => {
  const avif = fixture('avif/a8_420.avif')
  const stored = await pixels(await decode(avif, 'image/avif'))
  const cases: [ReturnType<typeof irot>[], [number, boolean]][] = [
    [[irot(0)], [0, false]],
    [[irot(1)], [270, false]],
    [[irot(2)], [180, false]],
    [[irot(3)], [90, false]],
    [[imir(0)], [180, true]],
    [[imir(1)], [0, true]],
    [
      [irot(1), imir(0)],
      [90, true],
    ],
    [
      [irot(1), imir(1)],
      [270, true],
    ],
    [
      [irot(2), imir(0)],
      [0, true],
    ],
    [
      [irot(2), imir(1)],
      [180, true],
    ],
    [
      [irot(3), imir(0)],
      [270, true],
    ],
    [
      [irot(3), imir(1)],
      [90, true],
    ],
    // the other order gives the same
    [
      [imir(0), irot(1)],
      [90, true],
    ],
  ]
  for (const [properties, expected] of cases) {
    const image = await decode(avifWithProperties(avif, properties), 'image/avif')
    const label = JSON.stringify(properties)
    t.deepEqual(turn(image), expected, label)
    t.deepEqual([image.codedWidth, image.codedHeight], [64, 48], label)
    t.deepEqual([image.displayWidth, image.displayHeight], expected[0] % 180 ? [48, 64] : [64, 48], label)
    t.deepEqual(await pixels(image), stored, label)
    image.close()
  }
  // A grid, with and without the alpha item of the picture turned
  const grid = await decode(avifWithProperties(fixture('avif/grid8_100x90a.avif'), [irot(3)]), 'image/avif')
  t.deepEqual([...turn(grid), grid.displayWidth, grid.displayHeight], [90, false, 90, 100])
  const colour = avifWithProperties(fixture('avif/odd8_420a.avif'), [irot(3)])
  for (const data of [colour, avifWithProperties(colour, [irot(3)], 2)]) {
    t.deepEqual(turn(await decode(data, 'image/avif')), [90, false])
  }
  // The primary item of an animation is another picture than its track
  const animated = avifWithProperties(fixture('avif/panim8_420a.avif'), [irot(3)])
  t.deepEqual(turn(await decode(animated, 'image/avif', { preferAnimation: false })), [90, false])
  t.deepEqual(turn(await decode(animated, 'image/avif')), [0, false])
})

test('ImageDecoder: an AVIF with bad transforms fails its metadata, like Chrome', async (t) => {
  const avif = fixture('avif/a8_420.avif')
  const alpha = fixture('avif/odd8_420a.avif')
  for (const [label, data] of [
    ['a reserved angle', avifWithProperties(avif, [irot(4)])],
    ['a reserved axis', avifWithProperties(avif, [imir(2)])],
    ['an empty irot', avifWithProperties(avif, [{ type: 'irot', data: [] }])],
    ['an irot that is not essential', avifWithProperties(avif, [{ ...irot(1), essential: false }])],
    ['alpha turned another way', avifWithProperties(avifWithProperties(alpha, [irot(1)]), [irot(2)], 2)],
    ['only alpha turned', avifWithProperties(alpha, [irot(1)], 2)],
  ] as const) {
    const decoder = new ImageDecoder({ data, type: 'image/avif' })
    await t.throwsAsync(
      decoder.tracks.ready,
      { name: 'InvalidStateError', message: 'Failed to retrieve track metadata.' },
      label,
    )
  }
})

test('ImageDecoder: a turned picture goes through VideoEncoder and VideoDecoder', async (t) => {
  const image = await decode(avifWithProperties(fixture('avif/a8_420.avif'), [irot(1), imir(0)]), 'image/avif')
  let config: VideoDecoderConfig | undefined
  const frames: VideoFrame[] = []
  const decoder = new VideoDecoder({ output: (frame) => frames.push(frame), error: (error) => t.fail(error.message) })
  const encoder = new VideoEncoder({
    output(chunk, metadata) {
      config = metadata!.decoderConfig as VideoDecoderConfig
      decoder.configure(config)
      decoder.decode(chunk)
    },
    error: (error) => t.fail(error.message),
  })
  encoder.configure({ codec: 'avc1.42001f', width: 64, height: 48 })
  encoder.encode(image, { keyFrame: true })
  await encoder.flush()
  await decoder.flush()
  t.like(config, { codedWidth: 64, codedHeight: 48, rotation: 90, flip: true })
  const [frame] = frames
  t.deepEqual([...turn(frame), frame.displayWidth, frame.displayHeight], [90, true, 48, 64])
  for (const item of [image, frame, encoder, decoder]) item.close()
})
