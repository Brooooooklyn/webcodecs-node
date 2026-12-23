/**
 * Members of the W3C dictionaries that the addon reads must be in the types as well: the literals
 * below have no casts, so `tsc` checks them.
 */

import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import {
  AudioDecoder,
  EncodedAudioChunk,
  ImageDecoder,
  VideoEncoder,
  VideoFrame,
  type VideoFrameBufferInit,
} from '../index.js'

/** A SharedArrayBuffer itself, which the specification allows next to views on one. */
function shared(bytes: ArrayLike<number>): SharedArrayBuffer {
  const buffer = new SharedArrayBuffer(bytes.length)
  new Uint8Array(buffer).set(bytes)
  return buffer
}

test('VideoEncoderConfig has contentHint', async (t) => {
  const { supported, config } = await VideoEncoder.isConfigSupported({
    codec: 'vp8',
    width: 320,
    height: 240,
    contentHint: 'text',
  })
  t.true(supported)
  t.is(config.contentHint, 'text')
})

test('VideoFrameBufferInit has rotation and flip', (t) => {
  const init: VideoFrameBufferInit = {
    format: 'I420',
    codedWidth: 2,
    codedHeight: 2,
    timestamp: 0,
    rotation: 90,
    flip: true,
  }
  const frame = new VideoFrame(new Uint8Array(6), init)
  t.deepEqual([frame.rotation, frame.flip], [90, true])
  frame.close()
})

test('audio chunks, descriptions and images may come in shared memory', async (t) => {
  const chunk = new EncodedAudioChunk({ type: 'key', timestamp: 0, data: shared([1, 2, 3]) })
  const copy = new SharedArrayBuffer(3)
  chunk.copyTo(copy)
  t.deepEqual([...new Uint8Array(copy)], [1, 2, 3])

  const decoder = new AudioDecoder({ output: () => t.fail(), error: (error) => t.fail(error.message) })
  const description = shared([0x11, 0x90])
  decoder.configure({ codec: 'mp4a.40.2', sampleRate: 48000, numberOfChannels: 2, description })
  await decoder.flush()
  decoder.close()

  const png = readFileSync(fileURLToPath(new URL('fixtures/test.png', import.meta.url)))
  const images = new ImageDecoder({ type: 'image/png', data: shared(png) })
  const { image } = await images.decode()
  t.true(image.codedWidth > 0)
  image.close()
  images.close()
})
