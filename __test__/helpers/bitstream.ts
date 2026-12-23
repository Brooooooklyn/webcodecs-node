/**
 * Minimal bitstream parsers for the encoder tests.
 *
 * They read what an encoder really wrote (profile, bit depth, chroma, colour tags, quantizer), so the
 * tests do not have to trust the metadata the library reports next to it.
 */

import type { VideoColorSpaceInit } from '../../standard.js'

/** Colour tags with the ISO/IEC 23091-2 code points; undefined where the format has no such field. */
export interface CodedColor {
  primaries?: number
  transfer?: number
  matrix?: number
  fullRange?: boolean
}

export interface StreamParameters {
  profile: number
  level?: number
  bitDepth: number
  chroma: '4:0:0' | '4:2:0' | '4:2:2' | '4:4:0' | '4:4:4'
  color: CodedColor
}

class BitReader {
  private bit = 0
  constructor(private readonly bytes: Uint8Array) {}

  u(count: number): number {
    let value = 0
    for (let i = 0; i < count; i++) {
      const byte = this.bytes[this.bit >> 3]
      if (byte === undefined) throw new Error('bitstream ends early')
      value = value * 2 + ((byte >> (7 - (this.bit & 7))) & 1)
      this.bit++
    }
    return value
  }

  flag(): boolean {
    return this.u(1) === 1
  }

  skip(count: number): void {
    this.bit += count
  }

  ue(): number {
    let zeros = 0
    while (!this.flag()) zeros++
    return 2 ** zeros - 1 + this.u(zeros)
  }

  se(): number {
    const code = this.ue()
    return code & 1 ? (code + 1) / 2 : -code / 2
  }

  uvlc(): number {
    return this.ue()
  }
}

const CHROMA = ['4:0:0', '4:2:0', '4:2:2', '4:4:4'] as const

/** Split an Annex B stream, or length-prefixed (4 bytes) AVC/HEVC data, into NAL units. */
export function splitNalUnits(data: Uint8Array): Uint8Array[] {
  const units: Uint8Array[] = []
  const isAnnexB = data[0] === 0 && data[1] === 0 && (data[2] === 1 || (data[2] === 0 && data[3] === 1))
  if (!isAnnexB) {
    for (let pos = 0; pos + 4 <= data.length;) {
      const size = data[pos] * 2 ** 24 + (data[pos + 1] << 16) + (data[pos + 2] << 8) + data[pos + 3]
      units.push(data.subarray(pos + 4, pos + 4 + size))
      pos += 4 + size
    }
    return units
  }
  let start = -1
  for (let i = 0; i + 2 < data.length; i++) {
    if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1) {
      if (start >= 0) units.push(data.subarray(start, data[i - 1] === 0 ? i - 1 : i))
      start = i + 3
      i += 2
    }
  }
  if (start >= 0) units.push(data.subarray(start))
  return units
}

export function isAnnexB(data: Uint8Array): boolean {
  return data[0] === 0 && data[1] === 0 && (data[2] === 1 || (data[2] === 0 && data[3] === 1))
}

/** Remove the emulation prevention bytes of a NAL unit. */
function unescape(nal: Uint8Array): Uint8Array {
  const out: number[] = []
  let zeros = 0
  for (const byte of nal) {
    if (zeros >= 2 && byte === 3) {
      zeros = 0
      continue
    }
    zeros = byte === 0 ? zeros + 1 : 0
    out.push(byte)
  }
  return Uint8Array.from(out)
}

function readVuiColor(r: BitReader): CodedColor {
  const color: CodedColor = {}
  if (r.flag() && r.u(8) === 255) r.skip(32) // aspect_ratio_idc, Extended_SAR
  if (r.flag()) r.skip(1) // overscan
  if (r.flag()) {
    r.skip(3) // video_format
    color.fullRange = r.flag()
    if (r.flag()) {
      color.primaries = r.u(8)
      color.transfer = r.u(8)
      color.matrix = r.u(8)
    }
  }
  return color
}

function avcParameterSet(avcc: Uint8Array): Uint8Array {
  const size = (avcc[6] << 8) | avcc[7]
  return avcc.subarray(8, 8 + size)
}

/** Read the SPS of an avcC box or of an Annex B key frame. */
export function parseAvc(data: Uint8Array): StreamParameters & { constraints: number } {
  const sps = isAnnexB(data) ? splitNalUnits(data).find((nal) => (nal[0] & 31) === 7) : avcParameterSet(data)
  if (!sps) throw new Error('no SPS')
  const r = new BitReader(unescape(sps))
  r.skip(8)
  const profile = r.u(8)
  const constraints = r.u(8)
  const level = r.u(8)
  r.ue()
  let chroma = 1
  let bitDepth = 8
  if ([100, 110, 122, 244].includes(profile)) {
    chroma = r.ue()
    if (chroma === 3) r.skip(1)
    bitDepth = r.ue() + 8
    r.ue()
    r.skip(1)
    if (r.flag()) throw new Error('scaling matrices are not handled')
  }
  r.ue()
  const pocType = r.ue()
  if (pocType === 0) r.ue()
  else if (pocType === 1) throw new Error('POC type 1 is not handled')
  r.ue()
  r.skip(1)
  r.ue()
  r.ue()
  if (!r.flag()) r.skip(1) // frame_mbs_only_flag
  r.skip(1)
  if (r.flag()) for (let i = 0; i < 4; i++) r.ue()
  return { profile, constraints, level, bitDepth, chroma: CHROMA[chroma], color: r.flag() ? readVuiColor(r) : {} }
}

function hevcParameterSet(hvcc: Uint8Array): Uint8Array | undefined {
  let pos = 23
  for (let i = 0; i < hvcc[22]; i++) {
    const type = hvcc[pos] & 63
    let count = (hvcc[pos + 1] << 8) | hvcc[pos + 2]
    pos += 3
    for (; count > 0; count--) {
      const size = (hvcc[pos] << 8) | hvcc[pos + 1]
      if (type === 33) return hvcc.subarray(pos + 2, pos + 2 + size)
      pos += 2 + size
    }
  }
  return undefined
}

/** Read the SPS of an hvcC box or of an Annex B key frame. */
export function parseHevc(data: Uint8Array): StreamParameters {
  const sps = isAnnexB(data) ? splitNalUnits(data).find((nal) => ((nal[0] >> 1) & 63) === 33) : hevcParameterSet(data)
  if (!sps) throw new Error('no SPS')
  const r = new BitReader(unescape(sps))
  r.skip(16 + 4)
  const subLayers = r.u(3)
  if (subLayers !== 0) throw new Error('sub-layers are not handled')
  r.skip(1 + 3)
  const profile = r.u(5)
  r.skip(32 + 48)
  const level = r.u(8)
  r.ue()
  const chroma = r.ue()
  if (chroma === 3) r.skip(1)
  r.ue()
  r.ue()
  if (r.flag()) for (let i = 0; i < 4; i++) r.ue()
  const bitDepth = r.ue() + 8
  r.ue()
  const pocBits = r.ue() + 4
  r.skip(1)
  for (let i = 0; i < 3; i++) r.ue()
  for (let i = 0; i < 6; i++) r.ue()
  if (r.flag() && r.flag()) throw new Error('scaling lists are not handled')
  r.skip(2)
  if (r.flag()) {
    r.skip(8)
    r.ue()
    r.ue()
    r.skip(1)
  }
  if (r.ue() !== 0) throw new Error('reference picture sets in the SPS are not handled')
  if (r.flag()) {
    for (let i = r.ue(); i > 0; i--) r.skip(pocBits + 1)
  }
  r.skip(2)
  return { profile, level, bitDepth, chroma: CHROMA[chroma], color: r.flag() ? readVuiColor(r) : {} }
}

/** Matrix code points for the color_space field of VP9. */
const VP9_MATRIX = [undefined, 5, 1, 6, 7, 9, undefined, 0]

export interface Vp9Frame extends StreamParameters {
  isKey: boolean
  baseQIndex: number
}

/** Read the uncompressed header of a VP9 frame. */
export function parseVp9(data: Uint8Array): Vp9Frame {
  const r = new BitReader(data)
  r.skip(2)
  const profile = r.u(1) | (r.u(1) << 1)
  if (profile === 3) r.skip(1)
  if (r.flag()) throw new Error('show_existing_frame has no header')
  const isKey = !r.flag()
  const showFrame = r.flag()
  const errorResilient = r.flag()
  let bitDepth = 8
  let chroma: StreamParameters['chroma'] = '4:2:0'
  const color: CodedColor = {}

  const readColorConfig = () => {
    if (profile >= 2) bitDepth = r.flag() ? 12 : 10
    const space = r.u(3)
    color.matrix = VP9_MATRIX[space]
    if (space === 7) {
      color.fullRange = true
      chroma = '4:4:4'
      if (profile & 1) r.skip(1)
      return
    }
    color.fullRange = r.flag()
    if (profile & 1) {
      const subsampling = r.u(2)
      chroma = (['4:4:4', '4:4:0', '4:2:2', '4:2:0'] as const)[subsampling]
      r.skip(1)
    }
  }
  const readFrameSize = () => r.skip(32)
  const readRenderSize = () => {
    if (r.flag()) r.skip(32)
  }

  if (isKey) {
    r.skip(24)
    readColorConfig()
    readFrameSize()
    readRenderSize()
  } else {
    const intraOnly = showFrame ? false : r.flag()
    if (!errorResilient) r.skip(2)
    if (intraOnly) {
      r.skip(24)
      if (profile > 0) readColorConfig()
      r.skip(8)
      readFrameSize()
      readRenderSize()
    } else {
      r.skip(8 + 3 * 4)
      let found = false
      for (let i = 0; i < 3 && !found; i++) found = r.flag()
      if (!found) readFrameSize()
      readRenderSize()
      r.skip(1)
      if (!r.flag()) r.skip(2)
    }
  }
  if (!errorResilient) r.skip(2)
  r.skip(2 + 6 + 3)
  if (r.flag() && r.flag()) {
    for (let i = 0; i < 4; i++) if (r.flag()) r.skip(7)
    for (let i = 0; i < 2; i++) if (r.flag()) r.skip(7)
  }
  return { profile, bitDepth, chroma, color, isKey, baseQIndex: r.u(8) }
}

function av1SequenceHeader(data: Uint8Array): Uint8Array {
  for (let pos = 0; pos < data.length;) {
    const type = (data[pos] >> 3) & 15
    const hasExtension = (data[pos] & 4) !== 0
    if ((data[pos] & 2) === 0) throw new Error('OBU without a size field')
    pos += hasExtension ? 2 : 1
    let size = 0
    for (let shift = 0; ; shift += 7) {
      const byte = data[pos++]
      size += (byte & 127) * 2 ** shift
      if ((byte & 128) === 0) break
    }
    if (type === 1) return data.subarray(pos, pos + size)
    pos += size
  }
  throw new Error('no sequence header')
}

/** Read the sequence header of an AV1 key frame. */
export function parseAv1(data: Uint8Array): StreamParameters {
  const r = new BitReader(av1SequenceHeader(data))
  const profile = r.u(3)
  r.skip(1)
  let level = 0
  if (r.flag()) {
    level = r.u(5)
  } else {
    let decoderModel = false
    let delayBits = 0
    if (r.flag()) {
      r.skip(64)
      if (r.flag()) r.uvlc()
      decoderModel = r.flag()
      if (decoderModel) {
        delayBits = r.u(5) + 1
        r.skip(42)
      }
    }
    const initialDisplayDelay = r.flag()
    const points = r.u(5) + 1
    for (let i = 0; i < points; i++) {
      r.skip(12)
      const pointLevel = r.u(5)
      if (i === 0) level = pointLevel
      if (pointLevel > 7) r.skip(1)
      if (decoderModel && r.flag()) r.skip(2 * delayBits + 1)
      if (initialDisplayDelay && r.flag()) r.skip(4)
    }
  }
  const widthBits = r.u(4) + 1
  const heightBits = r.u(4) + 1
  r.skip(widthBits + heightBits)
  if (r.flag()) r.skip(4 + 3) // frame_id_numbers_present_flag
  r.skip(3)
  r.skip(4)
  const orderHint = r.flag()
  if (orderHint) r.skip(2)
  const screenContent = r.flag() ? 2 : r.u(1)
  if (screenContent > 0 && !r.flag()) r.skip(1)
  if (orderHint) r.skip(3)
  r.skip(3)

  const highBitDepth = r.flag()
  const bitDepth = profile === 2 && highBitDepth ? (r.flag() ? 12 : 10) : highBitDepth ? 10 : 8
  const monochrome = profile === 1 ? false : r.flag()
  const color: CodedColor = {}
  if (r.flag()) {
    color.primaries = r.u(8)
    color.transfer = r.u(8)
    color.matrix = r.u(8)
  }
  let chroma: StreamParameters['chroma'] = monochrome ? '4:0:0' : '4:2:0'
  if (color.primaries === 1 && color.transfer === 13 && color.matrix === 0) {
    color.fullRange = true
    chroma = '4:4:4'
  } else {
    color.fullRange = r.flag()
    if (profile === 1) chroma = '4:4:4'
    else if (profile === 2) {
      const x = bitDepth === 12 ? r.u(1) : 1
      const y = bitDepth === 12 && x === 1 ? r.u(1) : 0
      chroma = x === 0 ? '4:4:4' : y === 0 ? '4:2:2' : '4:2:0'
    }
  }
  return { profile, level, bitDepth, chroma, color }
}

/** The settings string x264 writes into the first key frame ("rc=crf mbtree=1 ..."). */
export function x264Settings(keyFrame: Uint8Array): Record<string, string> {
  const text = Buffer.from(keyFrame.buffer, keyFrame.byteOffset, keyFrame.byteLength).toString('latin1')
  const start = text.indexOf('options: ')
  if (start < 0) throw new Error('no x264 settings in this chunk')
  const end = text.indexOf('\0', start)
  return Object.fromEntries(
    text
      .slice(start + 9, end)
      .split(' ')
      .map((pair) => pair.split('=') as [string, string]),
  )
}

const PRIMARIES: Record<number, string> = { 1: 'bt709', 5: 'bt470bg', 6: 'smpte170m', 9: 'bt2020', 12: 'smpte432' }
const TRANSFERS: Record<number, string> = {
  1: 'bt709',
  6: 'smpte170m',
  8: 'linear',
  13: 'iec61966-2-1',
  16: 'pq',
  18: 'hlg',
}
const MATRICES: Record<number, string> = { 0: 'rgb', 1: 'bt709', 5: 'bt470bg', 6: 'smpte170m', 9: 'bt2020-ncl' }

/** Coded colour tags in WebCodecs names. */
export function colorNames(color: CodedColor): VideoColorSpaceInit {
  const name = (table: Record<number, string>, value?: number) => (value === undefined ? undefined : table[value])
  return {
    primaries: name(PRIMARIES, color.primaries),
    transfer: name(TRANSFERS, color.transfer),
    matrix: name(MATRICES, color.matrix),
    fullRange: color.fullRange,
  } as VideoColorSpaceInit
}
