/**
 * Reading and patching container files in tests, without FFmpeg.
 */

import type { DemuxerAudioDecoderConfig, DemuxerVideoDecoderConfig, DemuxerTrackInfo } from '../../index.js'
import { type EncodedAudioChunk, type EncodedVideoChunk, MkvDemuxer, Mp4Demuxer, WebMDemuxer } from '../../index.js'

export type DemuxerClass = typeof Mp4Demuxer | typeof WebMDemuxer | typeof MkvDemuxer

export interface Demuxed {
  tracks: DemuxerTrackInfo[]
  duration: number | null
  videoConfig: DemuxerVideoDecoderConfig | null
  audioConfig: DemuxerAudioDecoderConfig | null
  video: EncodedVideoChunk[]
  audio: EncodedAudioChunk[]
}

/** Everything a demuxer reads from `source` (a buffer or a path). */
export async function demuxAll(Demuxer: DemuxerClass, source: Uint8Array | string): Promise<Demuxed> {
  const video: EncodedVideoChunk[] = []
  const audio: EncodedAudioChunk[] = []
  const demuxer = new Demuxer({
    videoOutput: (chunk) => void video.push(chunk),
    audioOutput: (chunk) => void audio.push(chunk),
    // demuxAsync rejects with the same error
    error: () => {},
  })
  try {
    await (typeof source === 'string' ? demuxer.load(source) : demuxer.loadBuffer(source))
    const { tracks, duration, videoDecoderConfig, audioDecoderConfig } = demuxer
    await demuxer.demuxAsync()
    return { tracks, duration, videoConfig: videoDecoderConfig, audioConfig: audioDecoderConfig, video, audio }
  } finally {
    demuxer.close()
  }
}

export function chunkData(chunk: EncodedVideoChunk | EncodedAudioChunk): Uint8Array {
  const data = new Uint8Array(chunk.byteLength)
  chunk.copyTo(data)
  return data
}

// ISO base media files

interface Box {
  type: string
  /** Offset of the size field */
  start: number
  /** Offset of the first byte after the box header */
  body: number
  end: number
}

/** The boxes in `data` between two offsets. */
export function boxes(data: Uint8Array, start = 0, end = data.length): Box[] {
  const view = new DataView(data.buffer, data.byteOffset, data.byteLength)
  const result: Box[] = []
  while (start + 8 <= end) {
    let size = view.getUint32(start)
    let header = 8
    if (size === 1) {
      size = Number(view.getBigUint64(start + 8))
      header = 16
    } else if (size === 0) {
      size = end - start
    }
    if (size < header || start + size > end) {
      throw new Error(`Bad box size ${size} at ${start}`)
    }
    const type = Buffer.from(data.subarray(start + 4, start + 8)).toString('latin1')
    result.push({ type, start, body: start + header, end: start + size })
    start += size
  }
  return result
}

/** The first box at a path such as `moov/trak/mdia`. */
export function findBox(data: Uint8Array, path: string): Box | undefined {
  let found: Box | undefined
  for (const type of path.split('/')) {
    // A full box: version and flags (and an entry count) come before its children
    const skip = { meta: 4, stsd: 8, dref: 8 }[found?.type ?? ''] ?? 0
    const inside: Box[] = found ? boxes(data, found.body + skip, found.end) : boxes(data)
    found = inside.find((box) => box.type === type)
    if (!found) return undefined
  }
  return found
}

export function box(type: string, ...parts: Uint8Array[]): Buffer {
  const body = Buffer.concat(parts)
  const header = Buffer.alloc(8)
  header.writeUInt32BE(body.length + 8)
  header.write(type, 4, 'latin1')
  return Buffer.concat([header, body])
}

/**
 * Replace the box at `path` and grow or shrink every box around it.
 *
 * Offsets into `mdat` stay right only when `mdat` comes before the box.
 */
export function replaceBox(data: Uint8Array, path: string, replacement: Uint8Array): Buffer {
  const target = findBox(data, path)
  if (!target) throw new Error(`No box ${path}`)
  const result = Buffer.concat([data.subarray(0, target.start), replacement, data.subarray(target.end)])
  const grown = replacement.length - (target.end - target.start)
  const names = path.split('/')
  for (let depth = 1; depth < names.length; depth++) {
    const parent = findBox(data, names.slice(0, depth).join('/'))!
    result.writeUInt32BE(parent.end - parent.start + grown, parent.start)
  }
  return result
}

// Matroska

/** An EBML element with an 8-byte size field. */
export function element(id: number, ...parts: Uint8Array[]): Buffer {
  const body = Buffer.concat(parts)
  const idBytes = Buffer.from(id.toString(16), 'hex')
  const size = Buffer.alloc(8)
  size.writeBigUInt64BE(BigInt(body.length))
  size[0] = 0x01
  return Buffer.concat([idBytes, size, body])
}

/** An EBML element with an unsigned number of `bytes` bytes. */
export function uintElement(id: number, value: number | bigint, bytes = 8): Buffer {
  const body = Buffer.alloc(8)
  body.writeBigUInt64BE(BigInt(value))
  return element(id, body.subarray(8 - bytes))
}

export interface MatroskaTrack {
  number: number
  type: 'video' | 'audio'
  codec: string
  private?: Uint8Array
  /** Elements to put into the track entry */
  extra?: Uint8Array[]
}

interface MatroskaCluster {
  time: number | bigint
  /** What is between the time and the blocks */
  extra?: Uint8Array
  blocks: {
    track: number
    time?: number
    data: Uint8Array
    isDelta?: boolean
    /** Like the time, in units of the timestamp scale */
    duration?: number
  }[]
}

/** A Matroska file made by hand, valid only as far as its parts are. `extra` is between the tracks and the clusters. */
export function matroska(
  tracks: MatroskaTrack[],
  clusters: MatroskaCluster[],
  timestampScale = 1_000_000,
  extra: Uint8Array = new Uint8Array(),
): Buffer {
  const header = element(0x1a45dfa3, element(0x4282, Buffer.from('matroska')))
  const entries = tracks.map(({ number, type, codec, private: codecPrivate, extra = [] }) =>
    element(
      0xae,
      uintElement(0xd7, number),
      uintElement(0x73c5, number),
      uintElement(0x83, type === 'video' ? 1 : 2, 1),
      element(0x86, Buffer.from(codec)),
      ...(codecPrivate ? [element(0x63a2, codecPrivate)] : []),
      ...extra,
    ),
  )
  const media = clusters.map(({ time, extra = new Uint8Array(), blocks }) =>
    element(
      0x1f43b675,
      uintElement(0xe7, time),
      extra,
      ...blocks.map(({ track, time: relative = 0, data, isDelta = false, duration }) => {
        const start = Buffer.from([0x80 | track, 0, 0, isDelta ? 0 : 0x80])
        start.writeInt16BE(relative, 1)
        if (duration === undefined) return element(0xa3, start, data)
        start[3] = 0
        // What a block refers to makes it a delta
        const reference = isDelta ? [element(0xfb, Buffer.from([0xff]))] : []
        return element(0xa0, element(0xa1, start, data), uintElement(0x9b, duration), ...reference)
      }),
    ),
  )
  const info = element(0x1549a966, uintElement(0x2ad7b1, timestampScale))
  return Buffer.concat([header, element(0x18538067, info, element(0x1654ae6b, ...entries), extra, ...media)])
}

/**
 * The content of the first Matroska element at a path of ids below the segment, or undefined. A search for the
 * bytes of an id would also find them in the random ids and checksums of the file, in one of about 2000.
 */
export function matroskaElement(file: Uint8Array, ...path: number[]): Buffer | undefined {
  const find = (data: Buffer, [id, ...rest]: number[]): Buffer | undefined => {
    for (let at = 0; at < data.length;) {
      const idLength = Math.clz32(data[at]) - 23
      const sizeLength = Math.clz32(data[at + idLength]) - 23
      const start = at + idLength + sizeLength
      if (start > data.length) return undefined
      const size = BigInt.asUintN(7 * sizeLength, BigInt(`0x${data.toString('hex', at + idLength, start)}`))
      // All bits are set when nobody knows the size yet
      const isOpen = size === (1n << BigInt(7 * sizeLength)) - 1n
      const end = isOpen ? data.length : start + Number(size)
      if (data.readUIntBE(at, idLength) === id) {
        const content = data.subarray(start, end)
        const found = rest.length === 0 ? content : find(content, rest)
        if (found) return found
      }
      at = end
    }
    return undefined
  }
  return find(Buffer.from(file), [0x18538067, ...path])
}

/** The same for a number in a track entry. */
export function matroskaTrackNumber(file: Uint8Array, ...path: number[]): number | undefined {
  const content = matroskaElement(file, 0x1654ae6b, 0xae, ...path)
  return content && Number.parseInt(content.toString('hex'), 16)
}
