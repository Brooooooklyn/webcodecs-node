/**
 * ICC profiles, and image files with them
 */

const be32 = (value: number) => {
  const bytes = Buffer.alloc(4)
  bytes.writeUInt32BE(value)
  return bytes
}
const be16 = (value: number) => be32(value).subarray(2)
/** s15Fixed16Number */
const fixed = (value: number) => be32(Math.round(value * 65536) >>> 0)

const D50 = [0.9642, 1, 0.8249]

/** X, Y and Z of red, green and blue under D50 */
export const PRIMARIES = {
  bt709: [0.436, 0.2225, 0.0139, 0.3851, 0.7169, 0.0971, 0.1431, 0.0606, 0.7141],
  smpte432: [0.5151, 0.2412, -0.0011, 0.292, 0.6922, 0.0419, 0.1571, 0.0666, 0.7841],
  bt2020: [0.6735, 0.279, -0.0019, 0.1657, 0.6753, 0.03, 0.125, 0.0456, 0.7969],
  adobeRgb: [0.6097, 0.3111, 0.0195, 0.2053, 0.6257, 0.0609, 0.1492, 0.0632, 0.7446],
}

export const srgbToLinear = (x: number) => (x <= 0.04045 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4)

export const CURVES = {
  /** The function of sRGB, as a parametric curve */
  srgb: Buffer.concat([
    Buffer.from('para\0\0\0\0\0\x03\0\0', 'latin1'),
    ...[2.4, 1 / 1.055, 0.055 / 1.055, 1 / 12.92, 0.04045].map(fixed),
  ]),
  /** (ax + b)^g, and 0 below */
  power: (g: number, a: number, b: number) =>
    Buffer.concat([Buffer.from('para\0\0\0\0\0\x01\0\0', 'latin1'), ...[g, a, b].map(fixed)]),
  linear: Buffer.concat([Buffer.from('curv\0\0\0\0'), be32(0)]),
  gamma: (gamma: number) => Buffer.concat([Buffer.from('curv\0\0\0\0'), be32(1), be16(Math.round(gamma * 256))]),
  table: (toLinear: (x: number) => number, count = 1024) =>
    Buffer.concat([
      Buffer.from('curv\0\0\0\0'),
      be32(count),
      ...Array.from({ length: count }, (_, i) => be16(Math.round(toLinear(i / (count - 1)) * 65535))),
    ]),
}

/** An 'A2B0' or 'B2A0' tag: a table for whole colours, with two points for each input */
export function colorTable(type = 'mft1', inputs = 3): Buffer {
  const size = 256 * inputs + 2 ** inputs * 3 + 256 * 3
  return Buffer.concat([Buffer.from(`${type}\0\0\0\0`), Buffer.from([inputs, 3, 2, 0]), Buffer.alloc(36 + size)])
}

export interface ProfileOptions {
  primaries?: number[]
  /** For red, green and blue, or one for all, or for gray. null: none */
  curves?: Buffer | Buffer[] | null
  space?: 'RGB ' | 'GRAY' | 'CMYK'
  /** The connection space */
  connection?: string
  version?: number
  /** The bytes of a 'cicp' tag */
  cicp?: number[]
  /** More tags: names and contents */
  more?: (readonly [string, Buffer])[]
}

export function iccProfile(options: ProfileOptions = {}): Buffer {
  const { primaries, curves = CURVES.srgb, space = 'RGB ', connection = 'XYZ ', version = 4, cicp, more = [] } = options
  const tags = [...more]
  if (primaries) {
    for (const [i, name] of ['rXYZ', 'gXYZ', 'bXYZ'].entries()) {
      const xyz = primaries.slice(i * 3, i * 3 + 3)
      tags.push([name, Buffer.concat([Buffer.from('XYZ \0\0\0\0'), ...xyz.map(fixed)])])
    }
  }
  const curveTags = space === 'GRAY' ? ['kTRC'] : ['rTRC', 'gTRC', 'bTRC']
  for (const [i, name] of curves ? curveTags.entries() : []) {
    tags.push([name, Array.isArray(curves) ? curves[i] : curves!])
  }
  if (cicp) tags.push(['cicp', Buffer.concat([Buffer.from('cicp\0\0\0\0'), Buffer.from(cicp)])])
  const table: Buffer[] = [be32(tags.length)]
  const contents: Buffer[] = []
  let offset = 132 + tags.length * 12
  for (const [name, content] of tags) {
    const padded = Buffer.concat([content, Buffer.alloc(-content.length & 3)])
    table.push(Buffer.from(name), be32(offset), be32(content.length))
    contents.push(padded)
    offset += padded.length
  }
  const header = Buffer.alloc(128)
  be32(offset).copy(header, 0)
  header[8] = version
  header.write(`mntr${space}${connection}`, 12)
  header.write('acsp', 36)
  Buffer.concat(D50.map(fixed)).copy(header, 68)
  return Buffer.concat([header, ...table, ...contents])
}

/** A JPEG with the profile in APP2 segments of this many bytes each */
export function jpegWithProfile(jpeg: Uint8Array, profile: Uint8Array, partSize = 60000): Uint8Array {
  const count = Math.ceil(profile.length / partSize)
  const segments = Array.from({ length: count }, (_, i) => {
    const part = profile.subarray(i * partSize, (i + 1) * partSize)
    return Buffer.concat([
      Buffer.from([0xff, 0xe2]),
      be16(part.length + 16),
      Buffer.from('ICC_PROFILE\0'),
      Buffer.from([i + 1, count]),
      part,
    ])
  })
  // In any order
  segments.reverse()
  return new Uint8Array(Buffer.concat([jpeg.subarray(0, 2), ...segments, jpeg.subarray(2)]))
}

/** A simple WebP with a VP8X header, whose flags say that there is a profile, and an ICCP chunk */
export function webpWithProfile(still: Uint8Array, [width, height]: number[], profile: Uint8Array): Uint8Array {
  const riff = (type: string, data: Uint8Array) => {
    const header = Buffer.alloc(8)
    header.write(type)
    header.writeUInt32LE(data.length, 4)
    return Buffer.concat([header, data, Buffer.alloc(data.length & 1)])
  }
  const vp8x = Buffer.from([0x20, 0, 0, 0, width - 1, 0, 0, height - 1, 0, 0])
  const chunks = [Buffer.from('WEBP'), riff('VP8X', vp8x), riff('ICCP', profile), still.subarray(12)]
  return new Uint8Array(riff('RIFF', Buffer.concat(chunks)))
}

/** A BMP of 24 bits, whose header is made one of version 5, with the profile at the end */
export function bmpWithProfile(bmp: Uint8Array, profile: Uint8Array): Uint8Array {
  const file = Buffer.from(bmp)
  const headerSize = file.readUInt32LE(14)
  const pixels = file.subarray(file.readUInt32LE(10))
  const header = Buffer.alloc(124)
  file.copy(header, 0, 14, 14 + headerSize)
  header.writeUInt32LE(124, 0)
  // PROFILE_EMBEDDED, and where the profile is, from the start of this header
  header.writeUInt32LE(0x4d424544, 56)
  header.writeUInt32LE(124 + pixels.length, 112)
  header.writeUInt32LE(profile.length, 116)
  const start = Buffer.from(file.subarray(0, 14))
  start.writeUInt32LE(14 + 124 + pixels.length + profile.length, 2)
  start.writeUInt32LE(14 + 124, 10)
  return new Uint8Array(Buffer.concat([start, header, pixels, profile]))
}

/** An AVIF whose image data is in its 'idat' box, with this 'colr' box in place of its own */
export function avifWithProfile(avif: Uint8Array, profile: Uint8Array): Uint8Array {
  const file = Buffer.from(avif)
  const colr = file.indexOf('colr') - 4
  const size = file.readUInt32BE(colr)
  const box = Buffer.concat([be32(profile.length + 12), Buffer.from('colrprof'), profile])
  for (const parent of ['ipco', 'iprp', 'meta']) {
    const at = file.indexOf(parent) - 4
    file.writeUInt32BE(file.readUInt32BE(at) + box.length - size, at)
  }
  // The place of an image in the media data is in the item locations
  const media = file.indexOf('mdat') + 4
  const location = file.indexOf(be32(media))
  if (location > 0) file.writeUInt32BE(media + box.length - size, location)
  return new Uint8Array(Buffer.concat([file.subarray(0, colr), box, file.subarray(colr + size)]))
}
