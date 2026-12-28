/**
 * Uses the globals of '@napi-rs/webcodecs/polyfill' in types. `tsc -b` checks this file with
 * lib.dom.d.ts and without it (`tsconfig.*.json` here), and polyfill.d.ts with it. It never runs.
 */

import * as webcodecs from '../../index.js'
import { Mp4Demuxer, Mp4Muxer } from '../../index.js'

import '../../polyfill.js'

type EncodedVideoChunkOutputCallback = (chunk: EncodedVideoChunk, metadata?: EncodedVideoChunkMetadata) => void

export function encode(source: Uint8Array, output: (chunk: EncodedVideoChunk) => void) {
  const config: VideoEncoderConfig = { codec: 'avc1.42001f', width: 320, height: 240, avc: { format: 'annexb' } }
  const options: VideoEncoderEncodeOptions = { keyFrame: true }
  const layout: PlaneLayout[] = [{ offset: 0, stride: 1280 }]
  const init: VideoFrameBufferInit = { format: 'RGBA', codedWidth: 320, codedHeight: 240, timestamp: 0, layout }
  let decoderConfig: VideoDecoderConfig | undefined

  const callbacks: VideoEncoderInit = {
    output(chunk: EncodedVideoChunk, metadata?: EncodedVideoChunkMetadata) {
      decoderConfig = metadata?.decoderConfig
      output(chunk)
    },
    error: (error) => console.error(error.name),
  }
  const encoder: VideoEncoder = new VideoEncoder(callbacks)
  encoder.configure(config)
  const frame: VideoFrame = new VideoFrame(source, init)
  encoder.encode(frame, options)
  frame.close()
  return { encoder, decoderConfig }
}

export async function transcode(description: Uint8Array, chunks: EncodedAudioChunk[]) {
  const support: AudioDecoderSupport = await AudioDecoder.isConfigSupported({
    codec: 'mp4a.40.2',
    sampleRate: 48000,
    numberOfChannels: 2,
    description,
  })
  const callbacks: AudioDecoderInit = { output: (data: AudioData) => data.close(), error: () => {} }
  const decoder: AudioDecoder = new globalThis.AudioDecoder(callbacks)
  if (support.supported && support.config) decoder.configure(support.config as AudioDecoderConfig)
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush()
}

export async function image(init: ImageDecoderInit): Promise<number> {
  const decoder: ImageDecoder = new ImageDecoder(init)
  const { image }: ImageDecodeResult = await decoder.decode({ frameIndex: 0 })
  const tracks: ImageTrackList = decoder.tracks
  const track: ImageTrack | null = tracks.selectedTrack
  const colors: VideoColorSpace = image.colorSpace
  const rect: DOMRectReadOnly | null = image.visibleRect
  return (track?.frameCount ?? 0) + (rect?.width ?? 0) + (colors.fullRange ? 1 : 0)
}

/** What the package gives out goes into the globals and into functions for them, such as those of other muxers. */
export async function remux(file: Uint8Array, output: EncodedVideoChunkOutputCallback) {
  const muxer = new Mp4Muxer()
  const encoder = new VideoEncoder({ output: (chunk, metadata) => muxer.addVideoChunk(chunk, metadata), error() {} })
  const decoder = new VideoDecoder({ output: (frame) => encoder.encode(frame), error() {} })
  const demuxer = new Mp4Demuxer({ videoOutput: (chunk) => decoder.decode(chunk), error() {} })
  await demuxer.loadBuffer(file)
  if (demuxer.videoDecoderConfig) decoder.configure(demuxer.videoDecoderConfig)
  const audioDecoder = new AudioDecoder({ output: (data) => data.close(), error() {} })
  if (demuxer.audioDecoderConfig) audioDecoder.configure(demuxer.audioDecoderConfig)
  return new webcodecs.VideoEncoder({ output, error() {} })
}

/** Every other name has its members. An unknown one is an error, also where lib.dom.d.ts is missing. */
export type Members = [
  Pick<AacEncoderConfig, 'format'>,
  Pick<AudioDataCopyToOptions, 'planeIndex'>,
  Pick<AudioDataInit, 'numberOfFrames'>,
  Pick<AudioEncoder, 'encodeQueueSize'>,
  Pick<AudioEncoderConfig, 'opus'>,
  Pick<AudioEncoderInit, 'output'>,
  Pick<AudioEncoderSupport, 'config'>,
  Pick<AvcEncoderConfig, 'format'>,
  Pick<DOMRectInit, 'width'>,
  Pick<EncodedAudioChunkInit, 'data'>,
  Pick<EncodedAudioChunkMetadata, 'decoderConfig'>,
  Pick<EncodedVideoChunkInit, 'data'>,
  Pick<ImageDecodeOptions, 'completeFramesOnly'>,
  Pick<OpusEncoderConfig, 'complexity'>,
  Pick<SvcOutputMetadata, 'temporalLayerId'>,
  Pick<VideoColorSpaceInit, 'matrix'>,
  Pick<VideoDecoder, 'decodeQueueSize'>,
  Pick<VideoDecoderInit, 'output'>,
  Pick<VideoDecoderSupport, 'supported'>,
  Pick<VideoEncoderEncodeOptionsForAvc, 'quantizer'>,
  Pick<VideoEncoderSupport, 'config'>,
  Pick<VideoFrameCopyToOptions, 'layout'>,
  Pick<VideoFrameInit, 'timestamp'>,
]

// @ts-expect-error: the types are not `any`
export type Unknown = Pick<VideoFrame, 'unknown'>
