/**
 * More cases of the `transfer` members than WPT's transfering.https.any.js, which upstream.spec.ts runs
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
