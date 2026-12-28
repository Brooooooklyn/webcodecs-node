/**
 * What the garbage collector knows of the native memory of frames, AudioData, chunks and codecs. Without a
 * hint it sees no reason to collect them: each is a few words to it.
 */

import { execFile, spawnSync } from 'node:child_process'
import { promisify } from 'node:util'

import test from 'ava'

import { underAsan } from './helpers/asan.js'

const execFileAsync = promisify(execFile)

/** Runs a scenario of the probe. Only the one of a stalled muxer calls gc(). */
async function probe<T>(scenario: string, ...args: string[]): Promise<T> {
  // CI sets WEBCODECS_LOG. The child runs without it: execFile() ends a child whose log is above 1 MiB.
  const { WEBCODECS_LOG: _, ...env } = process.env
  // Else glibc keeps freed buffers of V8 in its heap, which would count as memory of the muxer
  if (scenario === 'stalled') env.MALLOC_MMAP_THRESHOLD_ = '131072'
  const child = ['__test__/helpers/native-memory-probe.cjs', scenario, ...args]
  const { stdout } = await execFileAsync(process.execPath, child, { env, timeout: 120_000 })
  return JSON.parse(stdout) as T
}

for (const name of ['EncodedVideoChunk', 'EncodedAudioChunk', 'VideoFrame', 'AudioData']) {
  test(`${name}: objects that nobody closed are collected long before they fill the memory`, async (t) => {
    const { peak } = await probe<{ peak: number }>('dropped', name, '1200')
    t.true(peak < 700, `${peak} of 1200 MB in use`)
  })
}

for (const way of ['callback', 'iterator']) {
  test(`chunks of a demuxer are collected while it reads (${way})`, async (t) => {
    const { peak } = await probe<{ peak: number }>('demuxed', way, '800')
    t.true(peak < 400, `${peak} of 800 MB in use`)
  })
}

test('demuxers that nobody closed are collected with the files that they hold', async (t) => {
  const { peak } = await probe<{ peak: number }>('loaded', '1200')
  t.true(peak < 700, `${peak} of 1200 MB in use`)
})

for (const [way, what] of [
  ['buffer', 'the files that they hold'],
  ['streaming', 'the output that nobody read'],
  ['waiting', 'the chunks that wait for the header'],
]) {
  test(`muxers that nobody closed are collected with ${what}`, async (t) => {
    const { peak } = await probe<{ peak: number }>('muxers', way!, '1200')
    t.true(peak < 700, `${peak} of 1200 MB in use`)
  })
}

test('image decoders that nobody closed are collected with their files and frames', async (t) => {
  const { peak } = await probe<{ peak: number }>('images', '1200')
  t.true(peak < 700, `${peak} of 1200 MB in use`)
})

for (const name of ['VideoEncoder', 'VideoDecoder']) {
  test(`${name}: codecs that nobody closed are collected long before they fill the memory`, async (t) => {
    // V8 hears of them from about the fifth or eleventh on. How many come while it collects depends on the machine.
    const { peak } = await probe<{ peak: number }>('codecs', name, '200')
    t.true(peak < 100, `${peak} of 200 codecs for pictures in 4K left`)
  })
}

const ends = { close: 'closed', reset: 'unconfigured', unsupported: 'closed', error: 'closed' }
for (const [way, state] of Object.entries(ends)) {
  test(`codecs whose work has ended keep nothing for the garbage collector to find (${way})`, async (t) => {
    const { major, states } = await probe<{ major: number; states: string[] }>('ended', way, '200')
    t.deepEqual(states, [state])
    t.true(major < 5, `${major} full collections for 200 codecs`)
  })
}

test('a program with many codecs can open and close others without full collections', async (t) => {
  const { major } = await probe<{ major: number }>('turnover', '200')
  t.true(major < 10, `${major} full collections for 200 codecs`)
})

// Other systems count memory in use in ways of their own.
const testLinux = process.platform === 'linux' ? test : test.skip

for (const format of ['I420', 'RGBA']) {
  testLinux(`the memory of ${format} pictures goes back to the system`, async (t) => {
    const { left } = await probe<{ left: number }>('pictures', format)
    t.true(underAsan || left < 300, `${left} MB in use after 4 encoders were closed`)
  })
}

testLinux('a streaming muxer that was read late does not keep the memory that it needed', async (t) => {
  const { read, left } = await probe<{ read: number; left: number }>('stalled')
  t.true(read > 200 * 2 ** 20)
  t.true(underAsan || left < 50, `${left} MB more in use after ${read >> 20} MB were read`)
})

// AddressSanitizer reserves far more address space than any limit, and an emulator would get the limit too.
const canLimit = ['x64', 'arm64'].includes(process.arch) && !spawnSync('prlimit', ['--version']).error
const testLimited = canLimit && !underAsan ? testLinux : test.skip

testLimited('without memory for a copy, methods throw a RangeError as new Uint8Array() does', async (t) => {
  type Result = { errors: Record<string, string>; state: string; length: number }
  const { errors, state, length } = await probe<Result>('exhausted')
  for (const [what, name] of Object.entries(errors)) t.is(name, 'RangeError', what)
  t.is(state, 'finalized')
  t.true(length > 200 * 2 ** 20, 'finalize() returns the file once there is memory')
})

testLimited('finalize() lets V8 collect garbage when there is no memory for the file', async (t) => {
  const { count } = await probe<{ count: string }>('files', '8')
  t.is(count, '8')
})

test('a program that opens and closes the same few frames causes no full collections', async (t) => {
  const { batches, major } = await probe<{ batches: number; major: number }>('batches')
  t.true(major < batches / 4, `${major} in ${batches} batches of 8 pictures in 4K`)
})

test('an env that ends gives the memory of its objects back once', async (t) => {
  const { codes } = await probe<{ codes: number[] }>('envs')
  t.deepEqual(codes, [0, 1, 0, 1])
})
