/**
 * How the arguments and dictionaries of the API are converted: every member with null, NaN, 2^53,
 * strings, getters that throw and more gives what it gives in Chrome (`helpers/webidl-cases.ts`).
 */
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import * as webcodecs from '../index.js'
import { convertEverything } from './helpers/webidl-cases.js'

const fixture = join(fileURLToPath(import.meta.url), '../fixtures/webidl-chrome.json')
/** By table and outcome: the values with that outcome in Chrome */
const chrome: Record<string, Record<string, string[]>> = JSON.parse(readFileSync(fixture, 'utf8'))

const support = (codec: string) => [`${codec}.isConfigSupported()`, `${codec}.configure()`]
const RESIZABLE = ['resizable ArrayBuffer', 'view of a resizable ArrayBuffer']
const HUGE = ['2^16', '2^31', '2^32 - 1']

/** Where the outcome is not Chrome's, and why. */
const deviations: { why: string; tables: string[]; values: string[]; outcome: string }[] = [
  ...Object.entries({
    '8 bytes': ['VideoDecoder.isConfigSupported().description', 'AudioDecoder.isConfigSupported().description'],
    "'configured'": ['VideoDecoder.configure().description', 'AudioDecoder.configure().description'],
    '8': ['EncodedVideoChunk.data', 'EncodedAudioChunk.data'],
    "'I420'": ['VideoFrame source'],
    "'32'": ['AudioData.data'],
    "'image/gif'": ['ImageDecoder.data'],
  }).map(([outcome, tables]) => ({
    why: 'The bytes are copied at once, so a buffer that can be resized is as good as any.',
    tables,
    values: RESIZABLE,
    outcome,
  })),
  {
    why: 'The specification has no default for contentHint.',
    tables: ['VideoEncoder.isConfigSupported().contentHint'],
    values: ['undefined'],
    outcome: "'not there'",
  },
  ...HUGE.map((value) => ({
    why: 'The specification only calls 0 channels invalid. More than the codec has are not supported.',
    tables: ['AudioEncoder.isConfigSupported().numberOfChannels'],
    values: [value],
    outcome: String({ '2^16': 2 ** 16, '2^31': 2 ** 31 }[value] ?? 2 ** 32 - 1),
  })),
  {
    why: 'The error callback gets the NotSupportedError.',
    tables: ['AudioEncoder.configure().numberOfChannels'],
    values: HUGE,
    outcome: "'configured'",
  },
  {
    why: 'Chrome has no Ogg format of Opus.',
    tables: ['AudioEncoder.configure().opus'],
    values: ["{format: 'ogg'}"],
    outcome: "'configured'",
  },
  {
    why: 'Chrome has no Ogg format of Opus.',
    tables: ['AudioEncoder.isConfigSupported().opus'],
    values: ["{format: 'ogg'}"],
    outcome:
      "{application: 'audio', complexity: 9, format: 'ogg', frameDuration: 20000, packetlossperc: 0, signal: 'auto', usedtx: false, useinbandfec: false}",
  },
  {
    why: 'Chrome cannot encode FLAC. The member is in the registration of the codec.',
    tables: ['AudioEncoder.isConfigSupported(): the order'],
    values: ['undefined'],
    outcome: 'aac, bitrate, bitrateMode, codec, flac, numberOfChannels, opus, sampleRate',
  },
  {
    why: 'Chrome copies the visible part only. The specification keeps the position of visibleRect.',
    tables: ['VideoFrame(data).visibleRect'],
    values: ['{x: 2, width: 2.9, height: 2.9}', "{x: '2'}"],
    outcome: "'{bottom: 2, height: 2, left: 2, right: 4, top: 0, width: 2, x: 2, y: 0}'",
  },
  {
    why: 'Chrome rounds the coded size of I420 up to an even one.',
    tables: ['VideoFrame(data).codedHeight', 'VideoFrame(data).codedWidth'],
    values: ['true', '1.5'],
    outcome: "'1'",
  },
  {
    why: 'A frame from a canvas may be given a colorSpace, which the specification does not have.',
    tables: ['VideoFrame(frame): the order'],
    values: ["'I420'"],
    outcome: 'alpha, displayHeight, displayWidth, duration, flip, rotation, timestamp, visibleRect, colorSpace',
  },
  {
    why: 'Chrome copies to I420 but does not say how large that is.',
    tables: ['VideoFrame.allocationSize().format'],
    values: ['I420'],
    outcome: '96',
  },
  {
    why: 'The buffer is too small for them. Chrome looks at the number first.',
    tables: ['AudioData.numberOfChannels'],
    values: HUGE,
    outcome: 'TypeError',
  },
  {
    why: 'Chrome has a lowest sample rate of 3000 Hz.',
    tables: ['AudioData.sampleRate'],
    values: ['4', "'4'", "' 0x4 '", '[4]', 'valueOf 4'],
    outcome: "'4'",
  },
  {
    why: 'Chrome has a lowest sample rate of 3000 Hz.',
    tables: ['AudioData.sampleRate'],
    values: ['true', '1.5'],
    outcome: "'1'",
  },
  {
    why: 'Chrome has another error for a sample rate that is too high.',
    tables: ['AudioData.sampleRate'],
    values: ['2^31', '2^32 - 1', '2^32', '2^32 + 4', '2^53 - 1', '2^53'],
    outcome: 'TypeError',
  },
  {
    why: 'Reference buffers, an extension of Chrome, are not there.',
    tables: ['VideoEncoder.encode(): the order'],
    values: ['undefined'],
    outcome: 'av1, avc, hevc, keyFrame, vp9',
  },
  {
    why: 'napi-rs cannot tell a missing argument from undefined.',
    tables: ['static methods without an argument'],
    values: ['ImageDecoder.isTypeSupported()'],
    outcome: "false, 'object'",
  },
]

/** Chrome does not know the member `flac`. */
const FLAC = support('AudioEncoder').map((method) => `${method}.flac`)

let ours: Record<string, Record<string, string>>

test.before(async () => {
  ours = await convertEverything(webcodecs)
})

test('every table is compared', (t) => {
  t.deepEqual(Object.keys(ours), Object.keys(chrome))
  for (const { why, tables } of deviations) {
    for (const table of tables) {
      t.true(table in chrome, `${why} (${table})`)
    }
  }
})

for (const [table, outcomes] of Object.entries(chrome)) {
  if (FLAC.includes(table)) {
    continue
  }
  test(table, (t) => {
    const expected: Record<string, string> = {}
    for (const [outcome, values] of Object.entries(outcomes)) {
      for (const value of values) {
        expected[value] = outcome
      }
    }
    for (const { why, values, outcome } of deviations.filter(({ tables }) => tables.includes(table))) {
      for (const value of values) {
        t.not(expected[value], outcome, `no deviation any more: ${why} (${value})`)
        expected[value] = outcome
      }
    }
    t.deepEqual(ours[table], expected)
  })
}

test('AudioEncoder: the member flac, which Chrome does not have, is converted like opus', (t) => {
  for (const method of support('AudioEncoder')) {
    const [flac, opus] = [ours[`${method}.flac`], ours[`${method}.opus`]]
    const fails = (outcome: string) => outcome === 'TypeError' || outcome === 'its exception'
    for (const [value, outcome] of Object.entries(flac)) {
      const like = opus[value]
      if (like === undefined) {
        // blockSize and compressLevel are [EnforceRange] unsigned long.
        const invalid = /: (-1|NaN|4294967296)}$/.test(value)
        t.is(outcome === 'TypeError', invalid, `${method}: ${value}`)
      } else {
        t.is(fails(outcome) ? outcome : 'converted', fails(like) ? like : 'converted', `${method}: ${value}`)
      }
    }
  }
})

test('dictionaries that come out have their members in alphabetical order, as in Chrome', async (t) => {
  const { AudioData, AudioDecoder, AudioEncoder, VideoColorSpace, VideoDecoder, VideoEncoder, VideoFrame } = webcodecs
  const dictionaries: Record<string, object> = {}
  const add = (name: string, value: object) => {
    dictionaries[name] = value
    for (const [member, inner] of Object.entries(value)) {
      if (inner && typeof inner === 'object' && !ArrayBuffer.isView(inner) && !(inner instanceof ArrayBuffer)) {
        add(`${name}.${member}`, inner)
      }
    }
  }

  const description = Uint8Array.of(1)
  const video = {
    codec: 'vp8',
    width: 64,
    height: 64,
    displayWidth: 64,
    displayHeight: 48,
    bitrate: 1e5,
    framerate: 30,
  }
  const audio = { sampleRate: 48_000, numberOfChannels: 2, bitrate: 128_000 }
  add('VideoColorSpace', new VideoColorSpace({ transfer: 'bt709' }).toJSON())
  add('VideoEncoder', await VideoEncoder.isConfigSupported({ ...video, latencyMode: 'realtime', alpha: 'discard' }))
  add(
    'VideoDecoder',
    await VideoDecoder.isConfigSupported({
      codec: 'vp8',
      codedWidth: 64,
      codedHeight: 64,
      colorSpace: { transfer: 'bt709' },
      description,
      rotation: 90,
      flip: true,
      displayAspectWidth: 1,
      displayAspectHeight: 1,
      optimizeForLatency: true,
    }),
  )
  add('AudioEncoder', await AudioEncoder.isConfigSupported({ codec: 'opus', ...audio, opus: {} }))
  add('AudioDecoder', await AudioDecoder.isConfigSupported({ codec: 'opus', ...audio, description }))

  const frame = new VideoFrame(new Uint8Array(64 * 64 * 4), {
    format: 'RGBA',
    codedWidth: 64,
    codedHeight: 64,
    timestamp: 0,
  })
  add('copyTo()', (await frame.copyTo(new Uint8Array(64 * 64 * 4)))[0])
  const error = (reason: Error) => t.fail(reason.message)
  const videoEncoder = new VideoEncoder({ output: (_, metadata) => add('video', metadata!), error })
  videoEncoder.configure({ ...video, scalabilityMode: 'L1T2' })
  videoEncoder.encode(frame)
  await videoEncoder.flush()
  videoEncoder.close()
  frame.close()

  const samples = new AudioData({
    format: 'f32',
    sampleRate: 48_000,
    numberOfChannels: 2,
    numberOfFrames: 1024,
    timestamp: 0,
    data: new Float32Array(2048),
  })
  const audioEncoder = new AudioEncoder({
    output: (_, metadata) => {
      if (metadata?.decoderConfig) add('audio', metadata)
    },
    error,
  })
  audioEncoder.configure({ codec: 'mp4a.40.2', ...audio })
  audioEncoder.encode(samples)
  await audioEncoder.flush()
  audioEncoder.close()
  samples.close()

  t.is(Object.keys(dictionaries).length, 18, Object.keys(dictionaries).join())
  for (const [name, value] of Object.entries(dictionaries)) {
    t.deepEqual(Object.keys(value), Object.keys(value).sort(), name)
  }
})
