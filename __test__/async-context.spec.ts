/**
 * AsyncLocalStorage and async_hooks: callbacks run in the async context in which their codec or
 * demuxer was made, as those of Node's own objects do, and that context keeps nothing alive.
 */

import { AsyncLocalStorage, createHook } from 'node:async_hooks'
import { execFile } from 'node:child_process'
import path from 'node:path'
import { promisify } from 'node:util'

import test from 'ava'

import { Mp4Demuxer, VideoDecoder, VideoEncoder, VideoFrame } from '../index.js'

const execFileAsync = promisify(execFile)
const ROOT = path.join(import.meta.dirname, '..')
const BUNNY = path.join(import.meta.dirname, 'fixtures', 'small_buck_bunny.mp4')

/** Each entry is what happened and the store that was set then. */
function recorder() {
  const storage = new AsyncLocalStorage<string>()
  const log: string[] = []
  return { storage, log, note: (what: string) => void log.push(`${what}: ${storage.getStore()}`) }
}

const blackFrame = () =>
  new VideoFrame(new Uint8Array(64 * 96), { format: 'I420', codedWidth: 64, codedHeight: 64, timestamp: 0 })

test('the callbacks and listeners of a codec run in the context of its constructor', async (t) => {
  const { storage, log, note } = recorder()
  let fail: () => void
  const failed = new Promise<void>((resolve) => (fail = resolve))
  const encoder = storage.run('constructor', () => {
    return new VideoEncoder({
      output: async () => {
        note('output')
        await Promise.resolve()
        note('after its await')
      },
      error: () => (note('error'), fail()),
    })
  })
  await storage.run('caller', async () => {
    encoder.ondequeue = () => note('ondequeue')
    encoder.addEventListener('dequeue', () => note('listener'))
    encoder.configure({ codec: 'vp8', width: 64, height: 64 })
    encoder.encode(blackFrame())
    await encoder.flush()
    note('after flush()')
    encoder.configure({ codec: 'none', width: 64, height: 64 })
    await failed
    // A dispatch of the page runs the listeners at once, so in its own context.
    encoder.dispatchEvent(new Event('dequeue'))
  })
  t.deepEqual(log, [
    'ondequeue: constructor',
    'listener: constructor',
    'output: constructor',
    'after its await: constructor',
    'after flush(): caller',
    'error: constructor',
    'ondequeue: caller',
    'listener: caller',
  ])
})

test('the callbacks of a demuxer run in the context of its constructor', async (t) => {
  const { storage, log, note } = recorder()
  let fail: () => void
  const failed = new Promise<void>((resolve) => (fail = resolve))
  const demuxer = storage.run('constructor', () => {
    return new Mp4Demuxer({
      videoOutput: async () => {
        note('videoOutput')
        await Promise.resolve()
        note('after its await')
        throw new Error('expected')
      },
      error: () => (note('error'), fail()),
    })
  })
  await storage.run('caller', async () => {
    await demuxer.load(BUNNY)
    // Whether the promise is rejected depends on what is over first.
    await demuxer.demuxAsync(1).catch(() => {})
    await failed
  })
  demuxer.close()
  t.deepEqual(log, ['videoOutput: constructor', 'after its await: constructor', 'error: constructor'])
})

test('what callbacks throw is an uncaught exception in their context, or an error of their domain', async (t) => {
  // In a process of its own, because loading node:domain changes how Node.js reports exceptions
  const script = `
    const { AsyncLocalStorage } = require('node:async_hooks')
    const domain = require('node:domain')
    const { AudioDecoder, EncodedAudioChunk } = require('./index.js')
    const storage = new AsyncLocalStorage()
    const seen = []
    const note = (where) => (thrown) => seen.push(where + ' ' + (thrown.message ?? thrown) + ': ' + storage.getStore())
    process.on('uncaughtException', note('uncaught'))
    const callbacks = {
      output(data) { data.close(); throw new Error('output') },
      error() { throw new Error('error') },
    }
    const pause = () => new Promise((resolve) => setTimeout(resolve, 10))
    const until = async (count) => { while (seen.length < count) await pause() }
    async function use(decoder) {
      const config = { codec: 'pcm-s16', sampleRate: 48000, numberOfChannels: 1 }
      const once = { once: true }
      decoder.addEventListener('dequeue', () => { throw 'a string' }, once)
      decoder.addEventListener('dequeue', () => { throw new Error('listener') }, once)
      decoder.addEventListener('dequeue', { handleEvent() { throw new Error('handleEvent') } }, once)
      decoder.configure(config)
      decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: 0, data: new Uint8Array(960) }))
      await decoder.flush()
      decoder.configure({ ...config, codec: 'none' })
    }
    async function main() {
      await use(storage.run('store', () => new AudioDecoder(callbacks)))
      await until(5)
      const ofDecoder = domain.create().on('error', note('domain'))
      await use(storage.run('store', () => ofDecoder.run(() => new AudioDecoder(callbacks))))
      await until(10)
      console.log(JSON.stringify(seen.sort()))
    }
    main()
  `
  const { stdout } = await execFileAsync(process.execPath, ['-e', script], { cwd: ROOT, timeout: 60_000 })
  const thrown = ['a string', 'error', 'handleEvent', 'listener', 'output']
  t.deepEqual(
    JSON.parse(stdout),
    ['domain', 'uncaught'].flatMap((where) => thrown.map((what) => `${where} ${what}: store`)),
  )
})

test('async_hooks see a resource with the name of the class', (t) => {
  const types: string[] = []
  const hook = createHook({ init: (_id, type) => void types.push(type) }).enable()
  const callbacks = { output() {}, error() {} }
  const codecs = [new VideoEncoder(callbacks), new VideoDecoder(callbacks)]
  new Mp4Demuxer({ error() {} }).close()
  hook.disable()
  for (const codec of codecs) codec.close()
  t.deepEqual(types, ['VideoEncoder', 'VideoDecoder', 'Mp4Demuxer'])
})

test('a store that refers to an object does not keep it alive', async (t) => {
  const script = `
    const lib = require('./index.js')
    const { AsyncLocalStorage } = require('node:async_hooks')
    const storage = new AsyncLocalStorage()
    const png = require('node:fs').readFileSync('__test__/fixtures/test.png')
    const callbacks = { output() {}, error() {} }
    const make = {
      ImageDecoder: () => new lib.ImageDecoder({ type: 'image/png', data: png }),
      Mp4Demuxer: () => new lib.Mp4Demuxer(callbacks),
      MkvMuxer: () => new lib.MkvMuxer(),
    }
    for (const name of ['VideoEncoder', 'VideoDecoder', 'AudioEncoder', 'AudioDecoder']) {
      make[name] = () => new lib[name](callbacks)
    }
    const left = {}
    async function main() {
      for (const [name, construct] of Object.entries(make)) {
        for (const close of [true, false]) {
          const refs = Array.from({ length: 20 }, () => {
            const store = {}
            return storage.run(store, () => {
              store.object = construct()
              store.object.addEventListener?.('dequeue', () => {})
              if (close) store.object.close()
              return new WeakRef(store.object)
            })
          })
          const alive = () => refs.filter((ref) => ref.deref()).length
          for (let round = 0; round < 40 && alive(); round++) {
            await new Promise((resolve) => setTimeout(resolve, 5))
            gc()
          }
          left[name + (close ? ' closed' : '')] = alive()
        }
      }
      console.log(JSON.stringify(left))
    }
    main()
  `
  const env = { ...process.env }
  delete env.WEBCODECS_LOG
  const { stdout } = await execFileAsync(process.execPath, ['--expose-gc', '-e', script], { cwd: ROOT, env })
  const left = Object.entries(JSON.parse(stdout) as Record<string, number>)
  t.is(left.length, 14)
  t.deepEqual(
    left.filter(([, count]) => count > 0),
    [],
  )
})
