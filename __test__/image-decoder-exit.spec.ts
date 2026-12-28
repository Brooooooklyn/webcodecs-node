/**
 * ImageDecoder and the event loop: a decoder that only waits for its stream keeps nothing alive, one
 * that works does
 */

import { execFile } from 'node:child_process'
import { join } from 'node:path'
import { promisify } from 'node:util'

import test from 'ava'

const helper = join(import.meta.dirname, 'helpers/image-decoder-exit.cjs')

const run = async (args: string[]): Promise<Record<string, string>> => {
  const env = { ...process.env }
  delete env.WEBCODECS_LOG
  const { stdout } = await promisify(execFile)(process.execPath, args, { env, timeout: 60_000 })
  return JSON.parse(stdout) as Record<string, string>
}

const expected: Record<string, string> = {}
for (const name of ['png', 'gif', 'jpeg', 'webp', 'avif', 'jxl', 'bmp']) {
  Object.assign(expected, {
    [`${name}, nothing: decode()`]: 'pending',
    [`${name}, a header: ready`]: 'pending',
    [`${name}, all: ready`]: 'resolved',
    [`${name}, all: decode()`]: 'resolved',
    [`${name}, all: a frame that never comes`]: 'pending',
    [`${name}, all: completed`]: 'pending',
    [`${name}, reset: before`]: 'AbortError',
    [`${name}, reset: after`]: 'resolved',
    [`${name}, ends: decode()`]: 'resolved',
    [`${name}, ends: completed`]: 'resolved',
    [`${name}, fails: completed`]: 'NotReadableError',
    [`${name}, buffer: decode()`]: 'resolved',
    [`${name}, buffer: ready`]: 'resolved',
    [`${name}, later: decode()`]: 'resolved',
  })
}

test('ImageDecoder: a process with streams that never end exits, after what they gave is decoded', async (t) => {
  t.deepEqual(await run([helper]), expected)
})

test('ImageDecoder: a worker with streams that never end exits, after what they gave is decoded', async (t) => {
  const script = `
    const { Worker } = require('node:worker_threads')
    new Worker(process.argv[1]).on('exit', (code) => (process.exitCode = code))
  `
  t.deepEqual(await run(['-e', script, helper]), expected)
})

test('ImageDecoder: a worker that ends while images decode reports nothing', async (t) => {
  // Only the workers load the package, so the end of each one ends the async runtime
  const worker = `
    const { readFileSync } = require('node:fs')
    const { parentPort } = require('node:worker_threads')
    const { ImageDecoder } = require('./index.js')
    const data = readFileSync('__test__/fixtures/wpt/four-colors.png')
    const ignore = () => {}
    parentPort.postMessage('started')
    const decode = () => {
      const decoder = new ImageDecoder({ type: 'image/png', data })
      for (let i = 0; i < 4; i++) decoder.decode().then(({ image }) => image.close(), ignore)
      setImmediate(decode)
    }
    decode()
  `
  const script = `
    const { Worker } = require('node:worker_threads')
    const run = (left) => {
      const worker = new Worker(process.argv[1], { eval: true })
      worker.once('message', () => setTimeout(() => worker.terminate(), left % 5))
      worker.once('exit', () => left && run(left - 1))
    }
    run(40)
  `
  const env = { ...process.env }
  delete env.WEBCODECS_LOG
  const { stderr } = await promisify(execFile)(process.execPath, ['-e', script, worker], { env, timeout: 60_000 })
  t.is(stderr, '')
})
