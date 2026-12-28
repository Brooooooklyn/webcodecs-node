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
import {
  avifWithProfile,
  bmpWithProfile,
  colorTable,
  CURVES,
  iccProfile,
  jpegWithProfile,
  PRIMARIES,
  type ProfileOptions,
  srgbToLinear,
  webpWithProfile,
} from './helpers/icc.js'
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

const iccp = (profile: Uint8Array) => ['iCCP', [...Buffer.from('x\0\0'), ...deflateSync(profile)]] as [string, number[]]

test('ImageDecoder: the colour chunks of a PNG count like in Chrome', async (t) => {
  const p3 = chunk(31270, 32900, 68000, 32000, 26500, 69000, 15000, 6000)
  const noStandard = chunk(31270, 32900, 70000, 28000, 20000, 65000, 15000, 5000)
  const profile = iccProfile({ primaries: PRIMARIES.bt2020, curves: CURVES.linear })
  const gamma = (value: number) => ['gAMA', chunk(value)] as [string, number[]]
  // One that Chrome's reader refuses, one that is no profile for RGB, and one that does not inflate
  const refused = iccp(iccProfile({ primaries: PRIMARIES.bt2020, version: 5 }))
  const cmyk = iccp(iccProfile({ primaries: PRIMARIES.bt2020, space: 'CMYK' }))
  const damaged: [string, number[]] = ['iCCP', [0x61, 0, 0, 1, 2, 3, 4]]
  const linearP3: [string, number[]][] = [gamma(100000), ['cHRM', p3]]
  const cases: [string, [string, number[]][], string][] = [
    ['a gamma', [gamma(55556)], 'bt709  rgb true'],
    ['a gamma of 1', [gamma(100000)], 'bt709 linear rgb true'],
    // Within 5 % of 1 / 2.2
    ['a gamma that is rounded down', [gamma(45454)], SRGB],
    ['the least gamma of sRGB', [gamma(43182)], SRGB],
    ['a smaller one', [gamma(43181)], 'bt709  rgb true'],
    ['the largest gamma of sRGB', [gamma(47727)], SRGB],
    ['a larger one', [gamma(47728)], 'bt709  rgb true'],
    ['a gamma of 0 and another', [gamma(0), gamma(100000)], 'bt709 linear rgb true'],
    ['primaries and a gamma', [gamma(45455), ['cHRM', p3]], 'smpte432  rgb true'],
    ['primaries without a gamma', [['cHRM', p3]], SRGB],
    ['primaries of no standard', [gamma(45455), ['cHRM', noStandard]], '  rgb true'],
    ['primaries that are all one point', [gamma(100000), ['cHRM', chunk(0, 0, 0, 0, 0, 0, 0, 0)]], SRGB],
    ['sRGB with no such intent', [['sRGB', [4]], ...linearP3], 'smpte432 linear rgb true'],
    ['a profile that does not inflate', [damaged, ...linearP3], 'smpte432 linear rgb true'],
    ['a profile that is refused', [refused, ...linearP3], 'smpte432 linear rgb true'],
    ['a profile that is refused, and sRGB', [refused, ['sRGB', [0]], ...linearP3], SRGB],
    ['a profile for CMYK', [cmyk, ...linearP3], SRGB],
    ['a profile of 5 MiB', [iccp(Buffer.concat([profile, Buffer.alloc(5 << 20)]))], 'bt2020 linear rgb true'],
    ['sRGB and primaries', [['sRGB', [0]], gamma(45455), ['cHRM', p3]], SRGB],
    ['a profile, sRGB and a gamma', [iccp(profile), ['sRGB', [0]], gamma(45455)], 'bt2020 linear rgb true'],
    ['cICP and a profile', [['cICP', [12, 13, 0, 1]], iccp(profile)], 'smpte432 iec61966-2-1 rgb true'],
    ['cICP for the limited range', [['cICP', [9, 16, 0, 0]]], SRGB],
    ['cICP for the limited range and a profile', [['cICP', [9, 16, 0, 0]], iccp(profile)], 'bt2020 linear rgb true'],
    ['cICP with codes that Chrome does not know', [['cICP', [9, 9, 0, 1]], ...linearP3], 'smpte432 linear rgb true'],
    ['cICP with the primaries of SMPTE 240M', [['cICP', [7, 13, 0, 1]]], 'smpte170m iec61966-2-1 rgb true'],
    ['the first of two gammas', [gamma(100000), gamma(55556)], 'bt709 linear rgb true'],
  ]
  for (const [name, extra, expected] of cases) {
    t.is(label(await decode(png(2, 2, 2, 8, pixels, extra), 'image/png')), expected, name)
  }
})

const jpegFixture = fixture('jpeg/420-37x9.jpg')
const webpFixture = fixture('png-webp/webp-valid.webp')
const webpSize = [26, 28].map((at) => Buffer.from(webpFixture).readUInt16LE(at))
/** The files of all types with this profile, and the matrix and range of their pictures */
const withProfile = (profile: Uint8Array): [string, Uint8Array, string][] => [
  ['image/png', png(2, 2, 2, 8, pixels, [iccp(profile)]), 'rgb true'],
  ['image/jpeg', jpegWithProfile(jpegFixture, profile), 'smpte170m true'],
  ['image/webp', webpWithProfile(webpFixture, webpSize, profile), 'rgb true'],
  ['image/bmp', bmpWithProfile(bmp(2, 2, 24, pixels), profile), 'rgb true'],
  ['image/avif', avifWithProfile(fixture('avif/idat8_420a.avif'), profile), 'rgb true'],
]

test('ImageDecoder: the ICC profile of an image names its colours like in Chrome', async (t) => {
  const { bt709, smpte432, bt2020, adobeRgb } = PRIMARIES
  // As in the first profiles for sRGB
  const rounded = bt709.map((value, i) => value + [0.001, 0.0004, 0, -0.0001, 0, 0, -0.0003, 0, 0][i])
  const mixed = [CURVES.srgb, CURVES.table(srgbToLinear), CURVES.srgb]
  const nearP3 = (difference: number) => [smpte432[0] + difference, ...smpte432.slice(1)]
  for (const [name, options, expected] of [
    ['sRGB', { primaries: bt709 }, 'bt709 iec61966-2-1'],
    ['sRGB with tables', { primaries: rounded, curves: CURVES.table(srgbToLinear), version: 2 }, 'bt709 iec61966-2-1'],
    ['Display P3', { primaries: smpte432 }, 'smpte432 iec61966-2-1'],
    [
      'Display P3 with different curves that are alike',
      { primaries: smpte432, curves: mixed },
      'smpte432 iec61966-2-1',
    ],
    ['almost Display P3', { primaries: nearP3(0.0009) }, 'smpte432 iec61966-2-1'],
    ['nearly Display P3', { primaries: nearP3(0.0012) }, ' iec61966-2-1'],
    ['Display P3 with a table', { primaries: smpte432, more: [['A2B0', colorTable()]] }, 'smpte432 iec61966-2-1'],
    // Chrome converts these pixels to sRGB
    ['only a table', { curves: null, more: [['A2B0', colorTable()]] }, ' '],
    ['BT.2020 with gamma 2.4', { primaries: bt2020, curves: CURVES.gamma(2.4) }, 'bt2020 '],
    ['linear sRGB', { primaries: bt709, curves: CURVES.linear }, 'bt709 linear'],
    ['linear sRGB as gamma 1', { primaries: bt709, curves: CURVES.gamma(1) }, 'bt709 linear'],
    ['Adobe RGB', { primaries: adobeRgb, curves: CURVES.gamma(2.2) }, ' '],
    ['codes', { primaries: bt709, cicp: [9, 16, 0, 1] }, 'bt2020 pq'],
    ['a code only for the curve', { primaries: smpte432, cicp: [2, 16, 0, 1] }, 'smpte432 pq'],
    ['a code only for the primaries', { primaries: smpte432, cicp: [9, 2, 0, 1] }, 'bt2020 iec61966-2-1'],
    ['codes that say nothing', { primaries: smpte432, cicp: [2, 2, 0, 1] }, 'smpte432 iec61966-2-1'],
  ] as const) {
    for (const [type, data, rest] of withProfile(iccProfile(options as ProfileOptions))) {
      t.is(label(await decode(data, type)), `${expected} ${rest}`, `${type} with ${name}`)
    }
  }
})

test('ImageDecoder: a curve without a name is not called sRGB', async (t) => {
  // Chrome converts these pixels to the curve of sRGB
  const curves = CURVES.table((x) => x ** 2.2)
  for (const [type, data, rest] of withProfile(iccProfile({ primaries: PRIMARIES.smpte432, curves }))) {
    t.is(label(await decode(data, type)), `smpte432  ${rest}`, type)
  }
})

// Chrome fails such an AVIF
test('ImageDecoder: an ICC profile that is damaged, or not for the image, leaves it at sRGB', async (t) => {
  const p3 = iccProfile({ primaries: PRIMARIES.smpte432 })
  const p3With = (options: ProfileOptions) => iccProfile({ primaries: PRIMARIES.smpte432, ...options })
  const changed = (at: number, value: number) => {
    const profile = Buffer.from(p3)
    profile[at] = value
    return profile
  }
  for (const [name, profile, inBmp = 'bt709'] of [
    ['four bytes', Buffer.alloc(4)],
    ['one cut short', p3.subarray(0, -8)],
    ['one of version 5', iccProfile({ primaries: PRIMARIES.smpte432, version: 5 })],
    ['one without its signature', changed(36, 0)],
    ['a tag outside of it', changed(128 + 4 + 4, 0xff)],
    ['more tags than fit', changed(128, 0xff)],
    ['one without primaries', iccProfile()],
    ['one for no connection space', p3With({ connection: 'Luv ' })],
    ['a table that is cut short', p3With({ more: [['A2B0', colorTable().subarray(0, -1)]] })],
    ['a second table that is cut short', p3With({ more: [['A2B1', colorTable().subarray(0, -1)]] })],
    ['a table from the light that is cut short', p3With({ more: [['B2A0', colorTable().subarray(0, -1)]] })],
    ['a table of no type', p3With({ more: [['A2B0', colorTable('mft3')]] })],
    ['a table for five colours', p3With({ more: [['A2B0', colorTable('mft1', 5)]] })],
    ['a curve without a slope', p3With({ curves: CURVES.power(2.2, 0, 0) })],
    ['a curve that falls', p3With({ curves: CURVES.power(2.2, -1, 1) })],
    ['a curve below zero', p3With({ curves: CURVES.power(-2.2, 1, 0) })],
    ['a short tag with codes', p3With({ cicp: [9, 16, 0] })],
    ['only codes', iccProfile({ curves: null, cicp: [9, 16, 0, 1] })],
    ['one for gray', iccProfile({ space: 'GRAY' }), ''],
    ['one for CMYK', p3With({ space: 'CMYK' }), 'smpte432'],
  ] as [string, Buffer, string?][]) {
    for (const [type, data, rest] of withProfile(profile)) {
      // Chrome does not look what that of a BMP is for
      const primaries = type === 'image/bmp' ? inBmp : 'bt709'
      t.is(label(await decode(data, type)), `${primaries} iec61966-2-1 ${rest}`, `${type} with ${name}`)
    }
  }
})

test('ImageDecoder: an ICC profile for gray is for gray images', async (t) => {
  const profile = iccProfile({ space: 'GRAY', curves: CURVES.gamma(2.2) })
  const gray = png(
    2,
    2,
    0,
    8,
    [
      [1, 2],
      [3, 4],
    ],
    [iccp(profile)],
  )
  t.is(label(await decode(gray, 'image/png')), '  rgb true')
  const p3 = png(
    2,
    2,
    0,
    8,
    [
      [1, 2],
      [3, 4],
    ],
    [iccp(iccProfile({ primaries: PRIMARIES.smpte432 }))],
  )
  t.is(label(await decode(p3, 'image/png')), 'smpte432 iec61966-2-1 rgb true')
})

test('ImageDecoder: an ICC profile can be in several segments of a JPEG', async (t) => {
  const profile = iccProfile({ primaries: PRIMARIES.smpte432, curves: CURVES.table(srgbToLinear) })
  const jpeg = jpegWithProfile(jpegFixture, profile, 200)
  t.is(label(await decode(jpeg, 'image/jpeg')), 'smpte432 iec61966-2-1 smpte170m true')
  // Without its first part, which is the last segment here
  const damaged = Buffer.from(jpeg)
  damaged[damaged.lastIndexOf('ICC_PROFILE')] = 0
  t.is(label(await decode(damaged, 'image/jpeg')), 'bt709 iec61966-2-1 smpte170m true')
})

test('ImageDecoder: the ICC profile of an animation', async (t) => {
  // Display P3 in the track, and nothing in the item
  const avif = await decode(fixture('avif/anim-icc-p3.avif'), 'image/avif')
  t.is(label(avif), 'smpte432 iec61966-2-1 rgb true')
  // Chrome does not use that of an animated WebP
  const animation = Buffer.from(fixture('png-webp/anim-loop3.webp'))
  const at = animation.indexOf('ANIM')
  const profile = iccProfile({ primaries: PRIMARIES.smpte432 })
  const size = Buffer.alloc(4)
  size.writeUInt32LE(profile.length)
  const webp = Buffer.concat([animation.subarray(0, at), Buffer.from('ICCP'), size, profile, animation.subarray(at)])
  webp.writeUInt32LE(webp.length - 8, 4)
  webp[webp.indexOf('VP8X') + 8] |= 0x20
  t.is(label(await decode(webp, 'image/webp')), SRGB)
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
