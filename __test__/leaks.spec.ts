/**
 * An env that ends frees everything, also what is open, pending or shared with a second copy of the
 * package. With AddressSanitizer (tools/asan.sh) the child process fails if anything was leaked, else
 * this only shows that it ends.
 */

import { execFile } from 'node:child_process'
import { join } from 'node:path'
import { promisify } from 'node:util'

import test from 'ava'

import { leakCheckingEnv } from './helpers/asan.js'

const root = join(import.meta.dirname, '..')

const programs = {
  'the main thread ends': ['__test__/helpers/leaks-probe.cjs', 'main'],
  'worker threads end': ['__test__/helpers/leaks-probe.cjs', 'worker'],
  'worker threads are terminated': ['__test__/helpers/leaks-probe.cjs', 'terminate'],
  'a worker is terminated while a muxer finishes a large file': ['__test__/helpers/leaks-probe.cjs', 'finalize'],
  'workers are terminated while they load the package': ['__test__/helpers/leaks-probe.cjs', 'load'],
  'everything was closed': ['__test__/smoke.mjs'],
}

for (const [name, args] of Object.entries(programs)) {
  test(`nothing is left when ${name}`, async (t) => {
    const options = { cwd: root, env: leakCheckingEnv(), timeout: 120_000 }
    const { stdout } = await promisify(execFile)(process.execPath, args, options)
    t.regex(stdout, /^ok/)
  })
}
