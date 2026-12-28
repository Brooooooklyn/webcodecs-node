/**
 * Members of the W3C dictionaries that the addon reads must be in the types as well: the literals
 * below have no casts, so `tsc` checks them.
 */

import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import {
  AudioData,
  type AudioDataInit,
  AudioDecoder,
  type AudioDecoderInit,
  AudioEncoder,
  type AudioEncoderInit,
  type DemuxerChunk,
  EncodedAudioChunk,
  EncodedVideoChunk,
  type EncodedVideoChunkMetadataJs,
  ImageDecoder,
  Mp4Demuxer,
  type Mp4DemuxerInit,
  Mp4Muxer,
  VideoColorSpace,
  VideoDecoder,
  type VideoDecoderInit,
  VideoEncoder,
  type VideoEncoderInit,
  VideoFrame,
  type VideoFrameBufferInit,
  WebMMuxer,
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

test('the decoderConfig of a chunk for a muxer has what the pictures are shown with', (t) => {
  const muxer = new WebMMuxer()
  muxer.addVideoTrack({ codec: 'vp8', width: 320, height: 240 })
  const chunk = new EncodedVideoChunk({ type: 'key', timestamp: 0, data: Uint8Array.of(0) })
  const metadata: EncodedVideoChunkMetadataJs = {
    decoderConfig: { displayAspectWidth: 16, displayAspectHeight: 9, rotation: 90, flip: true },
  }
  t.notThrows(() => muxer.addVideoChunk(chunk, metadata))
  muxer.close()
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

test('the decoderConfig of an AudioEncoder configures an AudioDecoder and a muxer', async (t) => {
  let decoded = 0
  const decoder = new AudioDecoder({
    output: (data) => {
      decoded += data.numberOfFrames
      data.close()
    },
    error: (error) => t.fail(error.message),
  })
  const muxer = new Mp4Muxer()
  const encoder = new AudioEncoder({
    output: (chunk, metadata) => {
      if (metadata?.decoderConfig) {
        decoder.configure(metadata.decoderConfig)
        muxer.addAudioTrack(metadata.decoderConfig)
      }
      decoder.decode(chunk)
      muxer.addAudioChunk(chunk)
    },
    error: (error) => t.fail(error.message),
  })
  encoder.configure({ codec: 'mp4a.40.2', sampleRate: 48000, numberOfChannels: 2 })
  const init = { format: 'f32-planar', sampleRate: 48000, numberOfFrames: 4800, numberOfChannels: 2 } as const
  const data = new AudioData({ ...init, timestamp: 0, data: new Float32Array(9600) })
  encoder.encode(data)
  data.close()
  await encoder.flush()
  await decoder.flush()
  t.true(decoded >= 4800)
  t.true(muxer.finalize().byteLength > 0)
  encoder.close()
  decoder.close()
  muxer.close()
})

test('AudioDataInit.data accepts SharedArrayBuffer and Uint8Array<SharedArrayBuffer>', (t) => {
  const fromSabInit: AudioDataInit = {
    format: 'f32',
    sampleRate: 48000,
    numberOfFrames: 4,
    numberOfChannels: 1,
    timestamp: 0,
    data: shared(new Uint8Array(16)),
  }
  const sharedView: Uint8Array<SharedArrayBuffer> = new Uint8Array(new SharedArrayBuffer(16))
  const fromViewInit: AudioDataInit = {
    format: 'f32',
    sampleRate: 48000,
    numberOfFrames: 4,
    numberOfChannels: 1,
    timestamp: 0,
    data: sharedView,
  }
  const fromSab = new AudioData(fromSabInit)
  const fromView = new AudioData(fromViewInit)
  t.is(fromSab.numberOfFrames, 4)
  t.is(fromView.numberOfFrames, 4)
  fromSab.close()
  fromView.close()
})

test('VideoColorSpace.toJSON() returns typed fields without casting', (t) => {
  const colorSpace = new VideoColorSpace({
    primaries: 'bt709',
    transfer: 'iec61966-2-1',
    matrix: 'rgb',
    fullRange: true,
  })
  const json = colorSpace.toJSON()
  t.is(json.primaries, 'bt709')
  t.is(json.transfer, 'iec61966-2-1')
  t.is(json.matrix, 'rgb')
  t.is(json.fullRange, true)
})

test('codec init types, Mp4DemuxerInit callbacks, DemuxerChunk narrowing, and ImageDecoder.completed typecheck', async (t) => {
  const videoEncoderInit: VideoEncoderInit = { output: () => {}, error: () => {} }
  const videoDecoderInit: VideoDecoderInit = { output: (frame) => frame.close(), error: () => {} }
  const audioEncoderInit: AudioEncoderInit = { output: () => {}, error: () => {} }
  const audioDecoderInit: AudioDecoderInit = { output: (data) => data.close(), error: () => {} }
  const codecs = [
    new VideoEncoder(videoEncoderInit),
    new VideoDecoder(videoDecoderInit),
    new AudioEncoder(audioEncoderInit),
    new AudioDecoder(audioDecoderInit),
  ]
  for (const codec of codecs) {
    t.is(codec.state, 'unconfigured')
    codec.close()
  }

  const videoChunks: EncodedVideoChunk[] = []
  const audioChunks: EncodedAudioChunk[] = []
  const syncInit: Mp4DemuxerInit = {
    videoOutput: (chunk) => videoChunks.push(chunk),
    audioOutput: (chunk) => audioChunks.push(chunk),
    error: () => {},
  }
  const asyncInit: Mp4DemuxerInit = {
    videoOutput: async (chunk) => {
      videoChunks.push(chunk)
    },
    audioOutput: async (chunk) => {
      audioChunks.push(chunk)
    },
    error: () => {},
  }
  const syncDemuxer = new Mp4Demuxer(syncInit)
  const asyncDemuxer = new Mp4Demuxer(asyncInit)
  await syncDemuxer.load(fileURLToPath(new URL('fixtures/small_buck_bunny.mp4', import.meta.url)))
  let narrowedVideo = 0
  let narrowedAudio = 0
  for await (const chunk of syncDemuxer) {
    const typed: DemuxerChunk = chunk
    if (typed.chunkType === 'video') {
      const video: EncodedVideoChunk = typed.videoChunk
      narrowedVideo += video.byteLength > 0 ? 1 : 0
    } else {
      const audio: EncodedAudioChunk = typed.audioChunk
      narrowedAudio += audio.byteLength > 0 ? 1 : 0
    }
    if (narrowedVideo > 0 && narrowedAudio > 0) break
  }
  t.true(narrowedVideo > 0)
  t.true(narrowedAudio > 0)
  syncDemuxer.close()
  asyncDemuxer.close()

  const png = readFileSync(fileURLToPath(new URL('fixtures/test.png', import.meta.url)))
  const images = new ImageDecoder({ type: 'image/png', data: png })
  const completed: Promise<void> = images.completed
  await completed
  t.true(images.complete)
  images.close()
})
