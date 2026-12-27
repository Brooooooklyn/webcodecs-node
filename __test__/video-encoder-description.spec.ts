/**
 * A stream has one description as long as the application changes nothing that belongs there.
 *
 * The frames of these streams come at another pace than the encoder was told, or the bit rate
 * changes. The encoder may start over for that, but a fragmented MP4 file or a Matroska file has no
 * place for a second description.
 */

import test from 'ava'

import { MkvDemuxer, MkvMuxer, Mp4Demuxer, Mp4Muxer, VideoFrame } from '../index.js'
import type { VideoEncoderConfig } from '../index.js'
import { type DemuxerClass, demuxAll } from './helpers/containers.js'
import { type EncoderHandle, decodeOutputs, openEncoder, planarSamples, samplePsnr } from './helpers/encode.js'

interface Stream {
  config?: Partial<VideoEncoderConfig>
  /** Whether the frames tell their duration. */
  durations?: boolean
  /** Frames per second of the timestamps, and how many frames. */
  frames: [framesPerSecond: number, count: number][]
  /** Called in the middle. */
  change?: (encoder: EncoderHandle['encoder'], config: VideoEncoderConfig) => Promise<void> | void
}

const PICTURES = 12
const pictures = new Map<string, Uint8Array>()
function picture(width: number, height: number, index: number): Uint8Array {
  const key = `${width}x${height} ${index % PICTURES}`
  const samples = pictures.get(key) ?? planarSamples('I420', width, height, index % PICTURES)
  pictures.set(key, samples)
  return samples
}

const FILES: { name: string; Demuxer: DemuxerClass; open: () => Mp4Muxer | MkvMuxer }[] = [
  { name: 'MP4', Demuxer: Mp4Demuxer, open: () => new Mp4Muxer() },
  { name: 'fragmented MP4', Demuxer: Mp4Demuxer, open: () => new Mp4Muxer({ fragmented: true }) },
  { name: 'MKV', Demuxer: MkvDemuxer, open: () => new MkvMuxer() },
]

const keepsItsDescription = test.macro({
  title: (_, codec: string, width: number, height: number, name: string) => `${codec} ${width}x${height}: ${name}`,
  async exec(t, codec: string, width: number, height: number, name: string) {
    const { config: more, durations, frames, change } = STREAMS[name]
    const config = { codec, width, height, bitrate: 1_000_000, latencyMode: 'realtime', ...more } as VideoEncoderConfig
    const handle = openEncoder(config)
    const middle = frames.reduce((sum, [, count]) => sum + count, 0) / 2
    let time = 0
    let index = 0
    for (const [framesPerSecond, count] of frames) {
      for (let i = 0; i < count; i++, index++) {
        if (index === middle) await change?.(handle.encoder, config)
        const init = { format: 'I420', codedWidth: width, codedHeight: height, timestamp: Math.round(time) } as const
        const duration = durations ? Math.round(1e6 / framesPerSecond) : undefined
        handle.encode(new VideoFrame(picture(width, height, index), { ...init, duration }))
        time += 1e6 / framesPerSecond
      }
    }
    await handle.encoder.flush()
    handle.encoder.close()
    const { outputs, errors } = handle
    t.deepEqual(errors, [])
    t.is(outputs.length, index)

    // A failure shows the parameter sets.
    const descriptions = outputs.flatMap(({ metadata }) => metadata?.decoderConfig?.description ?? [])
    const texts = descriptions.map((data) => Buffer.from(data as Uint8Array).toString('hex'))
    t.deepEqual([...new Set(texts)], texts.slice(0, 1))
    t.true(texts.length > 0)

    for (const { name, Demuxer, open } of FILES) {
      const muxer = open()
      muxer.addVideoTrack({ codec, width, height })
      for (const { chunk, metadata } of outputs) muxer.addVideoChunk(chunk, metadata)
      muxer.flush()
      const file = muxer.finalize()
      muxer.close()
      const { video, videoConfig } = await demuxAll(Demuxer, file)
      t.is(video.length, index, name)
      if (name !== 'MKV') continue
      // Every chunk decodes with the one description of the file.
      const read = outputs.map((output, i) => ({
        ...output,
        chunk: video[i],
        metadata: i === 0 ? { decoderConfig: videoConfig! } : undefined,
      }))
      const decoded = await decodeOutputs(read)
      t.is(decoded.length, index)
      const last = samplePsnr(decoded[index - 1].data, picture(width, height, index - 1), 8)
      t.true(last > 25, `the last picture has ${last} dB`)
    }
  },
})

const newBitrate = (encoder: EncoderHandle['encoder'], config: VideoEncoderConfig) =>
  encoder.configure({ ...config, bitrate: 3_000_000 })

const STREAMS: Record<string, Stream> = {
  '60 fps': { frames: [[60, 80]] },
  '23.976 fps': { frames: [[23.976, 50]] },
  '15 fps': { frames: [[15, 40]] },
  '10 fps': { frames: [[10, 40]] },
  '30, then 10 fps with framerate 30': {
    config: { framerate: 30 },
    durations: true,
    frames: [
      [30, 40],
      [10, 30],
    ],
  },
  'a new bitrate': { frames: [[60, 80]], change: newBitrate },
  'a new bitrate with framerate 30': { config: { framerate: 30 }, frames: [[30, 60]], change: newBitrate },
  'a new bitrate after a flush': {
    frames: [[60, 80]],
    change: async (encoder, config) => {
      await encoder.flush()
      newBitrate(encoder, config)
    },
  },
  'a new bitrate before a flush': {
    frames: [[60, 80]],
    change: async (encoder, config) => {
      newBitrate(encoder, config)
      await encoder.flush()
    },
  },
  'a new bitrate in quality mode': {
    config: { latencyMode: 'quality' },
    frames: [[60, 80]],
    change: newBitrate,
  },
  'a new bitrateMode': {
    config: { bitrateMode: 'constant' },
    frames: [[60, 80]],
    change: (encoder, config) => encoder.configure({ ...config, bitrateMode: 'variable' }),
  },
}

for (const name of Object.keys(STREAMS)) {
  test(keepsItsDescription, 'hvc1.1.6.L93.B0', 320, 240, name)
  test(keepsItsDescription, 'avc1.64001F', 320, 240, name)
  test(keepsItsDescription, 'av01.0.05M.08', 320, 240, name)
}
// The picture parameters of H.264 name a quantizer that all others are relative to. H.265 has more in
// its description that depends on this.
const quantizers = { bitrateMode: 'quantizer' } as const
STREAMS['from a bitrate to quantizers'] = {
  // Hardware takes no quantizers, so a stream that started there has to leave it.
  config: { hardwareAcceleration: 'prefer-software' },
  frames: [[30, 40]],
  change: (encoder, config) => encoder.configure({ ...config, ...quantizers }),
}
STREAMS['from quantizers to a bitrate'] = {
  config: quantizers,
  frames: [[30, 40]],
  change: (encoder, config) => encoder.configure({ ...config, bitrateMode: 'variable' }),
}
for (const name of ['from a bitrate to quantizers', 'from quantizers to a bitrate']) {
  test(keepsItsDescription, 'avc1.64001F', 320, 240, name)
}
// Here x265 would come to another level without a number in the codec string.
for (const name of ['60 fps', '10 fps', 'a new bitrate']) test(keepsItsDescription, 'hevc', 1280, 720, name)

// No hardware encoder promises the same parameter sets when it is opened again. If they change, a new
// decoder config has to tell.
for (const codec of ['hvc1.1.6.L93.B0', 'avc1.64001F']) {
  test(`${codec} on hardware, if there is any: the decoder config fits every chunk after a new bitrate`, async (t) => {
    const [width, height, half] = [640, 480, 20]
    const config: VideoEncoderConfig = {
      codec,
      width,
      height,
      bitrate: 1_000_000,
      latencyMode: 'realtime',
      hardwareAcceleration: 'prefer-hardware',
    }
    const { encoder, outputs, errors, encode } = openEncoder(config)
    for (let i = 0; i < 2 * half; i++) {
      if (i === half) newBitrate(encoder, config)
      const init = { format: 'I420', codedWidth: width, codedHeight: height, timestamp: i * 33_333 } as const
      encode(new VideoFrame(picture(width, height, i), init))
    }
    await encoder.flush()
    encoder.close()
    t.deepEqual(errors, [])
    t.log(`${outputs.filter(({ metadata }) => metadata?.decoderConfig?.description).length} descriptions`)
    const decoded = await decodeOutputs(outputs)
    t.is(decoded.length, 2 * half)
    for (const index of [half - 1, half, 2 * half - 1]) {
      const psnr = samplePsnr(decoded[index].data, picture(width, height, index), 8)
      t.true(psnr > 25, `picture ${index} has ${psnr} dB`)
    }
  })
}

// Quality mode has a lookahead window (20 frames on NVENC). Changing bitrate inside that window
// (before the first packet or twice within 20 frames) must drain and reopen cleanly without stalling
// or losing frames.
for (const codec of ['avc1.64001F', 'hvc1.1.6.L93.B0', 'av01.0.04M.08']) {
  test(`${codec} on hardware in quality mode: repeated bitrate changes keep every frame`, async (t) => {
    const [width, height] = [320, 240]
    const schedule: Array<[number, number]> = [
      [2_000_000, 25],
      [400_000, 14],
      [1_500_000, 15],
    ]
    const total = schedule.reduce((sum, [, count]) => sum + count, 0)
    const base: VideoEncoderConfig = {
      codec,
      width,
      height,
      bitrate: schedule[0][0],
      framerate: 30,
      latencyMode: 'quality',
      hardwareAcceleration: 'prefer-hardware',
    }
    const { encoder, outputs, errors, encode } = openEncoder(base)
    let index = 0
    for (let part = 0; part < schedule.length; part++) {
      const [bitrate, count] = schedule[part]
      if (part > 0) encoder.configure({ ...base, bitrate })
      for (let k = 0; k < count; k++, index++) {
        const init = { format: 'I420', codedWidth: width, codedHeight: height, timestamp: index * 33_333 } as const
        encode(new VideoFrame(picture(width, height, index), init))
      }
    }
    await encoder.flush()
    encoder.close()
    t.deepEqual(errors, [])
    t.is(outputs.length, total)
    const decoded = await decodeOutputs(outputs)
    t.is(decoded.length, total)
    for (const check of [0, 24, 25, 38, 39, total - 1]) {
      t.is(decoded[check].timestamp, check * 33_333)
      const psnr = samplePsnr(decoded[check].data, picture(width, height, check), 8)
      t.true(psnr > 25, `picture ${check} has ${psnr} dB`)
    }
  })
}
