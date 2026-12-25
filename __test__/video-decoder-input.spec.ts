/**
 * Chunks that are not what a VideoDecoder needs: each gives an error, not a flush() that resolves
 * without frames, and none hangs the decoder or makes it grow.
 */

import { readFileSync } from 'node:fs'

import test from 'ava'
import type { ExecutionContext } from 'ava'

import { EncodedVideoChunk, ImageDecoder, VideoDecoder, WebMDemuxer, WebMMuxer } from '../index.js'
import type { VideoDecoderConfig } from '../index.js'
import { hasPatchedEncoders } from './helpers/ffmpeg-archive.js'
import { h264Stream } from './helpers/h264-stream.js'
import {
  chunkData,
  collectingDecoder,
  copyChunk,
  encodeVideo,
  planeAverages,
  videoCodecs,
} from './helpers/video-chunks.js'

const annexb = {
  h264: { ...videoCodecs.h264, avc: { format: 'annexb' } },
  hevc: { ...videoCodecs.hevc, hevc: { format: 'annexb' } },
} as const

/** NAL units with start codes of 3 or 4 bytes */
function splitAnnexb(data: Uint8Array): Buffer[] {
  const bytes = Buffer.from(data).toString('latin1')
  // oxlint-disable-next-line no-control-regex
  const startCode = /\0?\0\0\x01/
  return bytes
    .split(startCode)
    .slice(1)
    .map((nal) => Buffer.from(nal, 'latin1'))
}

const joinAnnexb = (nals: Uint8Array[]) => Buffer.concat(nals.flatMap((nal) => [Buffer.from([0, 0, 0, 1]), nal]))

function joinPrefixed(nals: Uint8Array[]): Buffer {
  const length = (nal: Uint8Array) => Buffer.from(Uint32Array.of(nal.length).buffer).swap32()
  return Buffer.concat(nals.flatMap((nal) => [length(nal), nal]))
}

const nalType = {
  h264: (nal: Uint8Array) => nal[0] & 0x1f,
  hevc: (nal: Uint8Array) => (nal[0] >> 1) & 0x3f,
}

const parameterSets = { h264: { SPS: 7, PPS: 8 }, hevc: { VPS: 32, SPS: 33, PPS: 34 } }

/** The decoder has to end with this error, and flush() must not resolve. */
async function assertFails(
  t: ExecutionContext,
  config: VideoDecoderConfig,
  chunks: EncodedVideoChunk[],
  expected: { name: string; message: RegExp },
) {
  const { decoder, errors, close } = collectingDecoder()
  decoder.configure(config)
  for (const chunk of chunks) decoder.decode(chunk)
  await t.throwsAsync(decoder.flush())
  t.is(errors.length, 1)
  t.is(errors[0].name, expected.name)
  t.regex(errors[0].message, expected.message)
  t.is(decoder.state, 'closed')
  close()
}

// ============================================================================
// Parameter sets
// ============================================================================

for (const name of ['h264', 'hevc'] as const) {
  test(`${name}: a key chunk without its parameter sets needs a description`, async (t) => {
    const { config, chunks } = await encodeVideo(annexb[name], 3)
    const nals = splitAnnexb(chunkData(chunks[0]))
    const { decoder, frames, errors, close } = collectingDecoder()
    decoder.configure(config)

    const missing = { name: 'DataError', message: /parameter sets.*missing.*description field/ }
    const sets = Object.values(parameterSets[name])
    const [...pictures] = nals.filter((nal) => !sets.includes(nalType[name](nal)))
    for (const join of [joinAnnexb, joinPrefixed]) {
      t.throws(() => decoder.decode(copyChunk(chunks[0], { data: join(pictures) })), missing)
    }
    for (const type of sets) {
      const data = joinAnnexb(nals.filter((nal) => nalType[name](nal) !== type))
      t.throws(() => decoder.decode(copyChunk(chunks[0], { data })), missing, `without type ${type}`)
    }
    // Nor is a chunk with nothing else a key frame.
    const data = joinAnnexb(nals.filter((nal) => sets.includes(nalType[name](nal))))
    t.throws(() => decoder.decode(copyChunk(chunks[0], { data })), {
      name: 'DataError',
      message: /key frame is required.*description field/,
    })

    // Once they are known they stay so, until the next configure().
    for (const chunk of chunks) decoder.decode(chunk)
    await decoder.flush()
    const again = copyChunk(chunks[0], { data: joinAnnexb(pictures) })
    decoder.decode(again)
    await decoder.flush()
    t.is(frames.length, 4)
    decoder.configure(config)
    t.throws(() => decoder.decode(again), missing)
    t.deepEqual(errors, [])
    close()
  })

  test(`${name}: length-prefixed chunks with parameter sets need no description`, async (t) => {
    const { config, chunks } = await encodeVideo(annexb[name], 3)
    const { decoder, frames, errors, close } = collectingDecoder()
    decoder.configure(config)
    for (const chunk of chunks) {
      decoder.decode(copyChunk(chunk, { data: joinPrefixed(splitAnnexb(chunkData(chunk))) }))
    }
    await decoder.flush()
    t.deepEqual(errors, [])
    t.is(frames.length, 3)
    close()
  })

  test(`${name}: a chunk whose size makes its start code look like a length is not misread`, async (t) => {
    // 00 00 01 and the first byte of a NAL unit are also a length of 256 to 511, here that of the rest
    // of the chunk. ffmpeg cuts raw streams into chunks that start with 3 bytes.
    const lookAlike = (nals: Buffer[]) => {
      const units = nals.flatMap((nal) => [Buffer.from([0, 0, 1]), nal])
      const size = 4 + 0x100 + nals[0][0]
      const filler = Buffer.alloc(size - Buffer.concat(units).length - 3, 0xff)
      filler.set(name === 'h264' ? [12] : [38 << 1, 1])
      filler[filler.length - 1] = 0x80
      const data = Buffer.concat([...units, Buffer.from([0, 0, 1]), filler])
      t.is(data.readUInt32BE() + 4, data.length)
      return data
    }
    const { config, chunks } = await encodeVideo(annexb[name], 4)
    const { config: described } = await encodeVideo(videoCodecs[name], 1)
    const sets: number[] = Object.values(parameterSets[name])
    const isSei = (nal: Uint8Array) => (name === 'h264' ? [6] : [39, 40]).includes(nalType[name](nal))
    for (const [label, decoderConfig, isNeeded] of [
      ['without a description', config, () => true],
      ['with a description', described, (nal: Uint8Array) => !sets.includes(nalType[name](nal))],
    ] as const) {
      const { decoder, frames, errors, timestamps, close } = collectingDecoder()
      decoder.configure(decoderConfig)
      for (const chunk of chunks) {
        const nals = splitAnnexb(chunkData(chunk)).filter((nal) => isNeeded(nal) && !isSei(nal))
        decoder.decode(copyChunk(chunk, { data: lookAlike(nals) }))
      }
      await decoder.flush()
      t.deepEqual(errors, [], label)
      t.deepEqual(timestamps(), [0, 1000, 2000, 3000], label)
      for (const [n, frame] of frames.entries()) {
        const [luma] = await planeAverages(frame)
        t.true(Math.abs(luma - (32 + n * 8)) < 4, `${label}: ${luma} in picture ${n}`)
      }
      close()
    }
  })
}

/** The bits of a NAL unit behind its two header bytes, without the stop bit */
function payloadBits(nal: Uint8Array): string {
  const payload = Buffer.from(
    Buffer.from(nal.subarray(2))
      .toString('hex')
      .replaceAll(/(?<=^(?:..)*0000)03/g, ''),
    'hex',
  )
  const bits = Array.from(payload, (byte) => byte.toString(2).padStart(8, '0')).join('')
  return bits.slice(0, bits.lastIndexOf('1'))
}

/** A NAL unit whose payload needs no emulation prevention */
function nalOf(header: Uint8Array, bits: string): Buffer {
  const padded = bits + '1' + '0'.repeat(7 - (bits.length % 8))
  const nal = Buffer.concat([header, Uint8Array.from(padded.match(/.{8}/g)!, (byte) => Number.parseInt(byte, 2))])
  if (nal.includes(Buffer.from([0, 0]))) throw new Error('Unexpected zeros')
  return nal
}

async function hevcWithPps(change: (bits: string) => string) {
  const { config, chunks } = await encodeVideo(annexb.hevc, 3)
  const data = joinAnnexb(
    splitAnnexb(chunkData(chunks[0])).map((nal) =>
      nalType.hevc(nal) === 34 ? nalOf(nal.subarray(0, 2), change(payloadBits(nal))) : nal,
    ),
  )
  return { config, chunks: [copyChunk(chunks[0], { data }), ...chunks.slice(1)] }
}

test('hevc: a picture that the decoder leaves out because it is damaged is an error', async (t) => {
  const damaged = { name: 'EncodingError', message: /picture of the chunk with timestamp \d+ is damaged/ }
  // The PPS refers to an SPS that does not exist. FFmpeg leaves out all that needs it.
  const { config, chunks } = await hevcWithPps((bits) => bits.replace(/^11/, '1010'))
  await assertFails(t, config, chunks, damaged)

  // One picture refers to a PPS that does not exist: in the middle, where the next chunk shows it,
  // and at the end, where flush() does.
  const stream = await encodeVideo(annexb.hevc, 5)
  for (const [at, optimizeForLatency] of [
    [2, false],
    [2, true],
    [4, false],
    [4, true],
  ] as const) {
    const nals = splitAnnexb(chunkData(stream.chunks[at]))
    nals.find((nal) => nalType.hevc(nal) < 32)![2] = 0xa8
    const broken = stream.chunks.with(at, copyChunk(stream.chunks[at], { data: joinAnnexb(nals) }))
    await assertFails(t, { ...stream.config, optimizeForLatency }, broken, damaged)
  }
})

test('hevc: a picture parameter set for screen content coding in a stream of another profile', async (t) => {
  const decodesAll = async (config: VideoDecoderConfig, chunks: EncodedVideoChunk[]) => {
    const { decoder, errors, timestamps, close } = collectingDecoder()
    decoder.configure(config)
    for (const chunk of chunks) decoder.decode(chunk)
    await decoder.flush()
    t.deepEqual(errors, [])
    t.deepEqual(timestamps(), [0, 1000, 2000])
    close()
  }
  // pps_scc_extension(), whose first bit is pps_curr_pic_ref_enabled_flag
  const withExtension = (scc: string) => hevcWithPps((bits) => bits.replace(/0$/, '1' + '0001' + '0000' + scc))
  const harmless = await withExtension('0000')
  await decodesAll(harmless.config, harmless.chunks)

  // The pictures may refer to themselves. An FFmpeg without our patches does not ignore that, although
  // the profile does not have it, and would wait for ever.
  const { config, chunks } = await withExtension('1000')
  if (hasPatchedEncoders()) return decodesAll(config, chunks)
  const refused = /screen content coding is not supported/
  await assertFails(t, config, chunks, { name: 'EncodingError', message: refused })

  const sets = splitAnnexb(chunkData(chunks[0])).filter((nal) => [32, 33, 34].includes(nalType.hevc(nal)))
  const { config: plain } = await encodeVideo(videoCodecs.hevc, 1)
  const record = Buffer.from(plain.description as Uint8Array)
  const arrays = sets.map((nal) =>
    Buffer.concat([[0x80 | nalType.hevc(nal), 0, 1, 0, nal.length].map(Number), nal].map((part) => Buffer.from(part))),
  )
  for (const description of [joinAnnexb(sets), Buffer.concat([record.subarray(0, 22), Buffer.from([3]), ...arrays])]) {
    const described = { ...config, description }
    t.false((await VideoDecoder.isConfigSupported(described)).supported)
    await assertFails(t, described, [], { name: 'NotSupportedError', message: refused })
  }
})

// ============================================================================
// More or less than one picture in a chunk
// ============================================================================

const concat = (...chunks: EncodedVideoChunk[]) =>
  copyChunk(chunks[0], { data: Buffer.concat(chunks.map((chunk) => chunkData(chunk))) })

for (const name of ['h264', 'hevc'] as const) {
  test(`${name}: a chunk with two pictures is an error, as in Chrome`, async (t) => {
    const { config, chunks } = await encodeVideo(annexb[name], 3)
    const expected = { name: 'EncodingError', message: /more than one picture/ }
    await assertFails(t, config, [concat(chunks[0], chunks[1]), chunks[2]], expected)
    await assertFails(t, config, [chunks[0], concat(chunks[1], chunks[2])], expected)
  })
}

for (const [name, codec] of Object.entries(videoCodecs)) {
  test(`${name}: the frames of earlier chunks come before the error of one that is refused`, async (t) => {
    const { config, chunks } = await encodeVideo(name in annexb ? annexb[name as keyof typeof annexb] : codec, 7)
    const refused = [copyChunk(chunks[5], { data: new Uint8Array() })]
    if (name in annexb) refused.push(concat(chunks[5], chunks[6]))
    for (const chunk of refused) {
      const { decoder, errors, timestamps, close } = collectingDecoder()
      // Several threads, each of which holds back a picture
      decoder.configure({ ...config, codedWidth: 3840, codedHeight: 2160 })
      for (const good of chunks.slice(0, 5)) decoder.decode(good)
      decoder.decode(chunk)
      await t.throwsAsync(decoder.flush())
      t.deepEqual(timestamps(), [0, 1000, 2000, 3000, 4000])
      t.deepEqual(
        errors.map((error) => error.name),
        ['EncodingError'],
      )
      close()
    }
  })
}

test('av1: a chunk with several temporal units gives the frames of all, as in Chrome', async (t) => {
  const { config, chunks } = await encodeVideo(videoCodecs.av1, 6)
  for (const optimizeForLatency of [false, true]) {
    const { decoder, frames, errors, timestamps, close } = collectingDecoder()
    decoder.configure({ ...config, optimizeForLatency })
    decoder.decode(concat(chunks[0], chunks[1], chunks[2]))
    decoder.decode(concat(chunks[3], chunks[4]))
    decoder.decode(chunks[5])
    // Only a temporal delimiter
    decoder.decode(copyChunk(chunks[5], { data: Uint8Array.of(0x12, 0) }))
    await decoder.flush()
    t.deepEqual(errors, [])
    t.deepEqual(timestamps(), [0, 0, 0, 3000, 3000, 5000])
    t.true(frames.every((frame) => frame.duration === 1000))
    close()
  }
})

test('h264: intra slices alone make no key frame, as in Chrome', async (t) => {
  // An IDR picture first, then pictures of intra slices
  const [first, second] = h264Stream([0, 2], { refs: 1 })
  const sets = splitAnnexb(chunkData(first)).slice(0, 2)
  const { decoder, timestamps, close } = collectingDecoder()
  decoder.configure({ codec: 'avc1.4d001e' })
  const data = Buffer.concat([joinAnnexb(sets), chunkData(second)])
  t.throws(() => decoder.decode(copyChunk(second, { type: 'key', data })), { name: 'DataError' })
  decoder.decode(first)
  decoder.decode(second)
  await decoder.flush()
  t.deepEqual(timestamps(), [0, 2000])
  close()
})

// ============================================================================
// User data
// ============================================================================

// Messages of ITU-T T.35 that FFmpeg's parsers refuse. Nothing of them reaches a VideoFrame, and
// browsers decode the pictures too.
const hdr10Plus = [0xb5, 0, 0x3c, 0, 1, 4]
const userData = {
  'HDR10+ that is padded with zeros': [...hdr10Plus, 1, 0x40, ...Array<number>(1016).fill(0)],
  'HDR10+ that is cut off': [...hdr10Plus, 1, 0x40, 0],
  'HDR10+ without windows': [...hdr10Plus, 1, 0, 0, 0, 0, 0],
  'captions that are cut off': [0xb5, 0, 0x31, 0x47, 0x41, 0x39, 0x34, 3, 0xff],
  'an unknown provider': [0xb5, 1, 2, 3, 4, 5],
}

/** An SEI message with 4 as its type, in an SEI NAL unit */
function userDataSei(header: number[], message: number[]): Buffer {
  const size = [...Array<number>(Math.floor(message.length / 255)).fill(255), message.length % 255]
  const escaped: number[] = []
  for (const byte of [4, ...size, ...message, 0x80]) {
    if (byte <= 3 && escaped.at(-1) === 0 && escaped.at(-2) === 0) escaped.push(3)
    escaped.push(byte)
  }
  return Buffer.from([...header, ...escaped])
}

/** A metadata OBU of the type for ITU-T T.35 */
function userDataObu(message: number[]): Buffer {
  const size = message.length + 2
  return Buffer.from([0x2a, 0x80 | (size & 127), size >> 7, 4, ...message, 0x80])
}

for (const [name, message] of Object.entries(userData)) {
  test(`pictures with user data that the decoder cannot read come out: ${name}`, async (t) => {
    for (const codec of ['h264', 'hevc', 'av1'] as const) {
      const { config, chunks } = await encodeVideo(codec === 'av1' ? videoCodecs.av1 : annexb[codec], 4)
      const { decoder, errors, timestamps, close } = collectingDecoder()
      decoder.configure(config)
      for (const chunk of chunks) {
        let data = chunkData(chunk)
        if (codec === 'av1') {
          // After the temporal delimiter
          data = Buffer.concat([data.subarray(0, 2), userDataObu(message), data.subarray(2)])
        } else {
          const nals = splitAnnexb(data)
          const slice = nals.findIndex((nal) => (codec === 'h264' ? [1, 5].includes(nal[0] & 31) : nal[0] < 64))
          nals.splice(slice, 0, userDataSei(codec === 'h264' ? [6] : [0x4e, 1], message))
          data = joinAnnexb(nals)
        }
        decoder.decode(copyChunk(chunk, { data }))
      }
      await decoder.flush()
      t.deepEqual(errors, [], codec)
      t.deepEqual(timestamps(), [0, 1000, 2000, 3000], codec)
      close()
    }
  })

  test(`av1: user data behind an OBU with the forbidden bit does no harm, as in Chrome: ${name}`, async (t) => {
    const { config, chunks } = await encodeVideo(videoCodecs.av1, 4)
    const { decoder, errors, timestamps, close } = collectingDecoder()
    decoder.configure(config)
    for (const chunk of chunks) {
      const data = chunkData(chunk)
      // Padding. In a key chunk, neither Chrome nor this package finds the key frame behind it.
      const forbidden = Uint8Array.of(0x80 | 0x7a, 0)
      const added = chunk.type === 'key' ? [] : [forbidden, userDataObu(message)]
      decoder.decode(copyChunk(chunk, { data: Buffer.concat([data.subarray(0, 2), ...added, data.subarray(2)]) }))
    }
    await decoder.flush()
    t.deepEqual(errors, [])
    t.deepEqual(timestamps(), [0, 1000, 2000, 3000])
    close()
  })

  test(`an AVIF with user data that the decoder cannot read is decoded: ${name}`, async (t) => {
    const file = readFileSync(new URL('fixtures/avif/s8_420.avif', import.meta.url))
    const obu = userDataObu(message)
    // The only item is the last thing in the file, and begins with a temporal delimiter
    const extent = file.indexOf('iloc') + 4 + 4 + 2 + 2 + 2 + 2 + 2
    const start = file.readUInt32BE(extent)
    file.writeUInt32BE(file.length - start + obu.length, extent + 4)
    const mdat = file.indexOf('mdat') - 4
    file.writeUInt32BE(file.length - mdat + obu.length, mdat)
    const data = Buffer.concat([file.subarray(0, start + 2), obu, file.subarray(start + 2)])
    const decoder = new ImageDecoder({ type: 'image/avif', data })
    const { image } = await decoder.decode()
    t.is(image.format, 'I420')
    image.close()
    decoder.close()
  })
}

// ============================================================================
// Alpha
// ============================================================================

test('vp9: alpha of pictures that are never shown does not pile up', async (t) => {
  const size = { ...videoCodecs.vp9, width: 64, height: 48 }
  const [picture, alpha] = await Promise.all([0, 9].map((n) => encodeVideo(size, 1, n)))
  const alphaSideData = chunkData(alpha.chunks[0])
  const muxer = new WebMMuxer()
  muxer.addVideoTrack({ codec: 'vp09.00.10.08', width: 64, height: 48, alpha: true })
  for (let n = 0; n < 70; n++) {
    muxer.addVideoChunk(copyChunk(picture.chunks[0], { timestamp: n * 1000 }), { alphaSideData })
  }
  const file = Buffer.from(muxer.finalize())
  muxer.close()
  // show_frame = 0, which the muxer does not take
  const shown = chunkData(picture.chunks[0])
  for (let at = file.indexOf(shown); at >= 0; at = file.indexOf(shown, at)) file[at] &= ~2

  const stream: EncodedVideoChunk[] = []
  const demuxer = new WebMDemuxer({ videoOutput: (chunk) => stream.push(chunk), error: (e) => t.fail(e.message) })
  await demuxer.loadBuffer(file)
  await demuxer.demuxAsync()
  demuxer.close()
  t.is(stream.length, 70)
  await assertFails(t, { codec: 'vp09.00.10.08' }, stream, { name: 'EncodingError', message: /alpha/ })
})
