/**
 * What a codec keeps alive. Its callbacks usually refer to the codec itself, and often to a lot
 * more, so neither may keep the other alive: not after close(), not after an error, and not when
 * JS just drops the codec.
 */

import { execFile } from 'node:child_process'
import { promisify } from 'node:util'

import test from 'ava'

const execFileAsync = promisify(execFile)

interface Survivors {
  codecs: number
  captured: number
  closed: boolean
  closedKeeps: number
}

for (const name of ['VideoEncoder', 'VideoDecoder', 'AudioEncoder', 'AudioDecoder']) {
  test(`${name}: the codec and what its callbacks capture are collected`, async (t) => {
    const { stdout } = await execFileAsync(
      process.execPath,
      ['--expose-gc', '__test__/helpers/codec-gc-probe.cjs', name],
      { env: { ...process.env, WEBCODECS_LOG: '' }, timeout: 120_000 },
    )
    const results = Object.entries(JSON.parse(stdout) as Record<string, Survivors>)
    t.is(results.length, 8)
    for (const [scenario, { codecs, captured, closed, closedKeeps }] of results) {
      t.is(codecs, 0, `${scenario}: codecs left`)
      t.is(captured, 0, `${scenario}: captured buffers left`)
      t.is(closed, /close|error/.test(scenario), `${scenario}: closed`)
      t.is(closedKeeps, 0, `${scenario}: a closed codec that is still referenced keeps the captured buffer`)
    }
  })
}
