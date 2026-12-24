/**
 * Whether the tests run with AddressSanitizer (tools/asan.sh). It keeps freed blocks for some time and
 * needs room around each, so the memory in use says little. It also has to be the first library.
 */
export const underAsan = process.env.LD_PRELOAD?.includes('rt.asan') ?? false
