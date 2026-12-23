/**
 * Child process of codec-gc.spec.ts. Worker threads, and then the process, end in the middle of
 * FFmpeg calls of encoders that are referenced, reset and dropped, with flushes that wait. Prints
 * the exit codes of the Worker threads.
 */
const { Worker, isMainThread, parentPort } = require('node:worker_threads')

const { VideoEncoder, VideoFrame } = require('../../index.js')

const width = 1280
const height = 720
const codecs = ['vp8', 'vp09.00.10.08', 'avc1.42001f', 'hev1.1.6.L93.B0', 'av01.0.05M.08']

function startEncoder(codec) {
  const encoder = new VideoEncoder({ output: () => encoder.state, error: () => encoder.state })
  encoder.configure({ codec, width, height, hardwareAcceleration: 'prefer-software' })
  for (let i = 0; i < 2; i++) {
    const data = new Uint8Array(width * height * 1.5).map((_, n) => (n * (i + 3)) >> 4)
    const frame = new VideoFrame(data, { format: 'I420', codedWidth: width, codedHeight: height, timestamp: i * 33_333 })
    encoder.encode(frame)
    frame.close()
  }
  return encoder
}

const kept = []

async function start() {
  for (const codec of codecs) {
    const [flushed, reset] = [startEncoder(codec), startEncoder(codec), startEncoder(codec)]
    flushed.flush().catch(() => {})
    kept.push(flushed, reset)
  }
  await new Promise((resolve) => setImmediate(resolve))
  for (let i = 1; i < kept.length; i += 2) kept[i].reset()
}

async function main() {
  const exitCodes = []
  for (let i = 0; i < 4; i++) {
    const worker = new Worker(__filename)
    await new Promise((resolve) => worker.once('message', resolve))
    exitCodes.push(await worker.terminate())
  }
  await start()
  console.log(JSON.stringify(exitCodes))
}

if (isMainThread) void main()
else void start().then(() => parentPort.postMessage('started'))
