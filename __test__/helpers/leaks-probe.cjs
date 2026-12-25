/**
 * Child process of leaks.spec.ts: `node leaks-probe.cjs main|worker|terminate|finalize|load`. Uses one object of each
 * class and leaves everything as it is, when the env ends: open, with callbacks and listeners, with
 * promises and streams that wait. The env has to free all of it.
 */
const { Worker, isMainThread, parentPort, workerData } = require('node:worker_threads')

const lib = workerData?.mode === 'load' ? undefined : require('../../index.js')

const size = { width: 320, height: 240 }
const kept = (globalThis.kept = [])
const keep = (value) => {
  kept.push(value)
  return value
}
const report = () => {}

const picture = (timestamp = 0) =>
  new lib.VideoFrame(new Uint8Array(size.width * size.height * 4).fill(timestamp % 251), {
    format: 'RGBA',
    codedWidth: size.width,
    codedHeight: size.height,
    timestamp,
  })
const sound = () =>
  new lib.AudioData({
    format: 'f32',
    sampleRate: 48_000,
    numberOfChannels: 2,
    numberOfFrames: 4800,
    timestamp: 0,
    data: new Float32Array(9600),
  })

/** Chunks with their metadata, from encoders that stay open */
async function encoded() {
  const video = []
  const encoder = keep(new lib.VideoEncoder({ output: (...chunk) => keep(video).push(chunk), error: report }))
  encoder.addEventListener('dequeue', () => encoder.state)
  encoder.ondequeue = () => encoder.state
  encoder.configure({ codec: 'avc1.64000d', ...size })
  for (let i = 0; i < 5; i++) encoder.encode(keep(picture(i * 33_333)))
  await encoder.flush()

  const audio = []
  const audioEncoder = keep(new lib.AudioEncoder({ output: (...chunk) => keep(audio).push(chunk), error: report }))
  audioEncoder.configure({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 2 })
  audioEncoder.encode(keep(sound()))
  await audioEncoder.flush()

  // There is work left at the end of the env
  const chunks = { video: [...video], audio: [...audio] }
  encoder.encode(keep(picture(200_000)))
  audioEncoder.encode(keep(sound()))
  return chunks
}

function muxed({ video, audio }, options) {
  const muxer = keep(new lib.Mp4Muxer(options))
  muxer.addVideoTrack({ codec: 'avc1.64000d', ...size, description: video[0][1].decoderConfig.description })
  muxer.addAudioTrack({
    codec: 'opus',
    sampleRate: 48_000,
    numberOfChannels: 2,
    description: audio[0][1].decoderConfig.description,
  })
  for (const [chunk] of video) muxer.addVideoChunk(chunk)
  for (const [chunk] of audio) muxer.addAudioChunk(chunk)
  return muxer
}

async function demuxed(file) {
  const videoDecoder = keep(new lib.VideoDecoder({ output: keep, error: report }))
  const audioDecoder = keep(new lib.AudioDecoder({ output: keep, error: report }))
  const demuxer = keep(
    new lib.Mp4Demuxer({
      videoOutput: (chunk) => videoDecoder.decode(chunk),
      audioOutput: (chunk) => audioDecoder.decode(chunk),
      error: report,
    }),
  )
  await demuxer.loadBuffer(file)
  videoDecoder.configure(demuxer.videoDecoderConfig)
  audioDecoder.configure(demuxer.audioDecoderConfig)
  await demuxer.demuxAsync()
  await videoDecoder.flush()

  const read = keep(new lib.Mp4Demuxer({ error: report }))
  await read.loadBuffer(file)
  for await (const chunk of read) {
    keep(chunk)
    break
  }
  keep(read[Symbol.asyncIterator]()).next().then(keep, report)
}

// A PNG of one red pixel
const png = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==',
  'base64',
)

async function images() {
  const decoder = keep(new lib.ImageDecoder({ data: png, type: 'image/png' }))
  keep((await decoder.decode()).image)
  // Streams whose rest never comes
  for (const start of [png.subarray(0, 40), png]) {
    const data = new ReadableStream({ start: (controller) => controller.enqueue(new Uint8Array(start)) })
    const streamed = keep(new lib.ImageDecoder({ data, type: 'image/png' }))
    streamed.completed.catch(report)
    streamed.decode().then(keep, report)
  }
  await new Promise((resolve) => setTimeout(resolve, 50))
}

/** A second copy of the package and objects that belong to both */
function twice() {
  const second = { exports: {} }
  process.dlopen(second, addon())
  const init = { timestamp: 1 }
  for (const [mine, other] of [
    [lib, second.exports],
    [second.exports, lib],
  ]) {
    const frame = keep(new mine.VideoFrame(picture(), init))
    keep(new other.VideoFrame(frame, init))
    for (const { registerVideoFrameCloseObserver } of [mine, other]) {
      registerVideoFrameCloseObserver(frame, () => frame.timestamp)
    }
    const encoder = keep(new other.VideoEncoder({ output: keep, error: report }))
    encoder.addEventListener('dequeue', () => encoder.state, { signal: new AbortController().signal })
    encoder.configure({ codec: 'vp8', ...size })
    encoder.encode(frame)
  }
}

/** Small outputs for a JS thread that does not take them, more than Node.js drains at the end */
function outputs() {
  const decoder = keep(new lib.AudioDecoder({ output: keep, error: report }))
  decoder.configure({ codec: 'pcm-s16', sampleRate: 48_000, numberOfChannels: 1 })
  for (let i = 0; i < 5000; i++) {
    decoder.decode(new lib.EncodedAudioChunk({ type: 'key', timestamp: i * 200, data: new Uint8Array(20) }))
  }
}

async function everything() {
  const chunks = await encoded()
  const file = muxed(chunks, { fastStart: true }).finalize()
  muxed(chunks, { fragmented: true, streaming: { bufferCapacity: 1 << 20 } })
  await demuxed(file)
  await images()
  twice()
}

async function main() {
  const mode = process.argv[2]
  if (mode === 'main') await everything()
  if (mode === 'load') await terminatedLoads()
  for (let i = 0; !['main', 'load'].includes(mode) && i < 2; i++) {
    const worker = new Worker(__filename, { workerData: { mode } })
    await new Promise((resolve, reject) => worker.once('message', resolve).once('error', reject))
    // One that is not terminated has nothing left to do
    const ended = new Promise((resolve) => worker.once('exit', resolve))
    if (mode !== 'worker') void worker.terminate()
    await ended
  }
  console.log('ok')
}

const addon = () => Object.keys(require.cache).find((name) => name.endsWith('.node'))

/** Workers that are terminated at different moments while they load the package */
async function terminatedLoads() {
  const time = performance.now()
  process.dlopen({ exports: {} }, addon())
  const duration = performance.now() - time
  const count = 50
  for (let i = 0; i < count; i++) {
    const started = new Int32Array(new SharedArrayBuffer(4))
    const worker = new Worker(__filename, { workerData: { mode: 'load', addon: addon(), started } })
    const ended = new Promise((resolve, reject) => worker.once('exit', resolve).once('error', reject))
    while (!Atomics.load(started, 0)) await new Promise(setImmediate)
    const end = performance.now() + (duration * 1.5 * i) / count
    while (performance.now() < end);
    void worker.terminate()
    await ended
  }
}

function load() {
  // V8 collects garbage while the env ends, if there is enough of it
  globalThis.data = Array.from({ length: 5000 }, (_, i) => Array.from({ length: 127 }, () => i))
  Atomics.store(workerData.started, 0, 1)
  // Not for ever: napi-rs can lose the termination, see `unless_env_ends()` in error.rs
  for (let i = 0; i < 20; i++) process.dlopen({ exports: {} }, workerData.addon)
}

/** Is terminated meanwhile, so nobody gets the file. */
function finalize() {
  const muxer = new lib.MkvMuxer()
  muxer.addVideoTrack({ codec: 'vp8', ...size })
  const data = new Uint8Array(32 << 20)
  muxer.addVideoChunk(new lib.EncodedVideoChunk({ type: 'key', timestamp: 0, data }))
  parentPort.postMessage('done')
  muxer.finalize()
}

if (isMainThread) void main()
else if (workerData.mode === 'finalize') finalize()
else if (workerData.mode === 'load') load()
else {
  void everything().then(() => {
    if (workerData.mode !== 'terminate') return parentPort.postMessage('done')
    outputs()
    setImmediate(() => {
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 500)
      const [encoder] = kept.filter((object) => object instanceof lib.VideoEncoder)
      const event = new Event('dequeue')
      // An exception that nobody gets to see
      encoder.addEventListener('failure', () => keep(undefined).x)
      encoder.dispatchEvent('failure')
      parentPort.postMessage('done')
      while (true) encoder.dispatchEvent(event)
    })
  })
}
