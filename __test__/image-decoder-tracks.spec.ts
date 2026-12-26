/**
 * ImageDecoder.tracks: one list with one object per track. The expected values are Chrome 159's.
 */

import { execFile } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { promisify } from 'node:util'

import test from 'ava'

import { ImageDecoder, ImageTrackList, type ImageTrack } from '../index.js'

const fixture = (name: string) => new Uint8Array(readFileSync(join(import.meta.dirname, 'fixtures', name)))
const images = [
  { type: 'image/png', data: fixture('wpt/four-colors.png') },
  { type: 'image/gif', data: fixture('animated.gif') },
  { type: 'image/jpeg', data: fixture('wpt/four-colors.jpg') },
  { type: 'image/webp', data: fixture('wpt/four-colors.webp') },
  { type: 'image/avif', data: fixture('wpt/four-colors.avif') },
  { type: 'image/jxl', data: fixture('jxl/still.jxl') },
]

const outcome = (promise: Promise<unknown>) =>
  promise.then(
    () => 'resolved',
    (error: Error) => `${error.name}: ${error.message}`,
  )
const decodes = (decoder: ImageDecoder) => outcome(decoder.decode().then(({ image }) => image.close()))

test('ImageDecoder: its list, its tracks and its promises are always the same objects', async (t) => {
  for (const { type, data } of images) {
    const decoder = new ImageDecoder({ type, data })
    const { tracks, completed } = decoder
    const { ready } = tracks
    t.is(decoder.tracks, tracks, type)
    t.is(decoder.completed, completed, type)
    t.is(tracks.ready, ready, type)
    await ready
    const track = tracks[0]
    t.is(tracks.selectedTrack, track, type)
    t.is(tracks.item(0), track, type)
    t.is(await decodes(decoder), 'resolved')
    decoder.reset()
    t.is(decoder.tracks, tracks, type)
    t.is(tracks[0], track, type)
    t.is(tracks.ready, ready, type)
    // A property that the page adds stays with the object
    Object.assign(track, { mine: type })
    t.is((decoder.tracks.selectedTrack as ImageTrack & { mine: string }).mine, type)
    decoder.close()
    t.is(decoder.tracks, tracks, type)
    t.is(decoder.completed, completed, type)
    t.is(tracks.ready, ready, type)
  }
})

test('ImageTrackList: empty until ready resolves, and after close()', async (t) => {
  const empty = (list: ImageTrackList, label: string) => {
    t.is(list.length, 0, label)
    t.is(list.selectedIndex, -1, label)
    t.is(list.selectedTrack, null, label)
    t.false('0' in list, label)
    t.is(list.item(0), null, label)
    t.deepEqual([...list], [], label)
    t.deepEqual(Object.keys(list), [], label)
  }
  for (const { type, data } of images) {
    const decoder = new ImageDecoder({ type, data })
    const { tracks } = decoder
    empty(tracks, `${type}, new`)
    await tracks.ready
    t.is(tracks.length, 1, type)
    t.is(tracks.selectedIndex, 0, type)
    t.deepEqual(Object.keys(tracks), ['0'], type)
    const track = tracks[0]
    t.deepEqual([...tracks], [track], type)
    t.false('1' in tracks, type)
    t.is(tracks.item(1), null, type)
    const { animated, frameCount, repetitionCount, selected } = track
    t.deepEqual(
      [animated, frameCount, repetitionCount, selected],
      type === 'image/gif' ? [true, 3, Infinity, true] : [false, 1, 0, true],
      type,
    )
    decoder.close()
    empty(tracks, `${type}, closed`)
    // The track is on its own then
    t.deepEqual(
      [track.animated, track.frameCount, track.repetitionCount, track.selected],
      [animated, frameCount, repetitionCount, selected],
      type,
    )
    track.selected = false
    t.false(track.selected, type)
  }
})

test('ImageTrackList: has the shape of the list in browsers', async (t) => {
  const decoder = new ImageDecoder(images[0])
  await decoder.tracks.ready
  t.like(Object.getOwnPropertyDescriptor(decoder.tracks, '0'), {
    writable: false,
    enumerable: true,
    configurable: true,
  })
  const iterator = Object.getOwnPropertyDescriptor(ImageTrackList.prototype, Symbol.iterator)
  t.deepEqual(iterator, { value: Array.prototype.values, writable: true, enumerable: false, configurable: true })
  t.throws(() => new (ImageTrackList as unknown as new () => unknown)(), { name: 'TypeError' })
  decoder.close()
})

test('ImageTrackList: empty when there is no image', async (t) => {
  for (const { type } of images) {
    const decoder = new ImageDecoder({ type, data: new Uint8Array(100) })
    t.is(await outcome(decoder.tracks.ready), 'InvalidStateError: Failed to retrieve track metadata.', type)
    t.is(decoder.tracks.length, 0, type)
    t.is(decoder.tracks.selectedTrack, null, type)
  }
})

test('ImageDecoder: a type that is not supported rejects ready and decode()', async (t) => {
  const error = 'NotSupportedError: Unsupported image type: image/tiff'
  let reads = 0
  const stream = new ReadableStream<Uint8Array>({ pull: () => void reads++ }, { highWaterMark: 0 })
  for (const data of [new Uint8Array(4), stream]) {
    const decoder = new ImageDecoder({ type: 'image/tiff', data })
    const isBuffer = data !== stream
    // A stream stays as it is: nothing could decode it
    t.is(await outcome(decoder.completed), isBuffer ? 'resolved' : error)
    t.is(decoder.complete, isBuffer)
    t.false(stream.locked)
    t.is(reads, 0)
    t.is(await outcome(decoder.tracks.ready), error)
    t.is(await decodes(decoder), error)
    t.is(decoder.tracks.length, 0)
    t.false(decoder.closed)
    decoder.close()
  }
})

test('ImageTrackList: the tracks of a stream come with its header, and grow', async (t) => {
  // The header, most of the file, and the rest
  const data = fixture('animated.gif')
  const half = data.length >> 1
  let controller!: ReadableStreamDefaultController<Uint8Array>
  const stream = new ReadableStream<Uint8Array>({
    start(source) {
      controller = source
    },
  })
  const decoder = new ImageDecoder({ type: 'image/gif', data: stream })
  controller.enqueue(data.subarray(0, 6))
  await new Promise((resolve) => setTimeout(resolve, 20))
  t.is(decoder.tracks.length, 0)
  controller.enqueue(data.subarray(6, half))
  await decoder.tracks.ready
  const track = decoder.tracks[0]
  const before = track.frameCount
  t.true(before < 3)
  controller.enqueue(data.subarray(half))
  controller.close()
  await decoder.completed
  t.is(track.frameCount, 3)
  t.is(decoder.tracks[0], track)
  decoder.close()
})

test('ImageTrack: without a selected track, decode() rejects', async (t) => {
  for (const { type, data } of images) {
    const decoder = new ImageDecoder({ type, data })
    const { tracks } = decoder
    await tracks.ready
    const track = tracks[0]
    const settled: string[] = []
    const pending = [1, 2].map((call) => decodes(decoder).then((result) => settled.push(`${call} ${result}`)))
    // The same value changes nothing
    track.selected = true
    track.selected = false
    t.is(tracks.selectedIndex, -1, type)
    t.is(tracks.selectedTrack, null, type)
    t.is(tracks.length, 1, type)
    await Promise.all(pending)
    t.deepEqual(settled, ['1 AbortError: Aborted by track change', '2 AbortError: Aborted by track change'], type)
    t.is(await decodes(decoder), 'InvalidStateError: No selected track.', type)
    t.is(await outcome(tracks.ready), 'resolved', type)
    t.is(await outcome(decoder.completed), 'resolved', type)
    t.true(decoder.complete, type)
    // It converts as WebIDL says
    ;(track as { selected: unknown }).selected = 'yes'
    t.true(track.selected, type)
    t.is(tracks.selectedIndex, 0, type)
    t.is(await decodes(decoder), 'resolved', type)
    decoder.close()
  }
})

const describe = ({ animated, frameCount, repetitionCount, selected }: ImageTrack) =>
  `${animated ? 'animated' : 'still'}, ${frameCount}, ${repetitionCount}${selected ? ', selected' : ''}`

/** The time and the duration of a frame */
const timing = async (decoder: ImageDecoder, frameIndex = 0) => {
  const { image } = await decoder.decode({ frameIndex })
  const { timestamp, duration } = image
  image.close()
  return [timestamp, duration]
}

test('ImageTrackList: an animated AVIF has a still picture and an animation', async (t) => {
  const animated = fixture('avif/panim8_420a.avif')
  const oneFrame = fixture('avif/avis1_8_420.avif')
  // The major brand decides when preferAnimation does not
  const stillFirst = animated.slice()
  stillFirst.set(new TextEncoder().encode('avif'), 8)
  for (const [label, data, preferAnimation, expected] of [
    ['avis', animated, undefined, ['still, 1, 0', 'animated, 3, Infinity, selected']],
    ['avis', animated, true, ['still, 1, 0', 'animated, 3, Infinity, selected']],
    ['avis', animated, false, ['still, 1, 0, selected', 'animated, 3, Infinity']],
    // Chrome selects the second track here, decodes the still picture, and reports two of those
    ['avif', stillFirst, undefined, ['still, 1, 0, selected', 'animated, 3, Infinity']],
    ['avif', stillFirst, true, ['still, 1, 0', 'animated, 3, Infinity, selected']],
    ['one frame', oneFrame, undefined, ['still, 1, 0', 'still, 1, 0, selected']],
  ] as const) {
    for (const source of [data, new Response(data).body!]) {
      const message = `${label}, preferAnimation ${preferAnimation}, ${source === data ? 'buffer' : 'stream'}`
      const decoder = new ImageDecoder({ type: 'image/avif', data: source, preferAnimation })
      await decoder.tracks.ready
      t.deepEqual([...decoder.tracks].map(describe), expected, message)
      t.is(
        decoder.tracks.selectedIndex,
        expected.findIndex((track) => track.endsWith('selected')),
        message,
      )
      t.is(decoder.tracks.selectedTrack, decoder.tracks[decoder.tracks.selectedIndex], message)
      const still = expected[0].endsWith('selected') || data === oneFrame
      t.deepEqual(await timing(decoder), [0, still ? null : 33333], message)
      decoder.close()
    }
  }
})

test('ImageTrack: selected switches between the tracks of an AVIF', async (t) => {
  const data = fixture('avif/panim8_420a.avif')
  const decoder = new ImageDecoder({ type: 'image/avif', data })
  await decoder.completed
  await decoder.tracks.ready
  const [still, animation] = decoder.tracks
  t.deepEqual(await timing(decoder, 2), [66666, 33333])

  const settled: string[] = []
  const pending = [0, 1].map((frameIndex) =>
    outcome(decoder.decode({ frameIndex })).then((result) => settled.push(`${frameIndex} ${result}`)),
  )
  still.selected = true
  t.is(decoder.tracks.selectedTrack, still)
  t.is(decoder.tracks.selectedIndex, 0)
  t.false(animation.selected)
  const [first, second] = [timing(decoder), outcome(decoder.decode({ frameIndex: 1 }))]
  await Promise.all(pending)
  t.deepEqual(settled, ['0 AbortError: Aborted by track change', '1 AbortError: Aborted by track change'])
  t.deepEqual(await first, [0, null])
  t.regex(await second, /^RangeError/)

  animation.selected = true
  t.false(still.selected)
  t.deepEqual(await timing(decoder, 1), [33333, 33333])
  // Not the selected one
  still.selected = false
  t.true(animation.selected)
  t.deepEqual(await timing(decoder), [0, 33333])
  decoder.close()
  t.is(decoder.tracks.length, 0)
})

test('ImageTrack: a track that cannot be decoded fails the decoder only once it is selected', async (t) => {
  // The primary item is one that the file does not have
  const data = fixture('avif/panim8_420a.avif')
  const pitm = Buffer.from(data).indexOf('pitm')
  data[pitm + 9] = 99
  const decoder = new ImageDecoder({ type: 'image/avif', data })
  await decoder.tracks.ready
  t.deepEqual([...decoder.tracks].map(describe), ['still, 0, 0', 'animated, 3, Infinity, selected'])
  t.deepEqual(await timing(decoder), [0, 33333])
  decoder.tracks[0].selected = true
  t.is(await decodes(decoder), 'EncodingError: Failed to decode frame at index 0')
  t.true(decoder.closed)
  t.is(decoder.tracks.length, 0)

  const preferred = new ImageDecoder({ type: 'image/avif', data, preferAnimation: false })
  t.is(await outcome(preferred.tracks.ready), 'InvalidStateError: Failed to retrieve track metadata.')
})

test('ImageDecoder: what a call settles is settled in one order', async (t) => {
  const aborted = 'AbortError: Aborted by failure.'
  const reset = 'AbortError: Aborted by reset.'
  const cases: [string, (decoder: ImageDecoder) => void, string[]][] = [
    ['nothing', () => {}, ['completed resolved', 'ready resolved', '1 resolved', '2 resolved']],
    [
      'close()',
      (decoder) => decoder.close(),
      ['completed resolved', `ready ${aborted}`, `1 ${aborted}`, `2 ${aborted}`],
    ],
    ['reset()', (decoder) => decoder.reset(), ['completed resolved', `1 ${reset}`, `2 ${reset}`, 'ready resolved']],
  ]
  for (const { type, data } of images) {
    for (const [label, act, expected] of cases) {
      const order: string[] = []
      const decoder = new ImageDecoder({ type, data })
      const all = Object.entries({
        ready: outcome(decoder.tracks.ready),
        1: decodes(decoder),
        completed: outcome(decoder.completed),
        2: decodes(decoder),
      }).map(([name, promise]) => promise.then((result) => order.push(`${name} ${result}`)))
      act(decoder)
      await Promise.all(all)
      t.deepEqual(order, expected, `${type}, ${label}`)
      decoder.close()
    }
  }
})

test('ImageDecoder: nothing of it keeps it from being collected', async (t) => {
  const script = `
    const { readFileSync } = require('node:fs')
    const { ImageDecoder } = require('./index.js')
    const data = readFileSync('__test__/fixtures/animated.gif')
    const stream = () => new ReadableStream({ start: (controller) => controller.enqueue(data) })
    const refs = []
    const use = async (source, close) => {
      const decoder = new ImageDecoder({ type: 'image/gif', data: source })
      await decoder.tracks.ready
      const { image } = await decoder.decode()
      image.close()
      decoder.tracks.decoder = decoder
      decoder.tracks[0].decoder = decoder
      refs.push(new WeakRef(decoder), new WeakRef(decoder.tracks), new WeakRef(decoder.tracks[0]))
      if (close) decoder.close()
    }
    ;(async () => {
      for (const source of [() => data, stream]) for (const close of [false, true]) await use(source(), close)
      for (let i = 0; i < 50 && refs.some((ref) => ref.deref()); i++) {
        await new Promise((resolve) => setTimeout(resolve, 10))
        gc()
      }
      console.log(refs.filter((ref) => ref.deref()).length, 'of', refs.length)
    })()
  `
  const env = { ...process.env }
  delete env.WEBCODECS_LOG
  const { stdout } = await promisify(execFile)(process.execPath, ['--expose-gc', '-e', script], {
    env,
    timeout: 60_000,
  })
  t.is(stdout, '0 of 12\n')
})

test('ImageDecoder: a constructor that fails keeps neither its promises nor the error of its stream', async (t) => {
  // It fails when it needs the catch() of its first or its second promise.
  const script = `
    const { ImageDecoder } = require('./index.js')
    const { catch: original } = Promise.prototype
    const refs = []
    let failed = 0
    const fail = (data, at) => {
      let calls = 0
      Promise.prototype.catch = function (...args) {
        refs.push(new WeakRef(this))
        if (++calls === at) throw new RangeError('no catch')
        return original.apply(this, args)
      }
      try {
        new ImageDecoder({ type: 'image/gif', data })
      } catch (error) {
        if (error instanceof RangeError) failed++
      }
      Promise.prototype.catch = original
    }
    const failStream = (at) => {
      let controller
      fail(new ReadableStream({ start: (it) => void (controller = it) }), at)
      const error = new Error('late')
      refs.push(new WeakRef(error))
      controller.error(error)
    }
    ;(async () => {
      for (const at of [1, 2]) {
        fail(new Uint8Array(10), at)
        failStream(at)
      }
      for (let i = 0; i < 50 && refs.some((ref) => ref.deref()); i++) {
        await new Promise((resolve) => setTimeout(resolve, 10))
        gc()
      }
      console.log(failed, 'failed,', refs.filter((ref) => ref.deref()).length, 'of', refs.length, 'left')
    })()
  `
  const env = { ...process.env }
  delete env.WEBCODECS_LOG
  const { stdout } = await promisify(execFile)(process.execPath, ['--expose-gc', '-e', script], {
    env,
    timeout: 60_000,
  })
  t.is(stdout, '4 failed, 0 of 8 left\n')
})
