/**
 * ImageDecoder: the colour spaces of the frames, with and without colorSpaceConversion: 'none'.
 * The labels and pixels are Chrome 159's.
 */

import test from 'ava'
import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { deflateSync } from 'node:zlib'

import { ImageDecoder, VideoEncoder, type VideoFrame } from '../index.js'
import { bmp, gif, png } from './helpers/image-files.js'

const fixture = (name: string) =>
  new Uint8Array(readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'fixtures', name)))

async function decode(data: Uint8Array, type: string, colorSpaceConversion: 'default' | 'none' = 'default') {
  const decoder = new ImageDecoder({ data, type, colorSpaceConversion })
  const { image } = await decoder.decode()
  decoder.close()
  return image
}

const label = ({ colorSpace: { primaries, transfer, matrix, fullRange } }: VideoFrame) =>
  [primaries, transfer, matrix, fullRange].map((value) => value ?? '').join(' ')

/** The RGB values near three corners and in the middle */
async function samples(image: VideoFrame) {
  const { codedWidth: width, codedHeight: height } = image
  const bytes = new Uint8Array(image.allocationSize({ format: 'RGBA' }))
  await image.copyTo(bytes, { format: 'RGBA' })
  const at = (x: number, y: number) => [...bytes.subarray((y * width + x) * 4, (y * width + x) * 4 + 3)]
  return [at(4, 4), at(width >> 1, height >> 1), at(width - 5, 4), at(width - 5, height - 5)].flat()
}

/** s8_420.avif with this nclx */
function avifWithNclx(primaries: number, transfer: number, matrix: number) {
  const data = fixture('avif/s8_420.avif')
  data.set([0, primaries, 0, transfer, 0, matrix, 0], Buffer.from(data).indexOf('nclx') + 4)
  return data
}

for (const [name, type, data, byDefault, none, rgb] of [
  [
    'JPEG',
    'image/jpeg',
    fixture('jpeg/420-37x9.jpg'),
    'bt709 iec61966-2-1 smpte170m true',
    'bt709 iec61966-2-1 smpte170m true',
    [8, 121, 189, 111, 123, 161, 224, 128, 137, 224, 128, 137],
  ],
  [
    'lossy WebP',
    'image/webp',
    fixture('png-webp/webp-valid.webp'),
    'bt709 iec61966-2-1 smpte170m false',
    'smpte170m smpte170m smpte170m false',
    [10, 11, 182, 124, 125, 147, 232, 17, 80, 255, 230, 216],
  ],
  [
    'BT.709 AVIF',
    'image/avif',
    avifWithNclx(1, 13, 1),
    'bt709 iec61966-2-1 bt709 false',
    'bt709 bt709 bt709 false',
    [123, 0, 54, 142, 142, 186, 255, 47, 152, 0, 5, 0],
  ],
  [
    'untagged AVIF',
    'image/avif',
    avifWithNclx(2, 2, 2),
    'bt709 iec61966-2-1 smpte170m false',
    'smpte170m smpte170m smpte170m false',
    [112, 0, 54, 142, 139, 186, 255, 15, 152, 0, 7, 0],
  ],
  [
    'PQ AVIF',
    'image/avif',
    avifWithNclx(9, 16, 9),
    'bt2020 pq bt2020-ncl false',
    'bt2020  bt2020-ncl false',
    [146, 0, 55, 137, 143, 190, 255, 0, 156, 0, 6, 0],
  ],
] as const) {
  test(`ImageDecoder: colorSpaceConversion "none" keeps what the samples of a ${name} need, like Chrome`, async (t) => {
    t.is(label(await decode(data, type)), byDefault)
    const image = await decode(data, type, 'none')
    t.is(label(image), none)
    const actual = await samples(image)
    t.true(
      actual.every((value, i) => Math.abs(value - rgb[i]) <= 2),
      `${actual.join()} is not ${rgb.join()}`,
    )
  })
}

const SRGB = 'bt709 iec61966-2-1 rgb true'
const pixels = [
  [1, 2, 3, 4, 5, 6],
  [7, 8, 9, 10, 11, 12],
]
const chunk = (...values: number[]) => values.flatMap((v) => [v >>> 24, (v >> 16) & 0xff, (v >> 8) & 0xff, v & 0xff])

test('ImageDecoder: an image that says nothing about its colours is sRGB, like in Chrome', async (t) => {
  for (const [name, type, data] of [
    ['PNG', 'image/png', png(2, 2, 2, 8, pixels)],
    ['PNG with a gamma of 1/2.2', 'image/png', png(2, 2, 2, 8, pixels, [['gAMA', chunk(45455)]])],
    ['animated PNG', 'image/png', fixture('png-webp/apng-3f-inf.png')],
    [
      'GIF',
      'image/gif',
      gif(
        2,
        1,
        [
          [255, 0, 0],
          [0, 255, 0],
        ],
        [{ x: 0, y: 0, width: 2, height: 1, indices: [0, 1] }],
      ),
    ],
    ['BMP', 'image/bmp', bmp(2, 2, 24, pixels)],
    ['lossless WebP', 'image/webp', fixture('wpt/four-colors.webp')],
    ['animated WebP', 'image/webp', fixture('png-webp/anim-loop3.webp')],
  ] as const) {
    t.is(label(await decode(data, type)), SRGB, name)
    t.is(label(await decode(data, type, 'none')), '   ', name)
  }
})

test('ImageDecoder: colours that it cannot name are not called sRGB', async (t) => {
  // cHRM of no standard, and its gamma
  const chromaticities = chunk(31270, 32900, 70000, 28000, 20000, 65000, 15000, 5000)
  const cases: [string, [string, number[]][]][] = [
    ['gAMA', [['gAMA', chunk(55556)]]],
    [
      'cHRM and gAMA',
      [
        ['gAMA', chunk(45455)],
        ['cHRM', chromaticities],
      ],
    ],
    ['iCCP', [['iCCP', [...Buffer.from('x\0\0'), ...deflateSync(Buffer.from('a profile'))]]]],
  ]
  for (const [name, extra] of cases) {
    t.is(label(await decode(png(2, 2, 2, 8, pixels, extra), 'image/png')), '  rgb true', name)
  }
  // VP8X with the ICC flag, ICCP, then the image
  const still = Buffer.from(fixture('png-webp/webp-valid.webp'))
  const riff = (type: string, data: Uint8Array) => {
    const header = Buffer.alloc(8)
    header.write(type)
    header.writeUInt32LE(data.length, 4)
    return Buffer.concat([header, data])
  }
  const size = [still.readUInt16LE(26), still.readUInt16LE(28)].map((side) => side - 1)
  const vp8x = Buffer.from([0x20, 0, 0, 0, size[0], 0, 0, size[1], 0, 0])
  const webp = riff(
    'RIFF',
    Buffer.concat([Buffer.from('WEBP'), riff('VP8X', vp8x), riff('ICCP', Buffer.alloc(4)), still.subarray(12)]),
  )
  t.is(label(await decode(webp, 'image/webp')), '  rgb true')
})

test('VideoEncoder: a video of PNG frames has the colours of sRGB', async (t) => {
  const size = 16
  const rows = Array.from({ length: size }, (_, y) =>
    Array.from({ length: size * 3 }, (_, x) => (x * 5 + y * 9) & 0xff),
  )
  const image = await decode(png(size, size, 2, 8, rows), 'image/png')
  let config: VideoDecoderConfig | undefined
  const encoder = new VideoEncoder({
    output: (_, metadata) => (config ??= metadata?.decoderConfig as VideoDecoderConfig),
    error: (error) => t.fail(error.message),
  })
  encoder.configure({ codec: 'avc1.42001f', width: size, height: size })
  encoder.encode(image)
  await encoder.flush()
  t.like(config?.colorSpace, { primaries: 'bt709', transfer: 'iec61966-2-1' })
  encoder.close()
  image.close()
})
