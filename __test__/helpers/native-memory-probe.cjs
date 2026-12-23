/**
 * Child process of native-memory.spec.ts: `node native-memory-probe.cjs <scenario> ...`
 *
 * Prints what the scenario measured as JSON.
 */
const { PerformanceObserver, constants } = require('node:perf_hooks')
const { Worker, isMainThread } = require('node:worker_threads')

const {
  AudioData,
  EncodedAudioChunk,
  EncodedVideoChunk,
  ImageDecoder,
  MkvDemuxer,
  MkvMuxer,
  VideoFrame,
} = require('../../index.js')

const MB = 2 ** 20
/** Node.js runs the finalizers of native objects in a task of their own. */
const turn = () => new Promise((resolve) => setImmediate(resolve))

function videoFrame(width, height, timestamp = 0) {
  videoFrame.data ??= {}
  const data = (videoFrame.data[`${width}x${height}`] ??= new Uint8Array(width * height * 1.5))
  return new VideoFrame(data, { format: 'I420', codedWidth: width, codedHeight: height, timestamp })
}

const megabyte = new Uint8Array(MB)
const seconds = new Float32Array(2 * 48_000 * 10)

/** Objects of about these many MB that nobody closes */
const objects = {
  EncodedVideoChunk: [1, (timestamp) => new EncodedVideoChunk({ type: 'key', timestamp, data: megabyte })],
  EncodedAudioChunk: [1, (timestamp) => new EncodedAudioChunk({ type: 'key', timestamp, data: megabyte })],
  VideoFrame: [3, (timestamp) => videoFrame(1920, 1080, timestamp)],
  AudioData: [
    3.66,
    (timestamp) =>
      new AudioData({
        data: seconds,
        format: 'f32',
        sampleRate: 48_000,
        numberOfChannels: 2,
        numberOfFrames: seconds.length / 2,
        timestamp,
      }),
  ],
}

/** A file with 20 chunks of 1 MB */
function matroska() {
  const muxer = new MkvMuxer()
  muxer.addVideoTrack({ codec: 'vp8', width: 64, height: 64 })
  for (let i = 0; i < 20; i++) {
    muxer.addVideoChunk(new EncodedVideoChunk({ type: 'key', timestamp: i * 1000, data: megabyte }))
  }
  const file = muxer.finalize()
  muxer.close()
  return file
}

/** A black BMP file with 24 bits per pixel */
function bitmap(width, height) {
  const file = Buffer.alloc(54 + width * height * 3)
  file.write('BM')
  file.writeUInt32LE(file.length, 2)
  file.writeUInt32LE(54, 10)
  file.writeUInt32LE(40, 14)
  file.writeInt32LE(width, 18)
  file.writeInt32LE(height, 22)
  file.writeUInt16LE(1, 26)
  file.writeUInt16LE(24, 28)
  return file
}

const scenarios = {
  /** The most MB that were in use when `total` MB were made and dropped. */
  async dropped(name, total) {
    const [size, make] = objects[name]
    let used = 0
    let peak = 0
    const registry = new FinalizationRegistry(() => (used -= size))
    for (let i = 0; i * size < total; i++) {
      registry.register(make(i))
      used += size
      peak = Math.max(peak, used)
      if (i % 10 === 0) await turn()
    }
    return { peak }
  },

  /** The same for demuxers with files of 20 MB. */
  async loaded(total) {
    const file = matroska()
    let used = 0
    let peak = 0
    const registry = new FinalizationRegistry(() => (used -= 20))
    for (let i = 0; i < total; i += 20) {
      const demuxer = new MkvDemuxer({ videoOutput: () => demuxer.state, error: fail })
      registry.register(demuxer)
      peak = Math.max(peak, (used += 20))
      await demuxer.loadBuffer(file)
      await demuxer.demuxAsync(1)
      await turn()
    }
    return { peak }
  },

  /** The same for image decoders, each with a file of 6 MB whose frame takes 8 MB. */
  async images(total) {
    const file = bitmap(2048, 1024)
    let used = 0
    let peak = 0
    const registry = new FinalizationRegistry(() => (used -= 14))
    for (let i = 0; i < total; i += 14) {
      const decoder = new ImageDecoder({ type: 'image/bmp', data: file })
      registry.register(decoder)
      peak = Math.max(peak, (used += 14))
      const { image } = await decoder.decode()
      image.close()
      await turn()
    }
    return { peak }
  },

  /** The same for the chunks that a demuxer gives, by way of its callback or of the async iterator. */
  async demuxed(way, total) {
    const file = matroska()
    let used = 0
    let peak = 0
    const registry = new FinalizationRegistry(() => used--)
    const got = (chunk) => {
      registry.register(chunk)
      peak = Math.max(peak, ++used)
    }
    const demuxer = new MkvDemuxer({ videoOutput: got, error: fail })
    await demuxer.loadBuffer(file)
    for (let i = 0; i < total; i += 20) {
      if (way === 'callback') await demuxer.demuxAsync()
      else for await (const { videoChunk } of demuxer) got(videoChunk)
      demuxer.seek(0)
      await turn()
    }
    demuxer.close()
    return { peak }
  },

  /** How many full collections a program causes that has 8 pictures in 4K open and closes them all */
  async batches() {
    const kinds = []
    const observer = new PerformanceObserver((list) =>
      kinds.push(...list.getEntries().map((entry) => entry.detail.kind)),
    )
    observer.observe({ entryTypes: ['gc'] })
    const batches = 12
    for (let batch = 0; batch < batches; batch++) {
      const frames = Array.from({ length: 8 }, (_, i) => videoFrame(3840, 2160, i))
      for (const frame of frames) frame.close()
      await turn()
    }
    await turn()
    return { batches, major: kinds.filter((kind) => kind === constants.NODE_PERFORMANCE_GC_MAJOR).length }
  },

  /** Envs that end with objects of every kind: in use, closed and collected */
  async envs() {
    const codes = []
    for (let i = 0; i < 4; i++) {
      const worker = new Worker(__filename, { argv: ['', String(i % 2)] })
      const exited = new Promise((resolve) => worker.once('exit', resolve))
      if (i % 2) worker.once('message', () => worker.terminate())
      codes.push(await exited)
    }
    return { codes }
  },
}

function fail(error) {
  console.error(error)
  process.exit(1)
}

async function runWorker(keepRunning) {
  const { parentPort } = require('node:worker_threads')
  globalThis.kept = []
  for (const [, make] of Object.values(objects)) {
    for (let i = 0; i < 90; i++) {
      const object = make(i)
      if (i % 3 === 0) kept.push(object, object.clone?.())
      if (i % 3 === 1) object.close?.()
      if (i % 30 === 0) await turn()
    }
  }
  parentPort.postMessage('ready')
  if (keepRunning) setInterval(() => {}, 1000)
}

if (isMainThread) {
  const [, , scenario, ...args] = process.argv
  scenarios[scenario](...args)
    .then((result) => console.log(JSON.stringify(result)))
    .catch(fail)
} else {
  void runWorker(process.argv.at(-1) === '1')
}
