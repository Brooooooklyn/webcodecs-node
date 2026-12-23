/**
 * Child process of codec-lifetime.spec.ts: `node codec-lifetime-probe.cjs <class> <scenario> [worker]`
 *
 * Runs the scenario, with nothing else that keeps the event loop alive, and prints what JS got of
 * the codec by the time the thread exits. With `worker` it runs in a worker thread.
 */
const { writeSync } = require('node:fs')
const { Worker, isMainThread } = require('node:worker_threads')
const {
  VideoEncoder,
  VideoDecoder,
  AudioEncoder,
  AudioDecoder,
  VideoFrame,
  AudioData,
  EncodedAudioChunk,
  EncodedVideoChunk,
} = require('../../index.js')

const [, , name, scenario, where] = process.argv
const INPUTS = 5

const callbacks = {
  output(output) {
    output.close?.()
    log.push('output')
  },
  error: (error) => log.push(error.name),
}
const log = []

const videoConfig = { codec: 'vp8', width: 16, height: 16, latencyMode: 'realtime' }
const audioConfig = { codec: 'opus', sampleRate: 48_000, numberOfChannels: 1 }

const videoFrame = (timestamp) =>
  new VideoFrame(new Uint8Array(16 * 16 * 1.5), { format: 'I420', codedWidth: 16, codedHeight: 16, timestamp })

/** A VP8 key frame. Gone with its encoder before the scenario starts. */
async function keyFrame() {
  let data
  const encoder = new VideoEncoder({
    output(chunk) {
      data = new Uint8Array(chunk.byteLength)
      chunk.copyTo(data)
    },
    error: callbacks.error,
  })
  encoder.configure(videoConfig)
  encoder.encode(videoFrame(0))
  await encoder.flush()
  encoder.close()
  return data
}

const classes = {
  VideoEncoder: {
    make: () => new VideoEncoder(callbacks),
    config: videoConfig,
    queue: (codec, timestamp) => codec.encode(videoFrame(timestamp)),
  },
  VideoDecoder: {
    make: () => new VideoDecoder(callbacks),
    config: { codec: 'vp8', optimizeForLatency: true },
    queue: (codec, timestamp, data) => codec.decode(new EncodedVideoChunk({ type: 'key', timestamp, data })),
  },
  AudioEncoder: {
    make: () => new AudioEncoder(callbacks),
    config: audioConfig,
    queue: (codec, timestamp) =>
      codec.encode(
        new AudioData({
          format: 's16',
          sampleRate: 48_000,
          numberOfChannels: 1,
          numberOfFrames: 960,
          timestamp,
          data: new Int16Array(960),
        }),
      ),
  },
  AudioDecoder: {
    make: () => new AudioDecoder(callbacks),
    config: { ...audioConfig, codec: 'pcm-s16' },
    queue: (codec, timestamp) =>
      codec.decode(new EncodedAudioChunk({ type: 'key', timestamp, data: new Uint8Array(960) })),
  },
}

const { make, config, queue } = classes[name]
const size = (codec) => codec.encodeQueueSize ?? codec.decodeQueueSize

/** Queues inputs one by one, each after `dequeue` told that the one before left the queue. */
async function oneByOne(codec, data, dequeue) {
  codec.configure(config)
  for (let i = 0; i < INPUTS; i++) {
    queue(codec, i * 20_000, data)
    while (size(codec) > 0) await new Promise((resolve) => dequeue(codec, resolve))
  }
  log.push('done')
}

function working(data) {
  const codec = make()
  codec.configure(config)
  for (let i = 0; i < INPUTS; i++) queue(codec, i * 20_000, data)
  return codec
}

const scenarios = {
  // The codec has something to do.
  'unsupported config': () => make().configure({ ...config, codec: 'bogus' }),
  'dropped codec': (data) => void working(data),
  'ondequeue': (data) => oneByOne(make(), data, (codec, resolve) => (codec.ondequeue = resolve)),
  'dequeue listener': (data) =>
    oneByOne(make(), data, (codec, resolve) => codec.addEventListener('dequeue', resolve, { once: true })),
  'flush': async (data) => {
    await working(data).flush()
    log.push('done')
  },
  'many codecs': (data) => {
    for (let i = 0; i < 20; i++) working(data)
  },
  // Work that is given up
  'reset': (data) => {
    const codec = working(data)
    codec.ondequeue = () => log.push('dequeue')
    codec.reset()
    globalThis.codec = codec
  },
  'close': (data) => {
    const codec = working(data)
    codec.ondequeue = () => log.push('dequeue')
    codec.close()
    globalThis.codec = codec
  },
  'error while working': (data) => {
    const codec = working(data)
    codec.configure({ ...config, codec: 'bogus' })
    codec.flush().catch((error) => log.push(`flush: ${error.name}`))
    globalThis.codec = codec
  },
  // The codec has nothing to do, whatever JS waits for.
  'idle': async (data) => {
    const codec = working(data)
    await codec.flush()
    log.push('done')
    codec.ondequeue = () => log.push('dequeue')
    codec.addEventListener('dequeue', codec.ondequeue, { once: true })
    globalThis.codec = codec
  },
  'unconfigured': () => {
    const codec = make()
    codec.ondequeue = () => log.push('dequeue')
    codec.addEventListener('dequeue', codec.ondequeue, { once: true })
    globalThis.codec = codec
  },
}

async function main() {
  process.on('exit', () => writeSync(1, JSON.stringify(log)))
  const data = name === 'VideoDecoder' ? await keyFrame() : undefined
  await scenarios[scenario](data)
}

if (where === 'worker' && isMainThread) {
  new Worker(__filename, { argv: [name, scenario] }).on('exit', (code) => (process.exitCode = code))
} else {
  void main()
}
