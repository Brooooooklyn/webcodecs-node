/**
 * VideoFrame takes every AllowSharedBufferSource: any TypedArray, a DataView, an ArrayBuffer or a
 * SharedArrayBuffer, as constructor data and as copyTo() destination.
 *
 * The detach and resize rules for a Uint8Array destination are in video-frame-copyto-detach.spec.ts.
 */

import test from 'ava'

import {
  EncodedVideoChunk,
  VideoDecoder,
  VideoFrame,
  type AllowSharedBufferSource,
  type VideoFrameBufferInit,
} from '../index.js'
import { collectingDecoder, encodeVideo } from './helpers/video-chunks.js'

const SENTINEL = 0xa5
// 16 bytes on each side of the view: aligned for every element type.
const MARGIN = 16

const typedArrays = [
  Int8Array,
  Uint8Array,
  Uint8ClampedArray,
  Int16Array,
  Uint16Array,
  Int32Array,
  Uint32Array,
  Float32Array,
  Float64Array,
  BigInt64Array,
  BigUint64Array,
]

interface Case {
  name: string
  /** The whole backing store: MARGIN bytes, `size` bytes of data, MARGIN bytes. */
  bytes: Uint8Array
  source: AllowSharedBufferSource
  margin: number
}

/** Every kind of BufferSource over `size` bytes of its own memory. `size` is a multiple of 8. */
function bufferSources(size: number): Case[] {
  const cases: Case[] = []
  for (const Backing of [ArrayBuffer, SharedArrayBuffer]) {
    const add = (name: string, margin: number, source: (backing: ArrayBuffer) => AllowSharedBufferSource) => {
      const backing = new Backing(size + 2 * margin) as ArrayBuffer
      cases.push({ name, bytes: new Uint8Array(backing), source: source(backing), margin })
    }
    for (const View of typedArrays) {
      const length = size / View.BYTES_PER_ELEMENT
      add(`${View.name} on ${Backing.name}`, MARGIN, (backing) => new View(backing, MARGIN, length))
    }
    add(`DataView on ${Backing.name}`, MARGIN, (backing) => new DataView(backing, MARGIN, size))
    add(`Buffer on ${Backing.name}`, MARGIN, (backing) => Buffer.from(backing, MARGIN, size))
    add(Backing.name, 0, (backing) => backing)
  }
  return cases
}

const I420: VideoFrameBufferInit = { format: 'I420', codedWidth: 16, codedHeight: 16, timestamp: 0 }
const I420_SIZE = 384
const pattern = (size: number) => Uint8Array.from({ length: size }, (_, i) => (i * 37 + 11) & 255)

async function pixels(frame: VideoFrame): Promise<Uint8Array> {
  const bytes = new Uint8Array(frame.allocationSize())
  await frame.copyTo(bytes)
  return bytes
}

const detach = (buffer: ArrayBuffer) => structuredClone(buffer, { transfer: [buffer] })

const ResizableArrayBuffer = ArrayBuffer as unknown as new (
  length: number,
  options: { maxByteLength: number },
) => ArrayBuffer
const GrowableSharedArrayBuffer = SharedArrayBuffer as unknown as new (
  length: number,
  options: { maxByteLength: number },
) => SharedArrayBuffer

for (const { name, bytes, source, margin } of bufferSources(I420_SIZE)) {
  test(`new VideoFrame reads the bytes of a ${name}`, async (t) => {
    const expected = pattern(I420_SIZE)
    bytes.fill(SENTINEL)
    bytes.set(expected, margin)
    const frame = new VideoFrame(source, I420)
    // The frame has its own copy.
    bytes.fill(0)
    t.deepEqual(await pixels(frame), expected)
    frame.close()
  })
}

for (const { name, bytes, source, margin } of bufferSources(I420_SIZE)) {
  test(`copyTo writes only the bytes of a ${name}`, async (t) => {
    const expected = pattern(I420_SIZE)
    const frame = new VideoFrame(expected, I420)
    bytes.fill(SENTINEL)
    const result = frame.copyTo(source)
    // Like Chrome, the bytes are there when copyTo returns.
    const written = bytes.slice()
    await result
    t.deepEqual(written.subarray(margin, margin + I420_SIZE), expected)
    const outside = [...written.subarray(0, margin), ...written.subarray(margin + I420_SIZE)]
    t.true(outside.every((byte) => byte === SENTINEL))
    frame.close()
  })
}

for (const { name, bytes, source, margin } of bufferSources(4 * 4 * 4)) {
  test(`copyTo converts to RGBA into a ${name}`, async (t) => {
    // Grey, so that the result does not depend on the matrix.
    const grey = new Uint8Array(24).fill(128)
    grey.fill(126, 0, 16)
    const frame = new VideoFrame(grey, { format: 'I420', codedWidth: 4, codedHeight: 4, timestamp: 0 })
    const expected = new Uint8Array(64)
    await frame.copyTo(expected, { format: 'RGBA' })
    t.deepEqual([...expected.subarray(0, 4)], [128, 128, 128, 255])
    await frame.copyTo(source, { format: 'RGBA' })
    t.deepEqual(bytes.slice(margin, margin + 64), expected)
    frame.close()
  })
}

for (const Backing of [ArrayBuffer, SharedArrayBuffer]) {
  test(`a layout with padding: rows in an ${Backing.name} are found, and bytes between them are left alone`, async (t) => {
    const layout = [
      { offset: 8, stride: 8 },
      { offset: 48, stride: 4 },
      { offset: 60, stride: 5 },
    ]
    const rows = [
      ...[0, 1, 2, 3].map((row) => [8 + 8 * row, 4]),
      ...[0, 1].map((row) => [48 + 4 * row, 2]),
      ...[0, 1].map((row) => [60 + 5 * row, 2]),
    ]
    const packed = pattern(24)
    const expected = new Uint8Array(72).fill(SENTINEL)
    let next = 0
    for (const [start, length] of rows) {
      expected.set(packed.subarray(next, next + length), start)
      next += length
    }
    const init: VideoFrameBufferInit = { format: 'I420', codedWidth: 4, codedHeight: 4, timestamp: 0 }

    const input = new Backing(72)
    new Uint8Array(input).set(expected)
    const frame = new VideoFrame(new DataView(input), { ...init, layout })
    t.deepEqual(await pixels(frame), packed)

    const output = new Backing(72)
    new Uint8Array(output).fill(SENTINEL)
    t.deepEqual(await frame.copyTo(output, { layout }), layout)
    t.deepEqual(new Uint8Array(output.slice(0)), expected)
    frame.close()
  })
}

test('the data is read after the init getters ran, like in Chrome', async (t) => {
  const data = pattern(I420_SIZE)
  const rewritten = new VideoFrame(data.buffer, {
    ...I420,
    get duration() {
      data.fill(9)
      return 0
    },
  })
  t.true((await pixels(rewritten)).every((byte) => byte === 9))
  rewritten.close()

  const gone = new Float32Array(I420_SIZE / 4)
  t.throws(
    () =>
      new VideoFrame(gone, {
        ...I420,
        get duration() {
          detach(gone.buffer)
          return 0
        },
      }),
    { instanceOf: TypeError, message: 'data is detached' },
  )
})

test('detached and too small data throw a TypeError', (t) => {
  const detached = new ArrayBuffer(I420_SIZE)
  detach(detached)
  t.throws(() => new VideoFrame(detached, I420), { instanceOf: TypeError, message: 'data is detached' })
  t.throws(() => new VideoFrame(new Uint16Array(I420_SIZE / 2 - 1), I420), {
    instanceOf: TypeError,
    message: `data is too small: need ${I420_SIZE} bytes, got ${I420_SIZE - 2}`,
  })
})

test('a value that is not a source throws before the init is read', (t) => {
  let reads = 0
  const init = {
    get format() {
      reads++
      return 'I420'
    },
  }
  for (const source of [null, undefined, 5, 'abc', {}, [1, 2, 3], { buffer: new ArrayBuffer(8), byteLength: 8 }]) {
    t.throws(() => new VideoFrame(source as never, init as never), {
      instanceOf: TypeError,
      message: /must be a VideoFrame, a Canvas, or a BufferSource/,
    })
  }
  t.is(reads, 0)
})

test('copyTo rejects a detached, resizable or small buffer of any kind with a TypeError', async (t) => {
  const frame = new VideoFrame(pattern(I420_SIZE), I420)
  const detached = new ArrayBuffer(I420_SIZE)
  detach(detached)
  const resizable = new ResizableArrayBuffer(I420_SIZE, { maxByteLength: 2 * I420_SIZE })
  const growable = new GrowableSharedArrayBuffer(I420_SIZE, { maxByteLength: 2 * I420_SIZE })
  for (const [destination, message] of [
    [detached, 'destination is detached'],
    [resizable, 'The provided ArrayBufferView value must not be resizable.'],
    [new DataView(resizable), 'The provided ArrayBufferView value must not be resizable.'],
    [growable, 'The provided ArrayBufferView value must not be resizable.'],
    [new Float64Array(47), `destination buffer too small: need ${I420_SIZE} bytes, got 376`],
    [new SharedArrayBuffer(8), `destination buffer too small: need ${I420_SIZE} bytes, got 8`],
  ] as const) {
    await t.throwsAsync(frame.copyTo(destination), { instanceOf: TypeError, message })
  }
  frame.close()
})

test('codedWidth and codedHeight are checked, not wrapped to 32 bits', (t) => {
  const data = new Uint8Array(64)
  const outside = (member: string) =>
    `Failed to read the '${member}' property from 'VideoFrameBufferInit': Value is outside the 'unsigned long' value range.`
  for (const [codedWidth, codedHeight, message] of [
    [2 ** 32 + 2, 2, outside('codedWidth')],
    [2, -1, outside('codedHeight')],
    [NaN, 2, /codedWidth/],
    // 65536 x 65536 x 4 is 2^34: 0 in 32 bits.
    [65536, 65536, 'Coded size 65536 x 65536 exceeds implementation limit.'],
  ] as const) {
    t.throws(() => new VideoFrame(data, { format: 'RGBA', codedWidth, codedHeight, timestamp: 0 }), {
      instanceOf: TypeError,
      message,
    })
  }
  t.throws(
    () =>
      new VideoFrame(data, {
        format: 'RGBA',
        codedWidth: 2,
        codedHeight: 2,
        timestamp: 0,
        layout: [{ offset: 2 ** 32, stride: 8 }],
      }),
    { instanceOf: TypeError },
  )
})

test('VideoDecoder takes a description of any kind, and rejects anything else', async (t) => {
  const { config, chunks } = await encodeVideo(
    { codec: 'avc1.42001E', width: 64, height: 64, avc: { format: 'avc' } },
    2,
  )
  const description = new Uint8Array(config.description as ArrayBuffer)
  const size = description.length
  const shared = new SharedArrayBuffer(size)
  new Uint8Array(shared).set(description)
  // An odd length does not fit wider elements, so use views of single bytes.
  const sources: AllowSharedBufferSource[] = [
    description.slice(),
    description.slice().buffer,
    new DataView(description.slice().buffer),
    new Int8Array(description.slice().buffer),
    new Uint8ClampedArray(description.slice().buffer),
    shared,
    new DataView(shared),
  ]
  for (const source of sources) {
    const { decoder, frames, errors, close } = collectingDecoder()
    decoder.configure({ ...config, description: source })
    for (const chunk of chunks) decoder.decode(chunk)
    await decoder.flush()
    t.deepEqual(errors, [])
    t.is(frames.length, chunks.length)
    close()
  }

  const decoder = new VideoDecoder({ output: (frame) => frame.close(), error: () => {} })
  for (const bad of [null, 'avcC', 5, {}, [1, 2, 3]]) {
    const invalid = { ...config, description: bad as never }
    const message =
      "Failed to read the 'description' property from 'VideoDecoderConfig': The provided value must be an ArrayBuffer, SharedArrayBuffer, TypedArray or DataView"
    t.throws(() => decoder.configure(invalid), { instanceOf: TypeError, message })
    await t.throwsAsync(VideoDecoder.isConfigSupported(invalid), { instanceOf: TypeError, message })
  }
  t.is(decoder.state, 'unconfigured')
  decoder.close()
})

test('EncodedVideoChunk takes a SharedArrayBuffer and copies to one', (t) => {
  const data = new SharedArrayBuffer(8)
  new Uint8Array(data).set([1, 2, 3, 4, 5, 6, 7, 8])
  const chunk = new EncodedVideoChunk({ type: 'key', timestamp: 0, data })
  const output = new SharedArrayBuffer(8)
  chunk.copyTo(output)
  t.deepEqual([...new Uint8Array(output)], [1, 2, 3, 4, 5, 6, 7, 8])
})
