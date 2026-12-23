/**
 * Random calls on codecs of all four classes, on several threads at once, with a fixed seed. See
 * helpers/codec-stress-probe.cjs for what is checked.
 */

import { execFile } from 'node:child_process'
import { promisify } from 'node:util'

import test from 'ava'

interface Run {
  seed: number
  broken: string[]
  counts: Record<string, number>
}

// CI sets WEBCODECS_LOG. The child runs without it: execFile() ends a child whose log is above 1 MiB.
const env = { ...process.env }
delete env.WEBCODECS_LOG

test('random calls in any order keep the rules of the codecs', async (t) => {
  const { stdout } = await promisify(execFile)(
    process.execPath,
    ['--expose-gc', '__test__/helpers/codec-stress-probe.cjs', '20', '1500', '2'],
    { env, timeout: 180_000 },
  )
  const runs = JSON.parse(stdout) as Run[]
  t.is(runs.length, 3)
  for (const { seed, broken } of runs) t.deepEqual(broken, [], `seed ${seed}`)
  // That the calls got to the interesting places at all
  for (const what of Object.keys(runs[0].counts)) {
    t.true(
      runs.some(({ counts }) => counts[what] > 0),
      what,
    )
  }
})
