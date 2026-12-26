/**
 * Child process of reentrancy.spec.ts: `node reentrancy-probe.cjs <class>`
 *
 * Runs every method of the class from inside every other one. JS can run in the middle of a method
 * wherever napi-rs or Node makes or settles a promise: async_hooks see it, and page code can patch
 * `Promise.prototype`. Prints how many of the calls ran there. The last line on stderr is the case
 * at hand, for a run that hangs.
 */
const { createHook } = require('node:async_hooks')
const { readFileSync, writeSync } = require('node:fs')
const { join } = require('node:path')
const webcodecs = require('../../index.js')

const [, , name] = process.argv
const fixture = (file) => join(__dirname, '../fixtures', file)
const ignore = () => {}
const turn = () => new Promise((resolve) => setImmediate(resolve))

/** `replace` makes the new property of the old value. Returns what undoes it. */
function patchPromise(key, replace) {
  const old = Object.getOwnPropertyDescriptor(Promise.prototype, key)
  void Object.defineProperty(Promise.prototype, key, { configurable: true, ...replace(old.value) })
  return () => void Object.defineProperty(Promise.prototype, key, old)
}

/** Each calls `run` whenever JS can run in that way. Returns what ends that. */
const ways = {
  'a promise is made': (run) => {
    const hook = createHook({ init: run }).enable()
    return () => hook.disable()
  },
  'a promise is settled': (run) => {
    const hook = createHook({ init: ignore, promiseResolve: run }).enable()
    return () => hook.disable()
  },
  'then() is called': (run) =>
    patchPromise('then', (then) => ({
      value(...args) {
        run()
        return then.apply(this, args)
      },
    })),
  'the constructor is read': (run) =>
    patchPromise('constructor', (constructor) => ({
      get() {
        run()
        return constructor
      },
    })),
}

const videoFrame = () =>
  new webcodecs.VideoFrame(new Uint8Array(384), { format: 'I420', codedWidth: 16, codedHeight: 16, timestamp: 0 })
const audio = { sampleRate: 48_000, numberOfChannels: 1 }
const audioData = () =>
  new webcodecs.AudioData({ ...audio, format: 's16', numberOfFrames: 960, timestamp: 0, data: new Int16Array(960) })
const encode = (codec, input) => {
  try {
    codec.encode(input)
  } finally {
    input.close()
  }
}

const codecs = {
  VideoEncoder: {
    config: { codec: 'vp8', width: 16, height: 16 },
    queue: (codec) => encode(codec, videoFrame()),
  },
  VideoDecoder: {
    config: { codec: 'vp8' },
    async prepare() {
      let chunk
      const encoder = new webcodecs.VideoEncoder({ output: (output) => (chunk = output), error: ignore })
      encoder.configure(codecs.VideoEncoder.config)
      encode(encoder, videoFrame())
      await encoder.flush()
      encoder.close()
      this.queue = (codec) => codec.decode(chunk)
    },
  },
  AudioEncoder: {
    config: { ...audio, codec: 'opus' },
    queue: (codec) => encode(codec, audioData()),
  },
  AudioDecoder: {
    config: { ...audio, codec: 'pcm-s16' },
    queue: (codec) =>
      codec.decode(new webcodecs.EncodedAudioChunk({ type: 'key', timestamp: 0, data: new Uint8Array(1920) })),
  },
}

function codecSubject({ config, queue }) {
  const errors = []
  const callbacks = { output: (output) => output.close?.(), error: (error) => errors.push(error) }
  return {
    async make() {
      const codec = new webcodecs[name](callbacks)
      codec.configure(config)
      return codec
    },
    methods: {
      configure: (codec) => codec.configure(config),
      queue,
      flush: (codec) => void codec.flush().catch(ignore),
      reset: (codec) => codec.reset(),
      close: (codec) => codec.close(),
      ondequeue: (codec) => (codec.ondequeue = ignore),
      addEventListener: (codec) => codec.addEventListener('dequeue', ignore),
    },
    /** The codec does what its state says. */
    async end(codec) {
      if (codec.state === 'configured') {
        try {
          queue(codec)
        } catch (error) {
          // A decoder waits for a key frame, which all of these are
          errors.push(error)
        }
        await codec.flush()
      }
      if (codec.state !== 'closed') codec.close()
      if (errors.length > 0) throw errors[0]
    },
  }
}

function imageSubject() {
  const data = readFileSync(fixture('jpeg/420-37x9.jpg'))
  let made = 0
  const stream = () =>
    new ReadableStream({
      start(controller) {
        for (let i = 0; i < data.length; i += 400) controller.enqueue(data.subarray(i, i + 400))
        controller.close()
      },
    })
  return {
    async make() {
      made++
      const decoder = new webcodecs.ImageDecoder({ type: 'image/jpeg', data: made & 1 ? stream() : data })
      decoder.completed.catch(ignore)
      if (made & 2) await decoder.tracks.ready.catch(ignore)
      return decoder
    },
    methods: {
      decode: (decoder) =>
        void decoder.decode().then(
          ({ image }) => image.close(),
          () => {},
        ),
      reset: (decoder) => decoder.reset(),
      close: (decoder) => decoder.close(),
      completed: (decoder) => void decoder.completed.catch(ignore),
      ready: (decoder) => void decoder.tracks.ready.catch(ignore),
      select: ({ tracks }) => (tracks.item(0).selected = tracks.selectedIndex < 0),
    },
    async end(decoder) {
      await decoder.completed.catch(ignore)
      decoder.close()
    },
  }
}

function demuxerSubject() {
  const file = fixture('h264_p3.mp4')
  const callbacks = { videoOutput: ignore, audioOutput: ignore, error: ignore }
  return {
    async make() {
      const demuxer = new webcodecs.Mp4Demuxer(callbacks)
      await demuxer.load(file)
      return demuxer
    },
    methods: {
      next: (demuxer) => void demuxer[Symbol.asyncIterator]().next().catch(ignore),
      demux: (demuxer) => demuxer.demux(1),
      demuxAsync: (demuxer) => void demuxer.demuxAsync(1).catch(ignore),
      seek: (demuxer) => demuxer.seek(0),
      close: (demuxer) => demuxer.close(),
    },
    async end(demuxer) {
      // Whatever it still reads
      await demuxer[Symbol.asyncIterator]().next().catch(ignore)
      demuxer.close()
    },
  }
}

async function main() {
  await codecs[name]?.prepare?.()
  const subject =
    name in codecs ? codecSubject(codecs[name]) : name === 'ImageDecoder' ? imageSubject() : demuxerSubject()
  let ran = 0
  for (const [when, install] of Object.entries(ways)) {
    for (const [outer, outerMethod] of Object.entries(subject.methods)) {
      for (const [inner, innerMethod] of Object.entries(subject.methods)) {
        for (const nth of [1, 2, 4]) {
          writeSync(2, `${inner} inside ${outer}, when ${when} for time ${nth}\n`)
          const object = await subject.make()
          let chances = 0
          const uninstall = install(() => {
            if (++chances !== nth) return
            ran++
            try {
              innerMethod(object)
            } catch {
              // Not allowed in that state
            }
          })
          try {
            outerMethod(object)
          } catch {
            // The inner method can close the object
          }
          await turn()
          uninstall()
          await subject.end(object)
        }
      }
    }
  }
  console.log(ran)
}

void main().catch((error) => {
  console.error(error)
  process.exit(1)
})
