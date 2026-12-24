import { join } from 'node:path'

/**
 * Whether the tests run with AddressSanitizer (tools/asan.sh). It keeps freed blocks for some time and
 * needs room around each, so the memory in use says little. It also has to be the first library.
 */
export const underAsan = process.env.LD_PRELOAD?.includes('rt.asan') ?? false

/**
 * The environment for a child process of ours. With AddressSanitizer it fails when it leaks memory.
 * It does not have the WEBCODECS_LOG of CI, because execFile() ends a child whose log is above 1 MiB.
 */
export function leakCheckingEnv(): NodeJS.ProcessEnv {
  const { WEBCODECS_LOG: _, ...env } = process.env
  if (underAsan) {
    env.ASAN_OPTIONS += ':detect_leaks=1:fast_unwind_on_malloc=0'
    const known = join(import.meta.dirname, '../../tools/asan-leaks.txt')
    env.LSAN_OPTIONS = `suppressions=${known}:print_suppressions=0`
  }
  return env
}
