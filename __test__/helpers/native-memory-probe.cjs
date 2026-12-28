/**
 * Child process of native-memory.spec.ts: `node native-memory-probe.cjs <scenario> ...`
 *
 * Prints what the scenario measured as JSON.
 */
const { execFileSync } = require('node:child_process')
const { readFileSync } = require('node:fs')
const { PerformanceObserver, constants } = require('node:perf_hooks')
const { setFlagsFromString } = require('node:v8')
const { runInNewContext } = require('node:vm')
const { Worker, isMainThread } = require('node:worker_threads')

const {
  AudioData,
  EncodedAudioChunk,
  EncodedVideoChunk,
  ImageDecoder,
  MkvDemuxer,
  MkvMuxer,
  Mp4Demuxer,
  VideoDecoder,
  VideoEncoder,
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

/** A muxer with as many chunks of 1 MB. Without a chunk for the audio track, they wait for the header. */
function filled(count, { streaming, waiting } = {}) {
  filled.chunks ??= []
  const muxer = new MkvMuxer(streaming ? { streaming: {} } : {})
  muxer.addVideoTrack({ codec: 'vp8', width: 64, height: 64 })
  if (waiting) muxer.addAudioTrack({ codec: 'vorbis', sampleRate: 48_000, numberOfChannels: 2 })
  for (let i = 0; i < count; i++) {
    const init = { type: 'key', timestamp: i * 1000, data: megabyte }
    muxer.addVideoChunk((filled.chunks[i] ??= new EncodedVideoChunk(init)))
  }
  return muxer
}

/** Allows this process so many bytes of address space more than it has. Linux only */
function allowMore(bytes) {
  const [, size] = /VmSize:\s+(\d+) kB/.exec(readFileSync('/proc/self/status', 'utf8'))
  const limit = bytes === Infinity ? 'unlimited' : size * 1024 + bytes
  execFileSync('prlimit', ['--pid', String(process.pid), `--as=${limit}:`])
}

/** The name of the error that `work` throws or rejects with */
async function errorOf(work) {
  try {
    await work()
    return 'none'
  } catch (error) {
    return error.name
  }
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

/** Counts the full collections from now on. */
function fullCollections() {
  const kinds = []
  const observer = new PerformanceObserver((list) => kinds.push(...list.getEntries().map((entry) => entry.detail.kind)))
  observer.observe({ entryTypes: ['gc'] })
  return () => kinds.filter((kind) => kind === constants.NODE_PERFORMANCE_GC_MAJOR).length
}

/** A codec for pictures in 4K, for which the encoder keeps about 240 MB and the decoder 100 MB */
function codec(Codec, error = fail) {
  const codec = new Codec({ output: () => codec.state, error })
  const string = Codec === VideoEncoder ? 'avc1.640033' : 'vp8'
  codec.configure({ codec: string, width: 3840, height: 2160, codedWidth: 3840, codedHeight: 2160 })
  return codec
}

/** Ways to end the work of a codec */
const ends = {
  async close(codec) {
    codec.close()
  },
  async reset(codec) {
    codec.reset()
  },
  async unsupported(codec, failed) {
    codec.configure({ codec: 'vp8', codedWidth: 100_000, codedHeight: 100_000 })
    await failed
  },
  async error(codec, failed) {
    // A key picture that says that it is longer, and an empty one
    const key = new Uint8Array([0xf0, 0xff, 0xff, 0x9d, 0x01, 0x2a, 0x40, 0, 0x40, 0, 0, 0])
    codec.decode(new EncodedVideoChunk({ type: 'key', timestamp: 0, data: key }))
    codec.decode(new EncodedVideoChunk({ type: 'delta', timestamp: 1, data: new Uint8Array() }))
    await failed
  },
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

  /** The same for muxers with 40 MB, which all get the same chunks. */
  async muxers(way, total) {
    let used = 0
    let peak = 0
    const registry = new FinalizationRegistry(() => (used -= 40))
    for (let i = 0; i < total; i += 40) {
      registry.register(filled(40, { [way]: true }))
      peak = Math.max(peak, (used += 40))
      await turn()
    }
    return { peak }
  },

  /** The MB that a streaming muxer still has once 200 MB that waited in it were read */
  async stalled() {
    // The chunks that were read are garbage, which does not count
    setFlagsFromString('--expose-gc')
    const gc = runInNewContext('gc')
    const collect = async () => {
      // V8 gives the memory of buffers back in the background, until the next collection at the latest
      for (let i = 0; i < 2; i++) {
        gc()
        await turn()
      }
    }
    filled(200).close()
    await collect()
    const before = process.memoryUsage.rss()
    const muxer = filled(200, { streaming: true })
    muxer.flush()
    let read = 0
    // Not the data, which V8 would count
    for (let chunk; (chunk = muxer.read());) read += chunk.length
    globalThis.kept = muxer
    await collect()
    return { read, left: Math.round((process.memoryUsage.rss() - before) / MB) }
  },

  /** What happens when there is no memory for a copy of 200 MB. It must not end the process. */
  async exhausted() {
    const data = new Uint8Array(200 * MB)
    const shared = new Uint8Array(new SharedArrayBuffer(200 * MB))
    const chunk = new EncodedVideoChunk({ type: 'key', timestamp: 0, data })
    const muxer = filled(200)
    const demuxer = new Mp4Demuxer({ error: fail })
    allowMore(100 * MB)
    const errors = {
      js: await errorOf(() => new Uint8Array(200 * MB)),
      chunk: await errorOf(() => new EncodedVideoChunk({ type: 'key', timestamp: 0, data })),
      'chunk of shared memory': await errorOf(() => new EncodedVideoChunk({ type: 'key', timestamp: 0, data: shared })),
      'copyTo() to shared memory': await errorOf(() => chunk.copyTo(shared)),
      loadBuffer: await errorOf(() => demuxer.loadBuffer(data)),
      isConfigSupported: await errorOf(() => VideoDecoder.isConfigSupported({ codec: 'vp8', description: data })),
      image: await errorOf(() => new ImageDecoder({ type: 'image/png', data })),
      finalize: await errorOf(() => muxer.finalize()),
    }
    allowMore(Infinity)
    // The file is still there
    return { errors, state: muxer.state, length: muxer.finalize().length }
  },

  /** Makes files of 100 MB, for which there is only room when V8 collects those before. */
  async files(count) {
    filled(100).finalize()
    allowMore(300 * MB)
    for (let i = 0; i < count; i++) {
      const muxer = filled(100)
      muxer.finalize()
      muxer.close()
    }
    return { count }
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
    const major = fullCollections()
    const batches = 12
    for (let batch = 0; batch < batches; batch++) {
      const frames = Array.from({ length: 8 }, (_, i) => videoFrame(3840, 2160, i))
      for (const frame of frames) frame.close()
      await turn()
    }
    await turn()
    return { batches, major: major() }
  },

  /** The most codecs that were left when `total` were made, used and dropped */
  async codecs(name, total) {
    let left = 0
    let peak = 0
    const registry = new FinalizationRegistry(() => left--)
    for (let i = 0; i < total; i++) {
      const dropped = codec({ VideoDecoder, VideoEncoder }[name])
      registry.register(dropped)
      peak = Math.max(peak, ++left)
      await dropped.flush()
      await turn()
    }
    return { peak }
  },

  /** How many full collections codecs cause whose work has ended, but that are still referenced */
  async ended(way, total) {
    const major = fullCollections()
    const kept = []
    for (let i = 0; i < total; i++) {
      const failed = Promise.withResolvers()
      const ended = codec(VideoDecoder, failed.resolve)
      await ends[way](ended, failed.promise)
      kept.push(ended)
      await turn()
    }
    await turn()
    return { major: major(), states: [...new Set(kept.map((codec) => codec.state))] }
  },

  /** How many full collections a program causes that has many codecs open and opens and closes others */
  async turnover(total) {
    globalThis.kept = Array.from({ length: 8 }, () => codec(VideoEncoder))
    for (let i = 0; i < 10; i++) await turn()
    const major = fullCollections()
    for (let i = 0; i < total; i++) {
      codec(VideoEncoder).close()
      await turn()
    }
    await turn()
    return { major: major() }
  },

  /** The MB of the process after 4 encoders with short queues of pictures in 1080p are done */
  async pictures(format) {
    const [width, height, count] = [1920, 1080, 60]
    const data = new Uint8Array(width * height * (format === 'RGBA' ? 4 : 1.5))
    const encode = async () => {
      const encoder = new VideoEncoder({ output: () => {}, error: fail })
      encoder.configure({ codec: 'avc1.420028', width, height, latencyMode: 'realtime' })
      for (let i = 0; i < count; i++) {
        const frame = new VideoFrame(data, { format, codedWidth: width, codedHeight: height, timestamp: i * 33_333 })
        encoder.encode(frame)
        frame.close()
        while (encoder.encodeQueueSize > 4) {
          await new Promise((resolve) => encoder.addEventListener('dequeue', resolve, { once: true }))
        }
      }
      await encoder.flush()
      encoder.close()
    }
    await Promise.all(Array.from({ length: 4 }, encode))
    return { left: Math.round(process.memoryUsage.rss() / MB) }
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
  globalThis.kept = [codec(VideoEncoder), codec(VideoDecoder)]
  codec(VideoEncoder)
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
