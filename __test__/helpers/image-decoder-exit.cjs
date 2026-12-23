// Decoders whose streams never end, and nothing else that keeps the event loop alive. Runs in a
// process or a worker of its own, which has to end by itself, but only once every decoder has
// settled what its data allows. Prints that at its end. (image-decoder-exit.spec.ts)

const { readFileSync, writeSync } = require('node:fs')
const { join } = require('node:path')

const { ImageDecoder } = require('../../index.js')

const file = (name) => new Uint8Array(readFileSync(join(__dirname, '../fixtures', name)))
/** 32 x 32 pixels with 24 bits, all of them grey */
const bmp = () => {
  const data = Buffer.alloc(54 + 32 * 32 * 3, 0x80)
  data.fill(0, 0, 54)
  data.write('BM')
  data.writeUInt32LE(data.length, 2)
  data.writeUInt32LE(54, 10)
  data.writeUInt32LE(40, 14)
  data.writeInt32LE(32, 18)
  data.writeInt32LE(32, 22)
  data.writeUInt16LE(1, 26)
  data.writeUInt16LE(24, 28)
  return new Uint8Array(data)
}
const images = {
  png: file('wpt/four-colors.png'),
  gif: file('animated.gif'),
  jpeg: file('wpt/four-colors.jpg'),
  webp: file('wpt/four-colors.webp'),
  avif: file('avif/anim8_420.avif'),
  jxl: file('jxl/still.jxl'),
  bmp: bmp(),
}

const results = {}
const settle = (label, promise) => {
  results[label] = 'pending'
  promise.then(
    (value) => {
      results[label] = 'resolved'
      value?.image.close()
    },
    (error) => (results[label] = error.name),
  )
}

/** Without `chunks`, a stream that gives nothing. It never ends without `end`. */
const stream = (chunks = [], end) =>
  new ReadableStream({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(chunk)
      end?.(controller)
    },
  })

for (const [name, data] of Object.entries(images)) {
  const type = `image/${name}`
  // The decoder is dropped at once, with its stream and a decode()
  settle(`${name}, nothing: decode()`, new ImageDecoder({ data: stream(), type }).decode())
  const half = new ImageDecoder({ data: stream([data.subarray(0, 12)]), type })
  settle(`${name}, a header: ready`, half.tracks.ready)
  const all = new ImageDecoder({ data: stream([data.subarray(0, 100), data.subarray(100)]), type })
  settle(`${name}, all: ready`, all.tracks.ready)
  settle(`${name}, all: decode()`, all.decode())
  settle(`${name}, all: a frame that never comes`, all.decode({ frameIndex: 100 }))
  settle(`${name}, all: completed`, all.completed)
  const reset = new ImageDecoder({ data: stream([data]), type })
  settle(`${name}, reset: before`, reset.decode())
  reset.reset()
  settle(`${name}, reset: after`, reset.decode())

  // What ends settles
  const ends = new ImageDecoder({ data: stream([data], (controller) => controller.close()), type })
  settle(`${name}, ends: decode()`, ends.decode())
  settle(`${name}, ends: completed`, ends.completed)
  const fails = new ImageDecoder({ data: stream([data], (controller) => controller.error(new Error('no'))), type })
  settle(`${name}, fails: completed`, fails.completed)
  const buffer = new ImageDecoder({ data, type })
  settle(`${name}, buffer: decode()`, buffer.decode())
  settle(`${name}, buffer: ready`, buffer.tracks.ready)
  // A decode() made once nothing else goes on
  settle(
    `${name}, later: decode()`,
    ends.completed.then(() => ends.decode()),
  )
}

process.on('exit', () => writeSync(1, `${JSON.stringify(results)}\n`))
