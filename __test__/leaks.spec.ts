/**
 * An env that ends frees everything, also what is open, pending or shared with a second copy of the
 * package. With AddressSanitizer (tools/asan.sh) the child process fails if anything was leaked, else
 * this only shows that it ends.
 */

import { execFile } from 'node:child_process'
import { join } from 'node:path'
import { promisify } from 'node:util'

import test from 'ava'

import { underAsan } from './helpers/asan.js'

const root = join(import.meta.dirname, '..')

const programs = {
  'the main thread ends': ['__test__/helpers/leaks-probe.cjs', 'main'],
  'worker threads end': ['__test__/helpers/leaks-probe.cjs', 'worker'],
  'worker threads are terminated': ['__test__/helpers/leaks-probe.cjs', 'terminate'],
  'everything was closed': ['__test__/smoke.mjs'],
}

for (const [name, args] of Object.entries(programs)) {
  test(`nothing is left when ${name}`, async (t) => {
    // CI sets WEBCODECS_LOG, and execFile() ends a child whose log is above 1 MiB.
    const { WEBCODECS_LOG: _, ...env } = process.env
    if (underAsan) {
      env.ASAN_OPTIONS += ':detect_leaks=1:fast_unwind_on_malloc=0'
      env.LSAN_OPTIONS = `suppressions=${join(root, 'tools/asan-leaks.txt')}:print_suppressions=0`
    }
    const { stdout } = await promisify(execFile)(process.execPath, args, { cwd: root, env, timeout: 120_000 })
    t.regex(stdout, /^ok/)
  })
}
