/**
 * Codec strings and pixels of every format an encoder makes: high bit depths, 4:2:2 and 4:4:4,
 * alpha, HDR colours and temporal layers, through encoder, muxer, demuxer and decoder.
 */

import test from 'ava'

import {
  EncodedVideoChunk,
  MkvDemuxer,
  MkvMuxer,
  Mp4Demuxer,
  Mp4Muxer,
  type VideoColorSpaceInit,
  VideoDecoder,
  type VideoDecoderConfig,
  VideoEncoder,
  type VideoEncoderConfig,
  type VideoPixelFormat,
  WebMDemuxer,
  WebMMuxer,
} from '../index.js'
import { demuxAll } from './helpers/containers.js'
import { type DecodedPicture, encodeMovingFrames, type Output, planarSamples, samplePsnr } from './helpers/encode.js'
import { hasAv1LayersAndQuantizer, hasPatchedEncoders } from './helpers/ffmpeg-archive.js'
import { hasHevcAlphaSupport } from './helpers/index.js'

const WIDTH = 160
const HEIGHT = 96
const FRAMES = 6

const HDR = { primaries: 'bt2020', transfer: 'pq', matrix: 'bt2020-ncl', fullRange: false } as const
const FULL_RANGE = { primaries: 'smpte170m', transfer: 'smpte170m', matrix: 'smpte170m', fullRange: true } as const

const MP4 = { name: 'MP4', Muxer: Mp4Muxer, Demuxer: Mp4Demuxer }
const FRAGMENTED = { ...MP4, name: 'fragmented MP4', options: { fragmented: true } }
const WEBM = { name: 'WebM', Muxer: WebMMuxer, Demuxer: WebMDemuxer }
const MKV = { name: 'MKV', Muxer: MkvMuxer, Demuxer: MkvDemuxer }
type Container = { name: string; Muxer: typeof Mp4Muxer; Demuxer: typeof Mp4Demuxer; options?: object }

const NAL_CONTAINERS = [MP4, FRAGMENTED, MKV]
const VPX_CONTAINERS = [WEBM, MKV]
const AV1_CONTAINERS = [MP4, FRAGMENTED, WEBM, MKV]

interface Format {
  codec: string
  format: VideoPixelFormat
  /** The codec string that a demuxer makes of the stream. */
  demuxed: RegExp
  config?: Partial<VideoEncoderConfig>
  colorSpace?: VideoColorSpaceInit
  containers: readonly Container[]
  available?: () => boolean | Promise<boolean>
}

const FORMATS: Record<string, Format> = {
  'H.264 full range': {
    codec: 'avc1.4D401E',
    format: 'I420',
    demuxed: /^avc1\.4D[0-9A-F]{2}1E$/,
    colorSpace: FULL_RANGE,
    containers: NAL_CONTAINERS,
  },
  'H.264 10-bit HDR': {
    codec: 'avc1.6E001E',
    format: 'I420P10',
    demuxed: /^avc1\.6E001E$/,
    colorSpace: HDR,
    containers: NAL_CONTAINERS,
  },
  'H.264 4:2:2 10-bit': {
    codec: 'avc1.7A001E',
    format: 'I422P10',
    demuxed: /^avc1\.7A001E$/,
    containers: NAL_CONTAINERS,
  },
  'H.264 4:4:4': { codec: 'avc1.F4001E', format: 'I444', demuxed: /^avc1\.F4001E$/, containers: NAL_CONTAINERS },
  'H.264 with temporal layers': {
    codec: 'avc1.64001E',
    format: 'I420',
    demuxed: /^avc1\.6400/,
    config: { scalabilityMode: 'L1T3' },
    containers: NAL_CONTAINERS,
    available: hasPatchedEncoders,
  },
  'HEVC 10-bit HDR': {
    codec: 'hvc1.2.4.L93.B0',
    format: 'I420P10',
    demuxed: /^h(?:vc|ev)1\.2\.4\.L93/,
    colorSpace: HDR,
    containers: NAL_CONTAINERS,
  },
  'HEVC 4:4:4': {
    codec: 'hvc1.4.10.L93.9E.08',
    format: 'I444',
    demuxed: /^h(?:vc|ev)1\.4\.10\.L93\.9E\.8$/,
    containers: NAL_CONTAINERS,
  },
  'HEVC 4:2:2 10-bit': {
    codec: 'hvc1.4.10.L93.9D.08',
    format: 'I422P10',
    demuxed: /^h(?:vc|ev)1\.4\.10\.L93\.9D\.8$/,
    containers: NAL_CONTAINERS,
  },
  'HEVC 12-bit': {
    codec: 'hvc1.4.10.L93.98.88',
    format: 'I420P12',
    demuxed: /^h(?:vc|ev)1\.4\.10\.L93\.99\.88$/,
    containers: NAL_CONTAINERS,
  },
  'HEVC with alpha': {
    codec: 'hvc1.1.6.L93.B0',
    format: 'I420A',
    demuxed: /^h(?:vc|ev)1\.1\.6\.L93/,
    config: { alpha: 'keep' },
    containers: NAL_CONTAINERS,
    available: hasHevcAlphaSupport,
  },
  'VP8 with alpha': {
    codec: 'vp8',
    format: 'I420A',
    demuxed: /^vp8$/,
    config: { alpha: 'keep' },
    containers: VPX_CONTAINERS,
  },
  'VP8 with temporal layers': {
    codec: 'vp8',
    format: 'I420',
    demuxed: /^vp8$/,
    config: { scalabilityMode: 'L1T2', latencyMode: 'realtime' },
    containers: VPX_CONTAINERS,
  },
  'VP9 with alpha': {
    codec: 'vp09.00.10.08',
    format: 'I420A',
    demuxed: /^vp09\.00\.1\d\.08$/,
    config: { alpha: 'keep' },
    containers: VPX_CONTAINERS,
  },
  'VP9 with temporal layers and alpha': {
    codec: 'vp09.00.10.08',
    format: 'I420A',
    demuxed: /^vp09\.00\.1\d\.08$/,
    config: { alpha: 'keep', scalabilityMode: 'L1T3', latencyMode: 'realtime' },
    containers: VPX_CONTAINERS,
  },
  'VP9 10-bit HDR': {
    codec: 'vp09.02.10.10.01.09.16.09.00',
    format: 'I420P10',
    demuxed: /^vp09\.02\.1\d\.10$/,
    colorSpace: HDR,
    containers: VPX_CONTAINERS,
  },
  'VP9 4:4:4': {
    codec: 'vp09.01.10.08.03',
    format: 'I444',
    demuxed: /^vp09\.01\.1\d\.08\.03\./,
    containers: VPX_CONTAINERS,
  },
  'VP9 4:2:2 12-bit': {
    codec: 'vp09.03.10.12.02',
    format: 'I422P12',
    demuxed: /^vp09\.03\.1\d\.12\.02\./,
    containers: VPX_CONTAINERS,
  },
  'AV1 10-bit HDR': {
    codec: 'av01.0.04M.10.0.110.09.16.09.0',
    format: 'I420P10',
    demuxed: /^av01\.0\.\d\dM\.10$/,
    colorSpace: HDR,
    containers: AV1_CONTAINERS,
  },
  'AV1 4:4:4': {
    codec: 'av01.1.04M.08',
    format: 'I444',
    demuxed: /^av01\.1\.\d\dM\.08\.0\.000\./,
    containers: AV1_CONTAINERS,
  },
  'AV1 4:2:2 12-bit': {
    codec: 'av01.2.04M.12.0.100',
    format: 'I422P12',
    demuxed: /^av01\.2\.\d\dM\.12\.0\.100\./,
    containers: AV1_CONTAINERS,
  },
  'AV1 with temporal layers': {
    codec: 'av01.0.04M.08',
    format: 'I420',
    demuxed: /^av01\.0\.\d\dM\.08$/,
    config: { scalabilityMode: 'L1T3', latencyMode: 'realtime' },
    containers: AV1_CONTAINERS,
    available: hasAv1LayersAndQuantizer,
  },
}

async function decode(config: VideoDecoderConfig, chunks: EncodedVideoChunk[]): Promise<DecodedPicture[]> {
  const pictures: Promise<DecodedPicture>[] = []
  let failure: Error | undefined
  const decoder = new VideoDecoder({
    output: (frame) => {
      const { timestamp, format } = frame
      const colorSpace = frame.colorSpace.toJSON() as VideoColorSpaceInit
      const data = new Uint8Array(frame.allocationSize())
      pictures.push(frame.copyTo(data).then(() => ({ timestamp, format, data, colorSpace })))
      frame.close()
    },
    error: (error) => (failure = error),
  })
  decoder.configure({ hardwareAcceleration: 'prefer-software', ...config })
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush().catch((error) => (failure ??= error))
  if (decoder.state !== 'closed') decoder.close()
  if (failure) throw failure
  return Promise.all(pictures)
}

const isSupported = async (config: VideoDecoderConfig) => (await VideoDecoder.isConfigSupported(config)).supported

function mux({ Muxer, options }: Container, outputs: Output[], codec: string, framerate = 30): Uint8Array {
  const muxer = new Muxer(options)
  muxer.addVideoTrack({ codec, width: WIDTH, height: HEIGHT, framerate })
  for (const { chunk, metadata } of outputs) muxer.addVideoChunk(chunk, metadata)
  const file = muxer.finalize()
  muxer.close()
  return file
}

const bitDepthOf = (format: VideoPixelFormat) => Number(/P(\d\d)$/.exec(format)?.[1] ?? 8)

for (const [name, { codec, format, demuxed, config, colorSpace, containers, available }] of Object.entries(FORMATS)) {
  test(`${name}: every container keeps the pixels`, async (t) => {
    if (available && !(await available())) return t.pass('no encoder for it in this build')

    const encoderConfig: VideoEncoderConfig = {
      codec,
      width: WIDTH,
      height: HEIGHT,
      bitrate: 3_000_000,
      framerate: 30,
      hardwareAcceleration: 'prefer-software',
      ...config,
    }
    const options = (index: number) => ({ keyFrame: index === 0 })
    const { outputs, errors } = await encodeMovingFrames(encoderConfig, FRAMES, options, format, { colorSpace })
    t.deepEqual(errors, [])
    t.is(outputs.length, FRAMES)
    const decoderConfig = outputs[0].metadata!.decoderConfig!
    t.true(await isSupported(decoderConfig), 'the decoderConfig of the encoder')
    const support = await VideoEncoder.isConfigSupported({ ...encoderConfig, codec: decoderConfig.codec! })
    t.true(support.supported, 'the codec string of the encoder')

    const check = (pictures: DecodedPicture[], label: string) => {
      t.is(pictures.length, FRAMES, label)
      for (const [i, picture] of pictures.entries()) {
        t.is(picture.format, format, label)
        const psnr = samplePsnr(picture.data, planarSamples(format, WIDTH, HEIGHT, i), bitDepthOf(format))
        t.true(psnr > 30, `${label}: PSNR of frame ${i} is ${psnr}`)
        if (colorSpace) t.like(picture.colorSpace, colorSpace, label)
      }
    }
    // The alpha plane of VP8 and VP9 is not in the chunk
    if (!format.startsWith('I420A') || codec.startsWith('hvc1')) {
      check(
        await decode(
          decoderConfig,
          outputs.map(({ chunk }) => chunk),
        ),
        'encoder',
      )
    }

    for (const container of containers) {
      const file = await demuxAll(container.Demuxer, mux(container, outputs, decoderConfig.codec!))
      const fileConfig = file.videoConfig!
      t.regex(fileConfig.codec, demuxed, container.name)
      t.true(await isSupported(fileConfig), `${container.name}: ${fileConfig.codec}`)
      if (colorSpace) t.like(fileConfig.colorSpace, colorSpace, container.name)
      check(await decode(fileConfig, file.video), container.name)
      // The same again, without a second encoder: a demuxer's track goes into a muxer
      const remuxer = new container.Muxer(container.options)
      const { codedWidth: width, codedHeight: height, description } = fileConfig
      remuxer.addVideoTrack({ codec: fileConfig.codec, width: width!, height: height!, framerate: 30, description })
      for (const [i, chunk] of file.video.entries()) {
        remuxer.addVideoChunk(chunk, i === 0 ? { decoderConfig: fileConfig } : undefined)
      }
      const again = await demuxAll(container.Demuxer, remuxer.finalize())
      remuxer.close()
      t.is(again.videoConfig!.codec, fileConfig.codec)
      check(await decode(again.videoConfig!, again.video), `${container.name}, remuxed`)
    }
  })
}

for (const codec of ['vp8', 'vp09.00.10.08']) {
  test(`${codec}: alphaSideData is a picture of the codec`, async (t) => {
    const config = { codec, width: WIDTH, height: HEIGHT, bitrate: 3_000_000, alpha: 'keep' } as const
    const { outputs } = await encodeMovingFrames(config, FRAMES, (i) => ({ keyFrame: i === 0 }), 'I420A')
    const chunks = outputs.map(
      ({ type, timestamp, metadata }) => new EncodedVideoChunk({ type, timestamp, data: metadata!.alphaSideData! }),
    )
    const pictures = await decode({ codec }, chunks)
    t.is(pictures.length, FRAMES)
    const pixels = WIDTH * HEIGHT
    for (const [i, { data }] of pictures.entries()) {
      const alpha = planarSamples('I420A', WIDTH, HEIGHT, i).subarray(pixels * 1.5)
      const psnr = samplePsnr(data.subarray(0, pixels), alpha, 8)
      t.true(psnr > 30, `PSNR of frame ${i} is ${psnr}`)
    }
  })
}

test('every name an encoder accepts is accepted by the muxers and the decoder', async (t) => {
  for (const [codec, containers] of Object.entries({
    h264: [MP4, MKV],
    avc1: [MP4, MKV],
    avc3: [MP4, MKV],
    'avc3.42001E': [MP4, MKV],
    h265: [MP4, MKV],
    hevc: [MP4, MKV],
    hvc1: [MP4, MKV],
    hev1: [MP4, MKV],
    vp9: [WEBM, MKV],
    'vp09.00.10.08.01': [WEBM, MKV],
    'vp09.0.10.8': [WEBM, MKV],
    av1: [MP4, WEBM, MKV],
    av01: [MP4, WEBM, MKV],
    'av01.0.31M.08.0.112.01.13.01.1': [MP4, WEBM, MKV],
  })) {
    const { outputs, errors } = await encodeMovingFrames({ codec, width: WIDTH, height: HEIGHT }, 1)
    t.deepEqual(errors, [], codec)
    const { decoderConfig } = outputs[0].metadata!
    t.is(decoderConfig!.codec, codec)
    t.true(await isSupported(decoderConfig!), codec)
    for (const container of containers) {
      const { videoConfig, video } = await demuxAll(container.Demuxer, mux(container, outputs, codec))
      t.is((await decode(videoConfig!, video)).length, 1, `${codec} in ${container.name}`)
    }
  }
})

test('strings with impossible fields are refused by encoder and decoder', async (t) => {
  for (const codec of [
    // Reserved colour primaries, 4:4:0 and a chroma position without chroma to place
    'vp09.00.10.08.01.03.01.01.00',
    'vp09.01.10.08.04',
    'av01.0.04M.08.0.110.03',
    'av01.2.04M.12.0.010',
    'av01.2.04M.12.0.101',
    'av01.0.04M.08.0.119',
  ]) {
    t.false(await isSupported({ codec }), `VideoDecoder ${codec}`)
    const { supported } = await VideoEncoder.isConfigSupported({ codec, width: WIDTH, height: HEIGHT })
    t.false(supported, `VideoEncoder ${codec}`)
  }
})
