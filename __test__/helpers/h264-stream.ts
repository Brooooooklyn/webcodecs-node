/**
 * Writes tiny H.264 streams by hand, for what no encoder here makes: any output order, with a
 * sequence parameter set that announces nothing.
 */

import { EncodedVideoChunk } from '../../index.js'

class Bits {
  private bits = ''

  u(value: number, count: number): this {
    if (count > 0) this.bits += value.toString(2).padStart(count, '0')
    return this
  }

  ue(value: number): this {
    const code = (value + 1).toString(2)
    return this.u(0, code.length - 1).u(value + 1, code.length)
  }

  align(): this {
    return this.u(0, -this.bits.length & 7)
  }

  /** A NAL unit with a start code. No payload here has two zero bytes to escape. */
  nal(header: number): Buffer {
    this.u(1, 1).align()
    const bytes = this.bits.match(/.{8}/g)!.map((byte) => Number.parseInt(byte, 2))
    return Buffer.from([0, 0, 0, 1, header, ...bytes])
  }
}

interface H264StreamOptions {
  /** profile_idc, by default 77: Main */
  profile?: number
  /** max_num_ref_frames */
  refs: number
  /** Rows of the 16 that are cropped off at the bottom, an even number */
  crop?: number
  /** aspect_ratio_idc, for example 14: pixels of 4:3 */
  pixelAspect?: number
  /** The id of the SPS and of the PPS */
  id?: number
}

/** The gray value of picture `n` */
const pictureLuma = (n: number): number => 20 + n * 4

/**
 * One Annex B chunk per entry of `pocs`: a 16x16 intra picture with that picture order count, whose
 * timestamp is `poc * 1000`. All refer to nothing, but are kept as references.
 */
export function h264Stream(
  pocs: number[],
  { profile = 77, refs, crop = 0, pixelAspect = 0, id = 0 }: H264StreamOptions,
): EncodedVideoChunk[] {
  const sps = new Bits()
    .u(profile, 8)
    .u(0, 8)
    .u(30, 8) // level 3: MaxDpbFrames is 16 for this size
    .ue(id)
    .ue(4) // 8 bits of frame_num
    .ue(0)
    .ue(4) // 8 bits of pic_order_cnt_lsb
    .ue(refs)
    .u(0, 1)
    .ue(0)
    .ue(0)
    .u(0b11, 2) // frames only, direct_8x8_inference
    .u(crop ? 1 : 0, 1)
  if (crop)
    sps
      .ue(0)
      .ue(0)
      .ue(0)
      .ue(crop / 2)
  sps.u(pixelAspect ? 1 : 0, 1)
  // The VUI has only the shape of a pixel
  if (pixelAspect) sps.u(1, 1).u(pixelAspect, 8).u(0, 8)
  const spsNal = sps.nal(0x67)
  const pps = new Bits().ue(id).ue(id).u(0, 2).ue(0).ue(0).ue(0).u(0, 3).ue(0).ue(0).ue(0).u(0, 3).nal(0x68)

  return pocs.map((poc, n) => {
    const idr = n === 0
    const slice = new Bits().ue(0).ue(7).ue(id).u(n, 8)
    if (idr) slice.ue(0)
    slice.u(poc, 8).u(0, idr ? 2 : 1) // no reference picture marking
    slice.ue(0).ue(25).align() // qp delta, then an I_PCM macroblock
    for (let i = 0; i < 256; i++) slice.u(pictureLuma(n), 8)
    for (let i = 0; i < 128; i++) slice.u(128, 8)
    const data = slice.nal(idr ? 0x65 : 0x41)
    return new EncodedVideoChunk({
      type: idr ? 'key' : 'delta',
      timestamp: poc * 1000,
      data: idr ? Buffer.concat([spsNal, pps, data]) : data,
    })
  })
}

/** An avcC with a High profile SPS that does not say whether the stream reorders pictures. */
export function silentAvcc(): Uint8Array {
  // 160x96, no VUI
  const bits = '1 010 1 1 0 0 1 1 1 00101 0 0001010 00110 1 1 0 0 1'.replaceAll(' ', '').padEnd(40, '0')
  const sps = [0x67, 0x64, 0, 0x1f, ...bits.match(/.{8}/g)!.map((byte) => Number.parseInt(byte, 2))]
  const pps = [0x68, 0xee, 0x3c, 0x80]
  return Uint8Array.from([1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, sps.length, ...sps, 1, 0, pps.length, ...pps])
}
