/**
 * What a codec does to the event loop: like a pending fs call, its work keeps the process alive
 * until JS has got all that comes of it, and nothing else about it does.
 *
 * Each case runs in a process of its own, which has to end by itself with the exit code 0.
 */

import { spawnSync } from 'node:child_process'

import test, { type ExecutionContext } from 'ava'

// CI sets WEBCODECS_LOG. The child runs without it: execFile() ends a child whose log is above 1 MiB.
const env = { ...process.env }
delete env.WEBCODECS_LOG

function runNode(t: ExecutionContext, args: string[]): string {
  const { status, signal, stdout, stderr } = spawnSync(process.execPath, args, {
    env,
    encoding: 'utf8',
    timeout: 60_000,
  })
  t.deepEqual({ status, signal, stderr }, { status: 0, signal: null, stderr: '' }, args.join(' '))
  return stdout
}

const probe = (t: ExecutionContext, ...args: string[]): string[] =>
  JSON.parse(runNode(t, ['__test__/helpers/codec-lifetime-probe.cjs', ...args]))

const outputs = (log: string[]) => log.filter((entry) => entry === 'output').length
const others = (log: string[]) => log.filter((entry) => entry !== 'output')

for (const name of ['VideoEncoder', 'VideoDecoder', 'AudioEncoder', 'AudioDecoder']) {
  test(`${name}: the process stays alive for the error of a configure()`, (t) => {
    t.deepEqual(probe(t, name, 'unsupported config'), ['NotSupportedError'])
  })

  test(`${name}: the process stays alive for the outputs of a codec that JS dropped`, (t) => {
    t.deepEqual(probe(t, name, 'dropped codec'), Array(5).fill('output'))
    t.is(probe(t, name, 'many codecs').length, 20 * 5)
  })

  for (const scenario of ['ondequeue', 'dequeue listener', 'flush']) {
    test(`${name}: the process stays alive for ${scenario}`, (t) => {
      const log = probe(t, name, scenario)
      t.deepEqual(others(log), ['done'])
      // The Opus encoder has one more to give at a flush.
      t.is(outputs(log), scenario === 'flush' && name === 'AudioEncoder' ? 6 : 5)
    })
  }

  test(`${name}: work that is given up does not keep the process alive`, (t) => {
    t.deepEqual(probe(t, name, 'reset'), ['dequeue'])
    t.deepEqual(probe(t, name, 'close'), ['dequeue'])
  })

  test(`${name}: a codec that failed does not keep the process alive`, (t) => {
    const log = probe(t, name, 'error while working')
    t.deepEqual(others(log), ['NotSupportedError', 'flush: NotSupportedError'])
  })

  test(`${name}: an idle codec does not keep the process alive`, (t) => {
    t.deepEqual(others(probe(t, name, 'idle')), ['done'])
    t.deepEqual(probe(t, name, 'unconfigured'), [])
  })

  test(`${name}: a worker thread stays alive for the outputs and then ends`, (t) => {
    t.deepEqual(probe(t, name, 'dropped codec', 'worker'), Array(5).fill('output'))
    t.deepEqual(others(probe(t, name, 'idle', 'worker')), ['done'])
  })
}

test('a top-level await of a dequeue event resolves', (t) => {
  const script = `
    import { AudioDecoder, EncodedAudioChunk } from './index.js'
    const decoder = new AudioDecoder({ output: (data) => data.close(), error: console.error })
    decoder.configure({ codec: 'pcm-s16', sampleRate: 48000, numberOfChannels: 1 })
    decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: 0, data: new Uint8Array(960) }))
    await new Promise((resolve) => (decoder.ondequeue = resolve))
    console.log('dequeue')
  `
  t.is(runNode(t, ['--input-type=module', '-e', script]), 'dequeue\n')
})
