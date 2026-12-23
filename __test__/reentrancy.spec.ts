/**
 * JS that runs in the middle of a method may call any method of the same object: neither a lock nor
 * a half-done change of state may be in its way.
 */

import { spawnSync } from 'node:child_process'

import test from 'ava'

// CI sets WEBCODECS_LOG. The child runs without it: execFile() ends a child whose log is above 1 MiB.
const env = { ...process.env }
delete env.WEBCODECS_LOG

for (const name of ['VideoEncoder', 'VideoDecoder', 'AudioEncoder', 'AudioDecoder', 'ImageDecoder', 'Mp4Demuxer']) {
  test(`${name}: every method can be called from inside every other one`, (t) => {
    const { status, signal, stdout, stderr } = spawnSync(
      process.execPath,
      ['__test__/helpers/reentrancy-probe.cjs', name],
      { env, encoding: 'utf8', timeout: 90_000, killSignal: 'SIGKILL' },
    )
    t.is(status, 0, `${signal}, the last of: ${stderr.slice(-1000)}`)
    // The rest of the methods make no promise. Bun tells async_hooks of none, so it has fewer.
    t.true(Number(stdout) > 20, stdout)
  })
}
