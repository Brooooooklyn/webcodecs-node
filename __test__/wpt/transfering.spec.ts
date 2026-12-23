/**
 * W3C Web Platform Tests - transfering.https.any.js, the VideoFrame and EncodedVideoChunk parts
 *
 * Ported from: https://github.com/web-platform-tests/wpt/blob/master/webcodecs/transfering.https.any.js
 */

import test from 'ava'

import {
  AudioData,
  EncodedAudioChunk,
  EncodedVideoChunk,
  ImageDecoder,
  VideoFrame,
  type VideoFrameBufferInit,
} from '../../index.js'

const RGBA_2X2 = [0xba, 0xdf, 0x00, 0xd0, 0xba, 0xdf, 0x01, 0xd0, 0xba, 0xdf, 0x02, 0xd0, 0xba, 0xdf, 0x03, 0xd0]
const rgbaInit: VideoFrameBufferInit = {
  format: 'RGBA',
  timestamp: 1234,
  codedWidth: 2,
  codedHeight: 2,
  visibleRect: { x: 0, y: 0, width: 2, height: 2 },
}

async function copyVisible(frame: VideoFrame) {
  const options = { rect: { x: 0, y: 0, width: frame.codedWidth, height: frame.codedHeight } }
  const bytes = new Uint8Array(frame.allocationSize(options))
  const layout = await frame.copyTo(bytes, options)
  return { bytes: [...bytes], layout }
}

test('Test transfering ArrayBuffer to VideoFrame', async (t) => {
  const data = new Uint8Array(RGBA_2X2)
  const unused = new ArrayBuffer(123)
  const frame = new VideoFrame(data, { ...rgbaInit, transfer: [data.buffer, unused] })
  t.is(frame.format, 'RGBA')
  t.is(data.length, 0, 'data.length after detach')
  t.is(unused.byteLength, 0, 'unused_buffer after detach')
  t.deepEqual((await copyVisible(frame)).bytes, RGBA_2X2)
  frame.close()
})

test('Test transfering buffers to VideoFrame with uneven samples', async (t) => {
  const data = new Uint8Array([0xaa, 0xbb, 0xcc])
  const frame = new VideoFrame(data, {
    format: 'I420',
    timestamp: 1234,
    codedWidth: 1,
    codedHeight: 1,
    visibleRect: { x: 0, y: 0, width: 1, height: 1 },
    transfer: [data.buffer],
  })
  t.is(data.length, 0, 'data.length after detach')
  const { bytes, layout } = await copyVisible(frame)
  t.deepEqual(layout, [
    { offset: 0, stride: 1 },
    { offset: 1, stride: 1 },
    { offset: 2, stride: 1 },
  ])
  t.deepEqual(bytes, [0xaa, 0xbb, 0xcc])
  frame.close()
})

test('Test transfering detached buffer to VideoFrame', (t) => {
  const data = new Uint8Array(RGBA_2X2)
  const detached = new ArrayBuffer(123)
  structuredClone({ x: detached }, { transfer: [detached] })
  const error = t.throws(() => new VideoFrame(data, { ...rgbaInit, transfer: [data.buffer, detached] }), {
    instanceOf: DOMException,
  })
  t.is(error?.name, 'DataCloneError')
  t.is(data.length, 16, 'data.buffer did not get detached')
})

test('Test transfering view of an ArrayBuffer to VideoFrame', async (t) => {
  const padding = 6
  const buffer = new ArrayBuffer(padding + 16)
  const data = new Uint8Array(buffer, padding)
  data.fill(0xee)
  const frame = new VideoFrame(data, { ...rgbaInit, transfer: [buffer] })
  t.is(data.length, 0, 'data.length after detach')
  t.is(buffer.byteLength, 0, 'arraybuffer after detach')
  t.deepEqual((await copyVisible(frame)).bytes, Array(16).fill(0xee))
  frame.close()
})

test('Test transfering same array buffer twice to VideoFrame', (t) => {
  const data = new Uint8Array(RGBA_2X2)
  const error = t.throws(() => new VideoFrame(data, { ...rgbaInit, transfer: [data.buffer, data.buffer] }), {
    instanceOf: DOMException,
  })
  t.is(error?.name, 'DataCloneError')
  t.is(data.length, 16, 'data.buffer did not get detached')
})

test('Test transfering ArrayBuffer to EncodedVideoChunk', (t) => {
  const bytes = [0xba, 0xdf, 0x00, 0xd0, 0xba, 0xdf, 0x01, 0xd0, 0xba, 0xdf]
  const data = new Uint8Array(bytes)
  const unused = new ArrayBuffer(123)
  const chunk = new EncodedVideoChunk({ type: 'key', timestamp: 0, data, transfer: [data.buffer, unused] })
  t.is(data.length, 0, 'data.length after detach')
  t.is(unused.byteLength, 0, 'unused_buffer after detach')
  const output = new Uint8Array(chunk.byteLength)
  chunk.copyTo(output)
  t.deepEqual([...output], bytes)
})

test('Test throwing VideoFrame constructor does not detach transfer buffers', (t) => {
  const buffer = new ArrayBuffer(32)
  const unused = new ArrayBuffer(16)
  t.throws(
    () =>
      new VideoFrame(buffer, {
        format: 'I420',
        codedWidth: 4,
        codedHeight: 4,
        displayWidth: 0,
        displayHeight: 4,
        timestamp: 0,
        transfer: [buffer, unused],
      }),
    { instanceOf: TypeError },
  )
  t.is(buffer.byteLength, 32, 'buffer should not be detached')
  t.is(unused.byteLength, 16, 'unused_buffer should not be detached')
})

// ============================================================================
// Not in WPT
// ============================================================================

/** Every constructor whose init has a `transfer` member. */
const CONSTRUCTORS: Record<string, (data: ArrayBuffer | Uint8Array, transfer: unknown) => unknown> = {
  VideoFrame: (data, transfer) => new VideoFrame(data, { ...rgbaInit, transfer: transfer as never }),
  EncodedVideoChunk: (data, transfer) =>
    new EncodedVideoChunk({ type: 'key', timestamp: 0, data, transfer: transfer as never }),
  EncodedAudioChunk: (data, transfer) =>
    new EncodedAudioChunk({ type: 'key', timestamp: 0, data, transfer: transfer as never }),
  AudioData: (data, transfer) =>
    new AudioData({
      format: 'u8',
      sampleRate: 48_000,
      numberOfFrames: 16,
      numberOfChannels: 1,
      timestamp: 0,
      data,
      transfer: transfer as never,
    }),
  ImageDecoder: (data, transfer) =>
    new ImageDecoder({ type: 'image/png', data, transfer: transfer as never } as never).close(),
}

for (const [name, construct] of Object.entries(CONSTRUCTORS)) {
  test(`${name}: transfer takes any iterable of ArrayBuffers and nothing else`, (t) => {
    const taken = new ArrayBuffer(8)
    construct(new Uint8Array(16), new Set([taken]))
    t.is(taken.byteLength, 0)

    const kept = new ArrayBuffer(16)
    for (const transfer of [null, 5, 'abc', {}, [new Uint8Array(kept)], [kept, new SharedArrayBuffer(8)], [null]]) {
      t.throws(() => construct(kept, transfer), { instanceOf: TypeError })
    }
    t.is(kept.byteLength, 16)
  })

  test(`${name}: transfer cannot take the memory that small Node.js Buffers share`, (t) => {
    // Detaching that pool would empty every other Buffer in it.
    const neighbour = Buffer.from('neighbour')
    const data = Buffer.from(RGBA_2X2)
    if (data.buffer !== neighbour.buffer) {
      t.fail('the two Buffers do not share the pool: this test needs new values')
    }
    const own = new ArrayBuffer(8)
    const error = t.throws(() => construct(data, [own, data.buffer]), { instanceOf: DOMException })
    t.is(error?.name, 'DataCloneError')
    t.is(neighbour.toString(), 'neighbour')
    t.is(own.byteLength, 8)
  })
}

test('an ImageDecoder that reads a stream takes the buffers too', (t) => {
  const taken = new ArrayBuffer(8)
  // It ends, since a decoder waits for its stream even after close()
  const data = new ReadableStream<Uint8Array>({ start: (controller) => controller.close() })
  const decoder = new ImageDecoder({ type: 'image/png', data, transfer: [taken] } as never)
  t.is(taken.byteLength, 0)
  decoder.close()
  const other = new ReadableStream<Uint8Array>()
  const twice = new ArrayBuffer(8)
  t.throws(() => new ImageDecoder({ type: 'image/png', data: other, transfer: [twice, twice] } as never), {
    instanceOf: DOMException,
  })
  t.is(twice.byteLength, 8)
  t.false(other.locked)
})
