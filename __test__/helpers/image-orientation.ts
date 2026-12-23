/** Exif data, and images with an orientation, for the ImageDecoder tests. */

import { pngChunk } from './image-files.js'

/** An entry of a TIFF directory: tag, type, number of values, value */
export type ExifEntry = [tag: number, type: number, count: number, value: number]
export const SHORT = 3
export const LONG = 4
export const ORIENTATION = 0x112

/** TIFF data with one directory */
export function exif(entries: ExifEntry[], littleEndian = true): Buffer {
  const data = Buffer.alloc(10 + entries.length * 12 + 4)
  const short = (value: number, at: number) =>
    littleEndian ? data.writeUInt16LE(value, at) : data.writeUInt16BE(value, at)
  const long = (value: number, at: number) =>
    littleEndian ? data.writeUInt32LE(value, at) : data.writeUInt32BE(value, at)
  data.write(littleEndian ? 'II' : 'MM')
  short(42, 2)
  long(8, 4)
  short(entries.length, 8)
  entries.forEach(([tag, type, count, value], i) => {
    const at = 10 + i * 12
    short(tag, at)
    short(type, at + 2)
    long(count, at + 4)
    if (type === SHORT) short(value, at + 8)
    else long(value, at + 8)
  })
  return data
}

export const orientationExif = (value: number, littleEndian = true) =>
  exif([[ORIENTATION, SHORT, 1, value]], littleEndian)

/** A JPEG with Exif segments right after its start */
export function jpegWithExif(jpeg: Uint8Array, ...segments: Uint8Array[]): Uint8Array {
  const markers = segments.map((data) => {
    const segment = Buffer.concat([Buffer.from([0xff, 0xe1, 0, 0]), Buffer.from('Exif\0\0'), data])
    segment.writeUInt16BE(segment.length - 2, 2)
    return segment
  })
  return new Uint8Array(Buffer.concat([jpeg.subarray(0, 2), ...markers, jpeg.subarray(2)]))
}

/** A PNG with an eXIf chunk after its IHDR */
export function pngWithExif(png: Uint8Array, data: Uint8Array): Uint8Array {
  const ihdrEnd = 8 + 25
  return new Uint8Array(Buffer.concat([png.subarray(0, ihdrEnd), pngChunk('eXIf', data), png.subarray(ihdrEnd)]))
}

export interface AvifProperty {
  type: string
  data: number[]
  essential?: boolean
}

/**
 * An AVIF whose item has more properties. For the files of avifenc: 'ipma' has associations of one
 * byte, and 'iloc' offsets of four bytes from the start of the file.
 */
export function avifWithProperties(avif: Uint8Array, properties: AvifProperty[], item = 1): Uint8Array {
  const data = Buffer.from(avif)
  const box = (type: string) => {
    const at = data.indexOf(type) - 4
    return { at, size: data.readUInt32BE(at) }
  }
  const ipco = box('ipco')
  const ipma = box('ipma')
  let count = 0
  for (let at = ipco.at + 8; at < ipco.at + ipco.size; at += data.readUInt32BE(at)) count++
  // item id, number of associations, associations
  let entry = ipma.at + 16
  while (data.readUInt16BE(entry) !== item) entry += 3 + data[entry + 2]
  const associations = properties.map(({ essential = true }, i) => (essential ? 0x80 : 0) | (count + 1 + i))
  const boxes = Buffer.concat(
    properties.map(({ type, data }) => Buffer.from([0, 0, 0, 8 + data.length, ...Buffer.from(type), ...data])),
  )
  const grow = boxes.length + associations.length

  for (const [{ at, size }, by] of [
    [box('meta'), grow],
    [box('iprp'), grow],
    [ipco, boxes.length],
    [ipma, associations.length],
  ] as const) {
    data.writeUInt32BE(size + by, at)
  }
  data[entry + 2] += associations.length
  const move = (at: number) => data.writeUInt32BE(data.readUInt32BE(at) + grow, at)
  const iloc = box('iloc').at + 8
  for (let i = 0, at = iloc + 8; i < data.readUInt16BE(iloc + 6); i++) {
    // item id, construction method (1: the offset is in 'idat'), data reference, number of extents,
    // then offset and length
    const version = data[iloc]
    const inIdat = version > 0 && data.readUInt16BE(at + 2) === 1
    at += version > 0 ? 6 : 4
    const extents = data.readUInt16BE(at)
    at += 2
    for (let j = 0; j < extents; j++, at += 8) if (!inIdat) move(at)
  }
  for (let at = data.indexOf('stco'); at > 0; at = data.indexOf('stco', at + 1)) {
    for (let i = 0; i < data.readUInt32BE(at + 8); i++) move(at + 12 + 4 * i)
  }

  const [ipcoEnd, entryEnd] = [ipco.at + ipco.size, entry + 3 + data[entry + 2] - associations.length]
  return new Uint8Array(
    Buffer.concat([
      data.subarray(0, ipcoEnd),
      boxes,
      data.subarray(ipcoEnd, entryEnd),
      Buffer.from(associations),
      data.subarray(entryEnd),
    ]),
  )
}
