/**
 * What a demuxer makes of wrong arguments and of an input that FFmpeg cannot read on.
 */

import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import { EncodedAudioChunk, MkvDemuxer, Mp4Demuxer, Mp4Muxer, WebMDemuxer, WebMMuxer } from '../index.js'
import { demuxAll } from './helpers/containers.js'
import { hasPatchedEncoders, hasPatchesAfterWebcodecs2 } from './helpers/ffmpeg-archive.js'
import { encodeVideo, HEIGHT, WIDTH } from './helpers/media.js'

const avif = (name: string) => new URL(`fixtures/avif/${name}.avif`, import.meta.url)

/** An MP4 file in fragments, of which the last says that its samples are before the file. */
function brokenAtTheEnd(): Buffer {
  const muxer = new Mp4Muxer({ fragmented: true })
  muxer.addAudioTrack({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 2 })
  for (let i = 0; i < 200; i++) {
    const data = new Uint8Array(100)
    muxer.addAudioChunk(new EncodedAudioChunk({ type: 'key', timestamp: i * 20_000, duration: 20_000, data }))
  }
  const file = Buffer.from(muxer.finalize())
  muxer.close()
  // The box has version, flags and the number of samples before the offset
  file.writeInt32BE(-(2 ** 31), file.lastIndexOf('trun') + 12)
  return file
}

test('after a failed read a demuxer only repeats the error', async (t) => {
  const errors: string[] = []
  const demuxer = new Mp4Demuxer({ audioOutput: () => {}, error: (error) => errors.push(error.message) })
  await demuxer.loadBuffer(brokenAtTheEnd())
  let count = 0
  const read = async () => {
    for await (const _ of demuxer) count++
  }
  const { message } = (await t.throwsAsync(read()))!
  t.regex(message, /^Demuxer error: .*Invalid data/)
  t.true(count > 0 && count < 200, `${count} chunks`)
  t.is(demuxer.state, 'failed')

  const readSoFar = count
  await t.throwsAsync(read(), { message })
  t.is(count, readSoFar)
  t.throws(() => demuxer.seek(0), { message })
  t.throws(() => demuxer.demux(), { message })
  await t.throwsAsync(demuxer.demuxAsync(), { message })
  t.is(demuxer.state, 'failed')
  t.deepEqual(errors, [], 'nothing was read for the callbacks')

  // What is known of the file stays known
  t.is(demuxer.tracks.length, 1)
  t.is(demuxer.audioDecoderConfig?.codec, 'opus')
  demuxer.close()
  t.is(demuxer.state, 'closed')
  t.throws(() => demuxer.seek(0), { message: 'Demuxer is closed' })
})

test('demuxAsync() tells the error callback once', async (t) => {
  const errors: string[] = []
  const demuxer = new Mp4Demuxer({ error: (error) => errors.push(error.message) })
  await demuxer.loadBuffer(brokenAtTheEnd())
  const { message } = (await t.throwsAsync(demuxer.demuxAsync()))!
  t.is(demuxer.state, 'failed')
  await t.throwsAsync(demuxer.demuxAsync(), { message })
  t.deepEqual(errors, [message])
  demuxer.close()
})

// Unpatched, FFmpeg goes on at the next cluster without a word
const testBrokenMetadata = hasPatchesAfterWebcodecs2() ? test : test.failing
testBrokenMetadata('metadata in a WebM file that cannot be read does not cost chunks', async (t) => {
  const video = await encodeVideo({ codec: 'vp8' })
  const muxer = new WebMMuxer()
  muxer.addVideoTrack({ codec: 'vp8', width: WIDTH, height: HEIGHT, alpha: true })
  // The start of HDR10+ metadata that has no window
  const alphaSideData = new Uint8Array([0xb5, 0, 0x3c, 0, 1, 4, 1, 0])
  for (const { chunk } of video) muxer.addVideoChunk(chunk, { alphaSideData })
  const file = Buffer.from(muxer.finalize())
  muxer.close()

  // The BlockAddID says what follows: 1 for alpha, 4 for metadata
  const id = Buffer.from([0xee, 0x81, 1, 0xa5])
  let additions = 0
  for (let at = file.indexOf(id); at >= 0; at = file.indexOf(id), additions++) file[at + 2] = 4
  t.is(additions, video.length)
  t.is((await demuxAll(WebMDemuxer, file)).video.length, video.length)
})

test('an image is no movie', async (t) => {
  // FFmpeg would make a track of each tile, and can take for ever with those of a broken file
  for (const name of ['s8_420', 'a8_420', 'grid8_420', 'idat8_420a']) {
    const demuxer = new Mp4Demuxer({ error: () => {} })
    await t.throwsAsync(demuxer.loadBuffer(readFileSync(avif(name))), {
      message: 'Failed to open buffer: The input is an AVIF or HEIF image, not an MP4 movie',
    })
    t.is(demuxer.state, 'unloaded')
    const file = fileURLToPath(avif(name))
    await t.throwsAsync(demuxer.load(file), {
      message: `Failed to open '${file}': The input is an AVIF or HEIF image, not an MP4 movie`,
    })
    demuxer.close()
  }
})

test('an animated AVIF has the tracks of its movie, not its still image', async (t) => {
  const { tracks, video } = await demuxAll(Mp4Demuxer, readFileSync(avif('anim-loop3')))
  if (hasPatchedEncoders()) {
    t.deepEqual(
      tracks.map(({ duration }) => duration),
      [400_000],
    )
    t.is(video.length, 4)
  } else {
    // FFmpeg puts the image first
    t.deepEqual(
      tracks.map(({ duration }) => duration),
      [undefined, 400_000],
    )
    t.is(video.length, 1)
  }
})

for (const Demuxer of [Mp4Demuxer, WebMDemuxer, MkvDemuxer]) {
  test(`${Demuxer.name}: the members of the init are read once, and checked`, (t) => {
    const read: string[] = []
    const init = Object.defineProperties(
      {},
      Object.fromEntries(
        ['videoOutput', 'error', 'audioOutput'].map((name) => {
          const get = () => {
            read.push(name)
            return () => {}
          }
          return [name, { get, enumerable: true }]
        }),
      ),
    )
    new Demuxer(init as never).close()
    t.deepEqual(read, ['audioOutput', 'error', 'videoOutput'])

    const error = () => {}
    const refused: [unknown, RegExp][] = [
      [undefined, /'error' property from 'DemuxerInit': Required/],
      [5, /not of type 'DemuxerInit'/],
      [{}, /'error' property from 'DemuxerInit': Required/],
      [{ error: 5 }, /'error' .* not a function/],
      [{ error, videoOutput: 'x' }, /'videoOutput' .* not a function/],
      [{ error, audioOutput: {} }, /'audioOutput' .* not a function/],
    ]
    for (const [init, message] of refused) {
      t.throws(() => new Demuxer(init as never), { instanceOf: TypeError, message })
    }
    const thrown = new Error('mine')
    const throwing = {
      error,
      get videoOutput(): never {
        throw thrown
      },
    }
    t.is(
      t.throws(() => new Demuxer(throwing)),
      thrown,
    )
    t.notThrows(() => new Demuxer({ error, videoOutput: undefined, audioOutput: null } as never).close())
  })

  test(`${Demuxer.name}: arguments of a wrong type are TypeErrors`, async (t) => {
    const demuxer = new Demuxer({ error: () => {} })
    const thrown = new Error('valueOf')
    const throwing = {
      valueOf() {
        throw thrown
      },
    }
    // What returns a promise rejects it, and throws nothing
    const promises: [() => Promise<void>, RegExp][] = [
      [() => demuxer.load(5 as never), /not a string/],
      [() => (demuxer.load as () => Promise<void>)(), /not a string/],
      [() => demuxer.loadBuffer('x' as never), /Expected a Uint8Array/],
      [() => (demuxer.loadBuffer as () => Promise<void>)(), /Expected a Uint8Array/],
      [() => demuxer.demuxAsync({} as never), /not of type 'unsigned long'/],
      [() => demuxer.demuxAsync(-1), /outside the 'unsigned long' value range/],
    ]
    for (const [call, message] of promises) {
      const promise = call()
      t.is(Object.getPrototypeOf(promise), Promise.prototype, String(call))
      await t.throwsAsync(promise, { instanceOf: TypeError, message }, String(call))
    }
    t.is(await t.throwsAsync(demuxer.demuxAsync(throwing as never)), thrown)
    const calls: [() => unknown, RegExp][] = [
      [() => demuxer.demux('many' as never), /not of type 'unsigned long'/],
      [() => demuxer.demux(-1), /outside the 'unsigned long' value range/],
      [() => demuxer.seek(undefined as never), /not of type 'long long'/],
      [() => demuxer.seek(Infinity), /infinite/],
      [() => demuxer.selectVideoTrack('first' as never), /not of type 'unsigned long'/],
      [() => demuxer.selectAudioTrack(NaN), /not of type 'unsigned long'/],
    ]
    for (const [call, message] of calls) t.throws(call, { instanceOf: TypeError, message }, String(call))
    // A refused load did not start one
    t.is(demuxer.state, 'unloaded')
    t.throws(() => demuxer.demux(null), { message: 'Demuxer is not ready. Call load() first.' })
    demuxer.close()
  })
}
