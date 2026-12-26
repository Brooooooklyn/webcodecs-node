/**
 * Terminates workers in the middle of endless loops that call the package, and prints a line for
 * each work when all its workers have ended. A worker that does not end is reported and ends the
 * process.
 *
 * Usage: node worker-terminate-probe.cjs [name]
 */

const { writeSync } = require('node:fs')
const { Worker } = require('node:worker_threads')

/** Asynchronous work that keeps threads of the package busy */
const BLOCKING = {
  support: () => webcodecs.VideoDecoder.isConfigSupported({ codec: 'vp8', codedWidth: 64, codedHeight: 64 }),
  demux: () => {
    const demuxer = new webcodecs.MkvDemuxer({ videoOutput: async () => {}, error() {} })
    return demuxer.loadBuffer(file()).then(() => demuxer.demuxAsync())
  },
  next: () => {
    const demuxer = new webcodecs.MkvDemuxer({ error() {} })
    return demuxer.loadBuffer(file()).then(() => demuxer[Symbol.asyncIterator]().next())
  },
  'ImageDecoder of a stream that fails': () => {
    const data = new ReadableStream({ pull: (controller) => controller.error(new Error('no data')) })
    return new webcodecs.ImageDecoder({ type: 'image/gif', data }).completed.catch(() => {})
  },
}

/**
 * Methods that call JS, which is nearly always what terminate() interrupts here: spin() takes much
 * longer than all the rest. `objects` is there once per worker.
 */
const CALLING_JS = {
  'VideoEncoder.isConfigSupported()': () => webcodecs.VideoEncoder.isConfigSupported(slow('codec', 'vp8')),
  'VideoDecoder.isConfigSupported()': () => webcodecs.VideoDecoder.isConfigSupported(slow('codec', 'vp8')),
  'AudioEncoder.isConfigSupported()': () => webcodecs.AudioEncoder.isConfigSupported(slow('codec', 'opus')),
  'AudioDecoder.isConfigSupported()': () => webcodecs.AudioDecoder.isConfigSupported(slow('codec', 'opus')),
  'configure()': () => objects.encoder.configure(slow('codec', 'vp8')),
  'dispatchEvent()': () => objects.encoder.dispatchEvent(new Event('slow')),
  'stopImmediatePropagation() after dispatchEvent()': () => objects.stopLate(),
  'new VideoFrame()': () => new webcodecs.VideoFrame(new Uint8Array(6), slow('format', 'I420')),
  'copyTo()': () => objects.frame.copyTo(new Uint8Array(6), slow('format', 'RGBA')),
  'copyTo() of a closed frame': () => objects.closed.copyTo(new Uint8Array(6)),
  'isTypeSupported()': () => webcodecs.ImageDecoder.isTypeSupported({ toString: () => spin('image/gif') }),
  'ImageDecoder.decode()': () => objects.images.decode(slow('frameIndex', 0)),
  'new ImageDecoder() of a stream': () =>
    new webcodecs.ImageDecoder({ type: 'image/gif', data: { getReader: () => objects.reader } }),
  transfer: () =>
    new webcodecs.EncodedVideoChunk({
      type: 'key',
      timestamp: 0,
      data: new Uint8Array(4),
      transfer: [new ArrayBuffer(8)],
    }),
  'addEventListener() after one with a signal': () => objects.encoder.addEventListener('other', () => {}),
  // Node calls the hook when a codec or a demuxer makes its threadsafe function.
  'new VideoDecoder() with async_hooks': () => objects.hooked(() => new webcodecs.VideoDecoder(objects.callbacks)),
  'new Mp4Demuxer() with async_hooks': () => objects.hooked(() => new webcodecs.Mp4Demuxer(objects.callbacks)),
}

const file = () => {
  const muxer = new webcodecs.MkvMuxer()
  muxer.addVideoTrack({ codec: 'vp8', width: 16, height: 16 })
  for (let i = 0; i < 100; i++) {
    muxer.addVideoChunk(new webcodecs.EncodedVideoChunk({ type: 'key', timestamp: i * 1000, data: new Uint8Array(9) }))
  }
  return muxer.finalize()
}

function spin(value) {
  const end = performance.now() + 2
  while (performance.now() < end);
  return value
}

function slow(name, value) {
  return {
    get [name]() {
      return spin(value)
    },
  }
}

function makeObjects() {
  const init = { format: 'I420', codedWidth: 2, codedHeight: 2, timestamp: 0 }
  const encoder = new webcodecs.VideoEncoder({ output() {}, error() {} })
  encoder.addEventListener('slow', () => spin())
  // Only events in dispatch have the function of the package. After that it calls the one of the page.
  let stopLate
  encoder.addEventListener('stop', (event) => {
    stopLate = event.stopImmediatePropagation.bind(event)
  })
  encoder.dispatchEvent(new Event('stop'))
  Event.prototype.stopImmediatePropagation = () => spin()
  const frame = new webcodecs.VideoFrame(new Uint8Array(6), init)
  const closed = frame.clone()
  closed.close()
  const gif = Buffer.from('R0lGODlhAQABAAAAACwAAAAAAQABAAA=', 'base64')
  const images = new webcodecs.ImageDecoder({ type: 'image/gif', data: gif })
  const callbacks = { output() {}, error() {} }
  const reader = {
    closed: Promise.resolve(),
    cancel: () => Promise.resolve(),
    read: () => spin(new Promise(() => {})),
  }
  const { signal } = new AbortController()
  encoder.addEventListener('signal', () => {}, { signal })
  Object.defineProperty(signal, 'aborted', { get: () => spin(false) })
  globalThis.structuredClone = () => spin()
  const hook = require('node:async_hooks').createHook({ init: (id, type) => void (type !== 'PROMISE' && spin()) })
  const hooked = (make) => {
    hook.enable()
    return make()
  }
  // The exception of a closed frame is made by JS of Node.
  globalThis.DOMException = class extends DOMException {
    constructor(...args) {
      super(...args)
      spin()
    }
  }
  return { encoder, stopLate, frame, closed, images, callbacks, reader, hooked }
}

const awaitForever = async (start) => {
  try {
    for (;;) await start()
  } catch (error) {
    // The test wants no output there.
    require('node:fs').writeSync(2, `${error}\n`)
  }
}

const callForever = (start) => {
  for (;;) {
    try {
      start()
    } catch {}
  }
}

const load = `const webcodecs = require(${JSON.stringify(require.resolve('../../index.js'))})`
const ready = "require('node:worker_threads').parentPort.postMessage('ready')"

const blocking = (start) => `
  ${load}
  const file = ${String(file)}
  for (let i = 0; i < 20; i++) void (${String(awaitForever)})(${String(start)})
  ${ready}
`

const callingJs = (start) => `
  ${load}
  ${String(spin)}
  ${String(slow)}
  const objects = (${String(makeObjects)})()
  ${ready}
  ;(${String(callForever)})(${String(start)})
`

/** Only the worker loads the package, so its runtime ends with the worker. */
async function terminate(name, source, delay) {
  const worker = new Worker(source, { eval: true })
  const exited = new Promise((resolve) => worker.once('exit', resolve))
  await Promise.race([exited, new Promise((resolve) => worker.once('message', resolve))])
  await new Promise((resolve) => setTimeout(resolve, delay))
  void worker.terminate()
  // Not process.exit(), which would wait for the worker as well.
  const hung = setTimeout(() => {
    writeSync(1, `${name}: a worker does not end\n`)
    process.kill(process.pid, 'SIGKILL')
  }, 30_000)
  await exited
  clearTimeout(hung)
}

async function main() {
  const only = process.argv[2]
  for (const [name, start] of Object.entries(BLOCKING)) {
    if (only && only !== name) continue
    for (let i = 0; i < 25; i++) await terminate(name, blocking(start), i % 5)
    console.log(`${name}: ok`)
  }
  for (const [name, start] of Object.entries(CALLING_JS)) {
    if (only && only !== name) continue
    for (let i = 0; i < 3; i++) await terminate(name, callingJs(start), 5 + i)
    console.log(`${name}: ok`)
  }
}

void main()
