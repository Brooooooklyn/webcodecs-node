/**
 * Child process of codec-stress.spec.ts: `node --expose-gc codec-stress-probe.cjs <seed> <steps> <threads>`
 *
 * Makes random calls on codecs of all four classes, also from their callbacks and dequeue events,
 * on the main thread and in Worker threads at once, and checks the rules that hold for every order
 * of calls. The calls depend only on the seed; how far the codec workers are meanwhile does not.
 * Prints the rules that were broken and how often the interesting things happened.
 */
const { Worker, isMainThread, parentPort, workerData } = require('node:worker_threads')

const {
  AudioData,
  AudioDecoder,
  AudioEncoder,
  EncodedAudioChunk,
  EncodedVideoChunk,
  VideoDecoder,
  VideoEncoder,
  VideoFrame,
} = require('../../index.js')

/** mulberry32 */
function randomNumbers(seed) {
  let a = seed
  return () => {
    a = (a + 0x6d2b79f5) | 0
    let t = Math.imul(a ^ (a >>> 15), 1 | a)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32
  }
}

const width = 32
const height = 32
const audio = { sampleRate: 48_000, numberOfChannels: 1 }
/** Timestamps of a new reset() generation of a codec start here. */
const GENERATION = 1e9
const USABLE = ['unconfigured', 'configured']

function videoFrame(timestamp) {
  const data = new Uint8Array(width * height * 1.5).fill(timestamp % 251)
  return new VideoFrame(data, { format: 'I420', codedWidth: width, codedHeight: height, timestamp })
}

function audioData(timestamp) {
  const data = new Float32Array(960).fill((timestamp % 7) / 10)
  return new AudioData({ ...audio, format: 'f32', numberOfFrames: 960, timestamp, data })
}

async function encodeOne(encoder, config, input) {
  const chunks = []
  const codec = new encoder({ output: (chunk) => chunks.push(chunk), error: (error) => console.error(error) })
  codec.configure(config)
  for (let i = 0; i < 3; i++) codec.encode(input(i * 20_000))
  await codec.flush()
  codec.close()
  const data = new Uint8Array(chunks[0].byteLength)
  chunks[0].copyTo(data)
  return data
}

async function run(seed, steps) {
  const random = randomNumbers(seed)
  const below = (n) => Math.floor(random() * n)
  const pick = (list) => list[below(list.length)]
  const broken = []
  const counts = { outputs: 0, errors: 0, dequeues: 0, flushed: 0, aborted: 0, failed: 0 }
  let pendingFlushes = 0

  const videoData = await encodeOne(VideoEncoder, { codec: 'vp8', width, height }, videoFrame)
  const opusData = await encodeOne(AudioEncoder, { codec: 'opus', ...audio }, audioData)
  /** One in 100 is no valid data. */
  const encoded = (data) => (random() < 0.01 ? new Uint8Array(below(20)).fill(0xff) : data)

  const classes = {
    VideoEncoder: {
      make: (init) => new VideoEncoder(init),
      supported: () => ({
        codec: pick(['vp8', 'vp09.00.10.08', 'avc1.42001f']),
        width,
        height,
        hardwareAcceleration: 'prefer-software',
        latencyMode: pick(['quality', 'realtime']),
      }),
      unsupported: () => ({ codec: 'bogus', width, height }),
      queue(codec, timestamp) {
        const frame = videoFrame(timestamp)
        codec.encode(frame, { keyFrame: random() < 0.2 })
        frame.close()
      },
    },
    VideoDecoder: {
      make: (init) => new VideoDecoder(init),
      supported: () => ({ codec: 'vp8', optimizeForLatency: random() < 0.5 }),
      unsupported: () => ({ codec: 'bogus' }),
      queue: (codec, timestamp) =>
        codec.decode(new EncodedVideoChunk({ type: 'key', timestamp, data: encoded(videoData) })),
    },
    AudioEncoder: {
      make: (init) => new AudioEncoder(init),
      supported: () => ({ codec: pick(['opus', 'mp4a.40.2', 'flac']), ...audio }),
      unsupported: () => ({ codec: 'bogus', ...audio }),
      queue(codec, timestamp) {
        const data = audioData(timestamp)
        codec.encode(data)
        data.close()
      },
    },
    AudioDecoder: {
      make: (init) => new AudioDecoder(init),
      supported: () => ({ codec: 'opus', ...audio }),
      unsupported: () => ({ codec: 'flac', ...audio }),
      queue: (codec, timestamp) =>
        codec.decode(new EncodedAudioChunk({ type: 'key', timestamp, data: encoded(opusData) })),
    },
  }

  class Subject {
    name = pick(Object.keys(classes))
    kind = classes[this.name]
    generation = 1
    queued = 0
    /** 'close' or 'error' once closed */
    ended = undefined
    inCallback = false

    constructor() {
      this.codec = this.kind.make({
        output: (output) => {
          counts.outputs++
          this.check(this.ended === undefined, `output after ${this.ended}`)
          // Audio codecs count the time themselves.
          if (this.name.startsWith('Video')) {
            const generation = Math.floor(output.timestamp / GENERATION)
            this.check(generation === this.generation, `output of generation ${generation} in ${this.generation}`)
          }
          output.close?.()
          this.reenter()
        },
        error: (error) => {
          counts.errors++
          this.check(this.ended === undefined, `error after ${this.ended}`)
          this.check(error instanceof DOMException, `error ${String(error)}`)
          this.check(this.codec.state === 'closed', `state ${this.codec.state} in the error callback`)
          this.check(this.queueSize === 0, `queue size ${this.queueSize} in the error callback`)
          this.ended = 'error'
          this.reenter()
        },
      })
      if (random() < 0.6) this.codec.ondequeue = this.onDequeue
      if (random() < 0.3) this.codec.addEventListener('dequeue', this.onDequeue, { once: random() < 0.5 })
    }

    get queueSize() {
      return this.codec.encodeQueueSize ?? this.codec.decodeQueueSize
    }

    check(holds, what) {
      if (!holds) broken.push(`${this.name}: ${what}`)
    }

    onDequeue = (event) => {
      counts.dequeues++
      this.check(event.target === this.codec, 'the target of a dequeue event is not the codec')
      const size = this.queueSize
      if (random() < 0.05) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1)
      this.check(this.queueSize === size, 'the queue size changed during a dequeue event')
      this.reenter()
    }

    reenter() {
      if (this.inCallback || random() >= 0.12) return
      this.inCallback = true
      this.step()
      this.inCallback = false
    }

    /** Calls a method that is allowed in some states. Returns whether it did not throw. */
    call(states, run) {
      const { state } = this.codec
      try {
        run()
      } catch (error) {
        const expected = states.includes(state) ? 'DataError' : 'InvalidStateError'
        const isExpected = error instanceof DOMException && error.name === expected
        this.check(isExpected, `${String(error)} in state ${state}`)
        return false
      }
      this.check(states.includes(state), `no InvalidStateError in state ${state}`)
      return true
    }

    step() {
      const { codec, kind } = this
      const action = random()
      if (action < 0.14) this.call(USABLE, () => codec.configure(kind.supported()))
      else if (action < 0.16) this.call(USABLE, () => codec.configure(kind.unsupported()))
      else if (action < 0.76) {
        for (let i = below(5); i >= 0; i--) {
          this.queued++
          this.call(['configured'], () => kind.queue(codec, this.generation * GENERATION + this.queued * 1000))
        }
      } else if (action < 0.9) this.flush()
      else if (action < 0.97) {
        if (!this.call(USABLE, () => codec.reset())) return
        this.generation++
        this.check(codec.state === 'unconfigured' && this.queueSize === 0, 'state or queue size after reset()')
      } else {
        if (!this.call(USABLE, () => codec.close())) return
        this.ended = 'close'
        this.check(codec.state === 'closed' && this.queueSize === 0, 'state or queue size after close()')
      }
    }

    flush() {
      const { codec, generation, queued } = this
      const { state } = codec
      const isCurrent = () => generation === this.generation && this.ended !== 'close'
      pendingFlushes++
      codec.flush().then(
        () => {
          pendingFlushes--
          counts.flushed++
          this.check(state === 'configured' && isCurrent(), 'flush() resolved for a codec that was not configured')
          this.check(queued !== this.queued || this.queueSize === 0, `queue size ${this.queueSize} after flush()`)
        },
        (error) => {
          pendingFlushes--
          this.check(error instanceof DOMException, `flush() rejected with ${error}`)
          if (error.name === 'InvalidStateError') this.check(state !== 'configured', `${error} for a configured codec`)
          else if (error.name === 'AbortError') {
            counts.aborted++
            this.check(!isCurrent(), 'AbortError without reset() or close()')
          } else {
            counts.failed++
            this.check(!isCurrent() || this.ended === 'error', `flush() rejected with ${error} before the error callback`)
          }
        },
      )
    }
  }

  // Codecs do not keep the thread alive
  const keepAlive = setInterval(() => {}, 1000)
  const subjects = Array.from({ length: 6 }, () => new Subject())
  for (let i = 0; i < steps && broken.length === 0; i++) {
    const index = below(subjects.length)
    // Closed codecs get a few more calls. Others are dropped at times, also with work queued.
    if (random() < (subjects[index].ended ? 0.3 : 0.004)) subjects[index] = new Subject()
    subjects[index].step()
    const next = random()
    if (next < 0.3) await Promise.resolve()
    else if (next < 0.6) await new Promise((resolve) => setImmediate(resolve))
    if (random() < 0.003) global.gc?.()
  }
  // No limit but that of the test: a flush that never settles is a bug.
  while (pendingFlushes > 0) await new Promise((resolve) => setTimeout(resolve, 5))
  clearInterval(keepAlive)
  return { seed, broken, counts }
}

function runInWorker(seed, steps) {
  return new Promise((resolve, reject) => {
    const worker = new Worker(__filename, { workerData: { seed, steps } })
    worker.once('error', reject)
    worker.once('message', (result) => {
      // With whatever its codecs still do
      worker.terminate().then(() => resolve(result), reject)
    })
  })
}

async function main() {
  const [seed, steps, threads] = process.argv.slice(2).map(Number)
  const runs = Array.from({ length: threads }, (_, i) => runInWorker(seed + i + 1, steps))
  console.log(JSON.stringify(await Promise.all([run(seed, steps), ...runs])))
}

if (isMainThread) void main()
else void run(workerData.seed, workerData.steps).then((result) => parentPort.postMessage(result))
