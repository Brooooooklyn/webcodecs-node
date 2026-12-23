/**
 * Child process of codec-gc.spec.ts: `node --expose-gc codec-gc-probe.cjs <class> [<count> [<scenario>]]`
 *
 * For each scenario, makes `count` codecs whose callbacks refer to the codec and to 64 KB of their
 * own, and prints how many of the codecs and of the captured buffers survive.
 */
const {
  VideoEncoder,
  VideoDecoder,
  AudioEncoder,
  AudioDecoder,
  VideoFrame,
  AudioData,
} = require('../../index.js')

const [, , name, count = 20, onlyScenario] = process.argv

const videoConfig = { codec: 'vp8', width: 16, height: 16, hardwareAcceleration: 'prefer-software' }
const audioConfig = { codec: 'pcm-s16', sampleRate: 48_000, numberOfChannels: 1 }

const videoFrame = (timestamp) =>
  new VideoFrame(new Uint8Array(16 * 16 * 1.5), { format: 'I420', codedWidth: 16, codedHeight: 16, timestamp })
const audioData = (timestamp) =>
  new AudioData({
    format: 's16',
    sampleRate: 48_000,
    numberOfChannels: 1,
    numberOfFrames: 960,
    timestamp,
    data: new Int16Array(960),
  })

/** The key frame or the audio chunk that the decoders decode */
async function encodedChunk() {
  let encoded
  const callbacks = { output: (chunk) => (encoded ??= chunk), error: fail }
  if (name === 'AudioDecoder') {
    const encoder = new AudioEncoder(callbacks)
    encoder.configure({ codec: 'opus', sampleRate: 48_000, numberOfChannels: 1 })
    for (let i = 0; i < 2; i++) {
      const data = audioData(i * 20_000)
      encoder.encode(data)
      data.close()
    }
    await encoder.flush()
    encoder.close()
  } else {
    const encoder = new VideoEncoder(callbacks)
    encoder.configure(videoConfig)
    const frame = videoFrame(0)
    encoder.encode(frame, { keyFrame: true })
    frame.close()
    await encoder.flush()
    encoder.close()
  }
  return encoded
}

const classes = {
  VideoEncoder: {
    make: (callbacks) => new VideoEncoder(callbacks),
    good: videoConfig,
    bad: { ...videoConfig, codec: 'bogus' },
    queue(codec) {
      const frame = videoFrame(0)
      codec.encode(frame)
      frame.close()
    },
  },
  VideoDecoder: {
    make: (callbacks) => new VideoDecoder(callbacks),
    good: { codec: 'vp8', optimizeForLatency: true },
    bad: { codec: 'bogus' },
    queue: (codec, chunk) => codec.decode(chunk),
  },
  AudioEncoder: {
    make: (callbacks) => new AudioEncoder(callbacks),
    good: { ...audioConfig, codec: 'opus' },
    bad: { ...audioConfig, codec: 'bogus' },
    queue(codec) {
      const data = audioData(0)
      codec.encode(data)
      data.close()
    },
  },
  AudioDecoder: {
    make: (callbacks) => new AudioDecoder(callbacks),
    good: { ...audioConfig, codec: 'opus' },
    bad: { ...audioConfig, codec: 'bogus' },
    queue: (codec, chunk) => codec.decode(chunk),
  },
}

/** Each resolves when its work is over. `done` resolves with the first callback. */
const scenarios = {
  'unconfigured': () => {},
  'close()': async (codec, { good, queue }, chunk) => {
    codec.configure(good)
    queue(codec, chunk)
    await codec.flush()
    codec.close()
  },
  'reset() and close()': async (codec, { good, queue }, chunk) => {
    codec.configure(good)
    queue(codec, chunk)
    await codec.flush()
    codec.reset()
    codec.configure(good)
    queue(codec, chunk)
    codec.reset()
    codec.close()
  },
  'error': async (codec, { bad }, chunk, done) => {
    codec.configure(bad)
    await done
  },
  'dropped after flush()': async (codec, { good, queue }, chunk) => {
    codec.configure(good)
    queue(codec, chunk)
    await codec.flush()
  },
  // Nothing refers to the codec while it works, and the output still arrives.
  'dropped with work queued': (codec, { good, queue }, chunk, done) => {
    codec.configure(good)
    queue(codec, chunk)
    if (name.startsWith('Audio')) queue(codec, chunk)
    return done
  },
  'dropped with listeners': async (codec, { good, queue }, chunk) => {
    codec.ondequeue = () => codec.state
    codec.addEventListener('dequeue', () => codec.state)
    codec.addEventListener('dequeue', () => codec.state, { once: true })
    codec.configure(good)
    queue(codec, chunk)
    await codec.flush()
  },
  'closed with listeners': async (codec, { good, queue }, chunk) => {
    codec.ondequeue = () => codec.state
    codec.addEventListener('dequeue', () => codec.state)
    codec.configure(good)
    queue(codec, chunk)
    await codec.flush()
    codec.close()
  },
}

function fail(error) {
  console.error(error)
  process.exit(1)
}

/** Runs the scenario on one codec. Resolves with weak refs to it and to what it captures. */
function run(scenario, chunk, kept) {
  const { promise: done, resolve } = Promise.withResolvers()
  const captured = new ArrayBuffer(64 * 1024)
  const codec = classes[name].make({
    output: () => resolve([codec, captured].length),
    error: (error) => (scenario === 'error' ? resolve([codec, captured].length) : fail(error)),
  })
  kept?.push(codec)
  const refs = { codec: new WeakRef(codec), captured: new WeakRef(captured) }
  return Promise.resolve(scenarios[scenario](codec, classes[name], chunk, done)).then(() => refs)
}

const alive = (refs) => refs.filter((ref) => ref.deref() !== undefined).length

/** Collects garbage until `refs` are gone, or gives up. Returns how many are left. */
async function collect(refs) {
  for (let round = 0; round < 40 && alive(refs) > 0; round++) {
    await new Promise((resolve) => setTimeout(resolve, 5))
    global.gc()
  }
  return alive(refs)
}

async function check(scenario, chunk) {
  const refs = []
  const before = process.memoryUsage().arrayBuffers
  while (refs.length < count) {
    const batch = Array.from({ length: Math.min(50, count - refs.length) }, () => run(scenario, chunk))
    refs.push(...(await Promise.all(batch)))
  }
  const codecs = await collect(refs.map((refs) => refs.codec))
  const captured = await collect(refs.map((refs) => refs.captured))
  // The memory of an ArrayBuffer goes after the object
  global.gc()
  const { arrayBuffers, rss } = process.memoryUsage()

  // A codec that is over must not keep what its callbacks captured, also while it is referenced.
  const kept = []
  const { captured: capturedByKept } = await run(scenario, chunk, kept)
  const closed = kept[0].state === 'closed'
  const closedKeeps = closed ? await collect([capturedByKept]) : 0
  return { codecs, captured, grownMB: Math.round((arrayBuffers - before) / 2 ** 20), rssMB: rss >> 20, closed, closedKeeps }
}

async function main() {
  // Codecs do not keep the process alive
  setInterval(() => {}, 1000)
  const chunk = name.endsWith('Decoder') ? await encodedChunk() : undefined
  const results = {}
  for (const scenario of onlyScenario ? [onlyScenario] : Object.keys(scenarios)) {
    results[scenario] = await check(scenario, chunk)
  }
  console.log(JSON.stringify(results))
}

main().then(() => process.exit(0), fail)
