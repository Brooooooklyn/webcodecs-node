/**
 * Tells which FFmpeg archive the addon was built with.
 *
 * Some features need encoder options that only the patched archive has. Tests ask here what to
 * expect instead of asking the library, so a feature that silently goes missing still fails.
 */

import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'

import '../../index.js'

/** Help text of the `frame_qp` option, one of the patches. */
const PATCHED_OPTION_HELP = 'Encode each frame with the q index requested by AVFrame.quality'

let patched: boolean | undefined

/** Whether libaom and libx264 here have temporal layers, and libaom a quantizer per frame. */
export function hasPatchedEncoders(): boolean {
  if (patched === undefined) {
    const addon = Object.keys(createRequire(import.meta.url).cache).find((path) => /webcodecs[^/\\]*\.node$/.test(path))
    if (!addon) throw new Error('the addon is not loaded')
    patched = readFileSync(addon).includes(PATCHED_OPTION_HELP)
  }
  return patched
}
