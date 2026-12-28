/**
 * What the exported classes have in common with those of a browser: they are constructed with `new`
 * only (Node-API itself calls the constructor of a native class like any function), their members
 * can be replaced and refuse objects of other classes.
 */

import { execFile } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { mock } from 'node:test'
import { promisify } from 'node:util'

import test from 'ava'

import * as webcodecs from '../index.js'

type Callable = (this: unknown, ...args: unknown[]) => unknown

const codecInit = { output() {}, error() {} }
const chunkInit = { type: 'key', timestamp: 0, data: new Uint8Array(1) }

/** Arguments that every class with a constructor accepts */
const constructors: Record<string, unknown[]> = {
  VideoEncoder: [codecInit],
  VideoDecoder: [codecInit],
  AudioEncoder: [codecInit],
  AudioDecoder: [codecInit],
  VideoFrame: [new Uint8Array(64), { format: 'RGBA', codedWidth: 4, codedHeight: 4, timestamp: 0 }],
  VideoColorSpace: [],
  DOMRectReadOnly: [],
  AudioData: [
    {
      format: 'f32',
      sampleRate: 48_000,
      numberOfFrames: 4,
      numberOfChannels: 1,
      timestamp: 0,
      data: new Float32Array(4),
    },
  ],
  EncodedVideoChunk: [chunkInit],
  EncodedAudioChunk: [chunkInit],
  ImageDecoder: [{ type: 'image/png', data: new Uint8Array(64) }],
  Mp4Demuxer: [{ error() {} }],
  WebMDemuxer: [{ error() {} }],
  MkvDemuxer: [{ error() {} }],
  Mp4Muxer: [],
  WebMMuxer: [],
  MkvMuxer: [],
}

/** Classes whose objects only the module makes */
const illegal = ['ImageTrack', 'ImageTrackList']

const exported = webcodecs as unknown as Record<string, unknown>

test('this file knows every exported class', (t) => {
  const isClass = (name: string) => /^[A-Z]/.test(name) && typeof exported[name] === 'function'
  const classes = Object.keys(exported).filter(isClass)
  t.deepEqual(classes.sort(), [...Object.keys(constructors), ...illegal].sort())
})

for (const [name, args] of Object.entries(constructors)) {
  test(`${name}() without new throws a TypeError`, (t) => {
    const Class = exported[name] as new (...args: unknown[]) => object
    const call = exported[name] as Callable
    const existing = new Class(...args)
    t.true(existing instanceof Class)
    class Derived extends Class {}
    t.true(new Derived(...args) instanceof Derived)
    const expected = { instanceOf: TypeError, message: `Class constructor ${name} cannot be invoked without 'new'` }
    // Twice, as the first call was once taken for a construction of its `this`.
    for (const [index, self] of [undefined, undefined, exported, {}, null, 1, existing].entries()) {
      t.throws(() => call.apply(self, args), expected, `this number ${index}`)
    }
    if ('close' in existing) (existing.close as () => void)()
  })
}

for (const name of illegal) {
  test(`${name} cannot be constructed`, (t) => {
    const Class = exported[name] as new () => object
    t.throws(() => new Class(), { instanceOf: TypeError, message: 'Illegal constructor' })
    t.throws(() => (exported[name] as Callable)(), { instanceOf: TypeError, message: 'Illegal constructor' })
  })
}

const classNames = [...Object.keys(constructors), ...illegal]
const objects = () => Object.entries(constructors).map(([name, args]) => new (exported[name] as any)(...args) as object)

for (const name of classNames) {
  const Class = exported[name] as { new (...args: unknown[]): object; prototype: object }

  test(`${name}: members of an object of another class are a TypeError`, (t) => {
    const foreign = [{}, 5, null, undefined, Class.prototype, Object.create(Class.prototype)]
    foreign.push(...objects().filter((object) => !(object instanceof Class)))
    const illegalInvocation = { instanceOf: TypeError, message: 'Illegal invocation' }
    const members = Object.entries(Object.getOwnPropertyDescriptors(Class.prototype))
    let accessors = 0
    for (const [key, property] of members) {
      if (key === 'constructor') continue
      const [get, set] = ['get', 'set'].map((name) => Reflect.get(property, name))
      for (const object of foreign) {
        const calls = get ? [() => get.call(object)] : [() => Reflect.apply(property.value, object, [])]
        if (set) calls.push(() => set.call(object, true))
        for (const call of calls) t.throws(call, illegalInvocation, `${key} of ${String(object)}`)
      }
      if (get) {
        accessors++
        t.is(get.name, `get ${key}`)
      }
    }
    t.true(accessors > 0)
  })

  test(`${name}: objects say what they are, and static methods can be replaced`, (t) => {
    t.is(Object.prototype.toString.call(Class.prototype), `[object ${name}]`)
    for (const [key, property] of Object.entries(Object.getOwnPropertyDescriptors(Class))) {
      if (typeof property.value !== 'function') continue
      const { value, ...flags } = property
      t.deepEqual(flags, { writable: true, enumerable: true, configurable: true }, key)
      const mocked = mock.method(Class as any, key, () => 'mocked')
      t.is((Class as any)[key](), 'mocked')
      mocked.mock.restore()
      t.is((Class as any)[key], value)
    }
  })
}

function runScript(script: string) {
  const { WEBCODECS_LOG: _, ...env } = process.env
  const options = { cwd: join(import.meta.dirname, '..'), env, timeout: 60_000 }
  return promisify(execFile)(process.execPath, ['--expose-gc', '-e', script], options)
}

test('objects of a second copy of the package are as good', async (t) => {
  // Loading the file again makes new classes, as a second file does.
  const script = `
    const first = require('./index.js')
    const file = Object.keys(require.cache).find((name) => name.endsWith('.node'))
    const second = { exports: {} }
    process.dlopen(second, file)
    const init = { format: 'RGBA', codedWidth: 4, codedHeight: 4, timestamp: 5 }
    const seen = []
    for (const [mine, other] of [[first, second.exports], [second.exports, first]]) {
      const frame = new other.VideoFrame(new Uint8Array(64), init)
      seen.push(frame instanceof mine.VideoFrame)
      seen.push(new mine.VideoFrame(frame).timestamp, new mine.VideoFrame(frame, { timestamp: 6 }).timestamp)
    }
    // An exception of page code is not swallowed, and no other source asks it.
    const hasInstance = (value) => { if (value.odd) throw new RangeError('mine'); return true }
    Object.defineProperty(first.VideoFrame, Symbol.hasInstance, { value: hasInstance })
    seen.push(new first.VideoFrame(new Uint8Array(64), init).timestamp)
    try { new first.VideoFrame({ odd: true }, init) } catch (error) { seen.push(error.message) }
    console.log(JSON.stringify(seen))
  `
  const { stdout } = await runScript(script)
  t.deepEqual(JSON.parse(stdout), [false, 5, 6, false, 5, 6, 5, 'mine'])
})

test('copyTo() works in turns with the classes of two copies of the package', async (t) => {
  // This ended the process: each turn added a cleanup hook to an env that had it already.
  const script = `
    const first = require('./index.js')
    const file = Object.keys(require.cache).find((name) => name.endsWith('.node'))
    const second = { exports: {} }
    process.dlopen(second, file)
    const init = { format: 'RGBA', codedWidth: 4, codedHeight: 4, timestamp: 0 }
    const pixels = Uint8Array.from({ length: 64 }, (_, i) => i)
    const turns = [first, second.exports, first, second.exports, first].map(async ({ VideoFrame }) => {
      const frame = new VideoFrame(pixels, init)
      const copy = new Uint8Array(64)
      await frame.copyTo(copy)
      frame.close()
      const resizable = await new VideoFrame(pixels, init).copyTo(new Uint8Array(new ArrayBuffer(64, { maxByteLength: 65 })))
        .then(() => 'copied', (error) => error.name)
      return [copy.every((value, i) => value === i), resizable]
    })
    Promise.all(turns).then((seen) => console.log(JSON.stringify(seen)))
  `
  const { stdout } = await runScript(script)
  const seen = JSON.parse(stdout)
  t.deepEqual(seen, Array(5).fill([true, 'TypeError']))
})

for (const maker of ['first', 'second']) {
  test(`frames that the ${maker} of two copies of the package made can outlive its env`, async (t) => {
    // Their bytes were taken off the count of an env that Node had freed. V8 learns of them only
    // above 256 MiB, so there have to be many. Node fails a process that ends with a signal.
    const script = `
      const loaded = { first: require('./index.js') }
      const file = Object.keys(require.cache).find((name) => name.endsWith('.node'))
      const second = { exports: {} }
      process.dlopen(second, file)
      loaded.second = second.exports
      const maker = loaded.${maker}
      const keeper = loaded.${maker === 'first' ? 'second' : 'first'}
      const init = { format: 'I420', codedWidth: 4096, codedHeight: 4096, timestamp: 0 }
      const pixels = new Uint8Array(4096 * 4096 * 1.5)
      globalThis.frames = Array.from({ length: 16 }, () => {
        const frame = new maker.VideoFrame(pixels, init)
        const kept = new keeper.VideoFrame(frame)
        frame.close()
        return kept
      })
      console.log(frames.length)
    `
    const { stdout } = await runScript(script)
    t.is(stdout.trim(), '16')
  })
}

for (const maker of [0, 1]) {
  test(`copy ${maker + 1} of the package made codecs whose ondequeue the other copy sets`, async (t) => {
    // The handler was a reference of the env that set it, which can end before the codec. Only
    // AddressSanitizer is sure to notice that.
    const script = `
      const first = require('./index.js')
      const second = { exports: {} }
      process.dlopen(second, Object.keys(require.cache).find((name) => name.endsWith('.node')))
      const loaded = [first, second.exports]
      const maker = loaded[${maker}]
      const other = loaded[${1 - maker}]
      const { set } = Object.getOwnPropertyDescriptor(other.VideoEncoder.prototype, 'ondequeue')
      let calls = 0
      globalThis.kept = Array.from({ length: 20 }, () => {
        const encoder = new maker.VideoEncoder({ output() {}, error() {} })
        set.call(encoder, () => calls++)
        set.call(encoder, () => calls++)
        encoder.dispatchEvent(new Event('dequeue'))
        return encoder
      })
      console.log(calls)
    `
    const { stdout } = await runScript(script)
    t.is(stdout.trim(), '20')
  })
}

test('a second file of the package can change what the event loop waits for', async (t) => {
  // It has variables of its own, where it looked for the env of the codec in vain. So the process
  // ended before the event, or never.
  const directory = mkdtempSync(join(tmpdir(), 'webcodecs-copy-'))
  t.teardown(() => rmSync(directory, { recursive: true, force: true, maxRetries: 10 }))
  for (const what of ['set', 'clear']) {
    const script = `
      const { AudioDecoder, EncodedAudioChunk } = require('./index.js')
      const file = Object.keys(require.cache).find((name) => name.endsWith('.node'))
      const other = ${JSON.stringify(join(directory, `${what}.node`))}
      require('node:fs').copyFileSync(file, other)
      const copy = { exports: {} }
      process.dlopen(copy, other)
      const { set } = Object.getOwnPropertyDescriptor(copy.exports.AudioDecoder.prototype, 'ondequeue')
      let events = 0
      const count = () => events++
      const decoder = new AudioDecoder({ output() {}, error() {} })
      decoder.configure({ codec: 'pcm-s16', sampleRate: 48000, numberOfChannels: 1 })
      if (${what === 'clear'}) decoder.ondequeue = count
      decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: 0, data: new Uint8Array(960) }))
      // The event for the chunk that it drops is on its way.
      decoder.reset()
      set.call(decoder, ${what === 'clear'} ? null : count)
      process.on('exit', () => console.log(events))
    `
    const { stdout } = await runScript(script)
    t.is(stdout.trim(), what === 'set' ? '1' : '0', what)
  }
})

test('observers of one copy of the package on a frame of the other', async (t) => {
  // A frame has observers from all, and is collected or closed after the env of either one ended. The
  // third copy is another file, as in the node_modules of another package, with variables of its own.
  const directory = mkdtempSync(join(tmpdir(), 'webcodecs-copy-'))
  t.teardown(() => rmSync(directory, { recursive: true, force: true, maxRetries: 10 }))
  const script = `
    const loaded = [require('./index.js')]
    const file = Object.keys(require.cache).find((name) => name.endsWith('.node'))
    const other = ${JSON.stringify(join(directory, 'copy.node'))}
    require('node:fs').copyFileSync(file, other)
    for (const path of [file, other]) {
      const copy = { exports: {} }
      process.dlopen(copy, path)
      loaded.push(copy.exports)
    }
    const init = { format: 'RGBA', codedWidth: 64, codedHeight: 64, timestamp: 0 }
    const calls = []
    const observed = (name) => loaded.map(({ VideoFrame }, maker) => {
      const frame = new VideoFrame(new Uint8Array(64 * 64 * 4), init)
      for (const [i, { registerVideoFrameCloseObserver }] of loaded.entries()) {
        registerVideoFrameCloseObserver(frame, () => calls.push(name + maker + i))
      }
      return frame
    })
    const open = observed('open')
    for (const frame of observed('closed')) frame.close()
    open.length = 0
    for (let i = 0; i < 4; i++) gc()
    globalThis.kept = observed('kept')
    console.log(JSON.stringify(calls))
  `
  const { stdout } = await runScript(script)
  t.deepEqual(
    JSON.parse(stdout),
    [0, 1, 2].flatMap((maker) => [0, 1, 2].map((observer) => `closed${maker}${observer}`)),
  )
})

test('a second file of the package can change an ImageTrack selection and settle pending decode()', async (t) => {
  // On Node.js, V8 enforces a FunctionTemplate signature on prototype methods across addon copies
  // (throwing Illegal invocation), whereas accessors like ImageTrack.prototype.selected enter the
  // second copy's Rust code and must route reject_calls to the owning copy's DECODE_CALLS table.
  const directory = mkdtempSync(join(tmpdir(), 'webcodecs-copy-'))
  t.teardown(() => rmSync(directory, { recursive: true, force: true, maxRetries: 10 }))
  const other = join(directory, 'image-decoder-copy.node')
  const gif = join(import.meta.dirname, 'fixtures', 'animated.gif')
  const script = `
    (async () => {
      const fs = require('node:fs')
      const { ImageDecoder } = require('./index.js')
      const file = Object.keys(require.cache).find((name) => name.endsWith('.node'))
      const other = ${JSON.stringify(other)}
      fs.copyFileSync(file, other)
      const copy = { exports: {} }
      process.dlopen(copy, other)
      const gif = fs.readFileSync(${JSON.stringify(gif)})
      const makeDecoder = () => {
        const stream = new ReadableStream({
          start(controller) {
            controller.enqueue(gif.subarray(0, 200))
          },
        })
        return new ImageDecoder({ type: 'image/gif', data: stream })
      }
      const { set } = Object.getOwnPropertyDescriptor(copy.exports.ImageTrack.prototype, 'selected')

      // Case 1: cross-copy track deselection settles pending decode() with track-change AbortError.
      const decoder = makeDecoder()
      await decoder.tracks.ready
      const pending = decoder.decode({ frameIndex: 999 }).then(
        () => 'resolved',
        (error) => error.name + ': ' + error.message,
      )
      set.call(decoder.tracks[0], false)
      const settled = await pending
      const selected = decoder.tracks[0].selected
      decoder.close()
      await decoder.completed.catch(() => {})

      // Case 2: immediate owner decode() (valid and invalid options) after cross-copy deselection
      // preserves FIFO order.
      const decoder2 = makeDecoder()
      await decoder2.tracks.ready
      const order = []
      const first = decoder2.decode({ frameIndex: 999 }).then(
        () => order.push('first:ok'),
        (error) => order.push('first:' + error.name + ': ' + error.message),
      )
      set.call(decoder2.tracks[0], false)
      const second = decoder2.decode({ frameIndex: -1 }).then(
        () => order.push('second:ok'),
        (error) => order.push('second:' + error.name),
      )
      const third = decoder2.decode({ frameIndex: 0 }).then(
        () => order.push('third:ok'),
        (error) => order.push('third:' + error.name + ': ' + error.message),
      )
      await Promise.all([first, second, third])
      decoder2.close()
      await decoder2.completed.catch(() => {})

      // Case 3: immediate owner reset() after cross-copy deselection keeps the track-change reason.
      const decoder3 = makeDecoder()
      await decoder3.tracks.ready
      const beforeReset = decoder3.decode({ frameIndex: 999 }).then(
        () => 'resolved',
        (error) => error.name + ': ' + error.message,
      )
      set.call(decoder3.tracks[0], false)
      decoder3.reset()
      const afterReset = await beforeReset
      decoder3.close()
      await decoder3.completed.catch(() => {})

      // Case 4: immediate owner close() after cross-copy deselection keeps the track-change reason.
      const decoder4 = makeDecoder()
      await decoder4.tracks.ready
      const beforeClose = decoder4.decode({ frameIndex: 999 }).then(
        () => 'resolved',
        (error) => error.name + ': ' + error.message,
      )
      set.call(decoder4.tracks[0], false)
      decoder4.close()
      const afterClose = await beforeClose
      await decoder4.completed.catch(() => {})

      console.log(JSON.stringify({ settled, selected, closed: decoder.closed, order, afterReset, afterClose }))
    })().catch((error) => {
      console.error(error)
      process.exitCode = 1
    })
  `
  const { stdout } = await runScript(script)
  t.deepEqual(JSON.parse(stdout), {
    settled: 'AbortError: Aborted by track change',
    selected: false,
    closed: true,
    order: [
      'first:AbortError: Aborted by track change',
      'second:TypeError',
      'third:InvalidStateError: No selected track.',
    ],
    afterReset: 'AbortError: Aborted by track change',
    afterClose: 'AbortError: Aborted by track change',
  })
})
