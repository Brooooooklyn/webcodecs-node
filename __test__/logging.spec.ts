/**
 * The WEBCODECS_LOG environment variable. It is read once, when the module loads.
 */

import { spawnSync } from 'node:child_process'

import test from 'ava'

function load(log: string, script = "require('./index.js').getHardwareAccelerators(); console.log('loaded')") {
  const { status, signal, stdout, stderr } = spawnSync(process.execPath, ['-e', script], {
    env: { ...process.env, WEBCODECS_LOG: log },
    encoding: 'utf8',
    timeout: 60_000,
  })
  return { status, signal, stdout, stderr }
}

const loaded = { status: 0, signal: null, stdout: 'loaded\n' }

for (const log of ['webcodecs=verbose', 'webcodecs=info=debug', 'warn,ffmpeg=5000']) {
  test(`WEBCODECS_LOG=${log} is ignored with a message`, (t) => {
    const { stderr, ...result } = load(log)
    t.deepEqual(result, loaded)
    t.is(stderr.trim().split('\n').length, 1)
    t.true(stderr.startsWith(`WEBCODECS_LOG=${log} is ignored`), stderr)
    t.regex(stderr, /Targets: ffmpeg, webcodecs\. Levels: off, error, warn, info, debug, trace\./)
  })
}

for (const log of ['', 'off', 'WARN', 'webcodecs=warn,ffmpeg=error', 'other_target']) {
  test(`WEBCODECS_LOG=${log} is accepted`, (t) => {
    t.deepEqual(load(log), { ...loaded, stderr: '' })
  })
}

test('the log goes to stderr, and there is none with an empty WEBCODECS_LOG', (t) => {
  const script = `
    const { VideoEncoder } = require('./index.js')
    const encoder = new VideoEncoder({ output: () => {}, error: (error) => console.log(error.name) })
    encoder.configure({ codec: 'bogus', width: 64, height: 64 })
  `
  const refused = { status: 0, signal: null, stdout: 'NotSupportedError\n' }
  const { stderr, ...result } = load('error,webcodecs=info', script)
  t.deepEqual(result, refused)
  t.regex(stderr, /WARN.* webcodecs: .*NotSupportedError/)
  t.deepEqual(load('', script), { ...refused, stderr: '' })
})
