/**
 * Tells which FFmpeg archive the addon was built with.
 *
 * What an encoder can do depends on the archive, and that on the platform. Tests ask here what to
 * expect instead of asking the library, so a feature that silently goes missing still fails.
 * ffmpeg-archive.spec.ts states what the archive of each platform must have.
 */

import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'

import '../../index.js'

let binary: Buffer | undefined
const answers = new Map<string, boolean>()

/** Texts of FFmpeg and the codec libraries that are in the addon only if the part they belong to is. */
function addonHas(text: string): boolean {
  if (!binary) {
    const addon = Object.keys(createRequire(import.meta.url).cache).find((path) => /webcodecs[^/\\]*\.node$/.test(path))
    if (!addon) throw new Error('the addon is not loaded')
    binary = readFileSync(addon)
  }
  const answer = answers.get(text) ?? binary.includes(text)
  answers.set(text, answer)
  return answer
}

/** Whether libx264 here has temporal layers. Other patched options depend on the encoder as well. */
export const hasPatchedEncoders = (): boolean =>
  addonHas('Encode each frame with the q index requested by AVFrame.quality')

/** Whether FFmpeg has the patches from 0021 on, which are newer than the release `ffmpeg-n9.0.2-webcodecs2`. */
export const hasPatchesAfterWebcodecs2 = (): boolean => addonHas('Ignoring invalid ITU-T T.35 metadata')

/** Whether x265 has an error for a thread that does not start, a patch of the same age, instead of waiting for it. */
export const reportsMissingHevcThreads = (): boolean => addonHas('Unable to start the thread of a frame encoder')

/** Whether a small Matroska file cannot take gigabytes or hours, by patches of the same age. */
export const limitsMatroska = (): boolean => addonHas('The elements take too much memory')

/** Whether libopus can encode a packet that a decoder can start with. */
export const hasOpusPrediction = (): boolean => addonHas('Let packets depend on the ones before')

/**
 * The AV1 encoder. rav1e needs 13 later frames before it returns one, in realtime too. It cannot go
 * on after a flush, and has neither temporal layers nor a quantizer per frame.
 */
export function av1Encoder(): 'libaom' | 'rav1e' {
  const found = { libaom: addonHas('libaom AV1'), rav1e: addonHas('librav1e AV1') }
  if (found.libaom === found.rav1e) throw new Error(`AV1 encoders: ${JSON.stringify(found)}`)
  return found.libaom ? 'libaom' : 'rav1e'
}

/** Frames that rav1e holds back in realtime. */
export const RAV1E_DELAY = 13

/** Whether AV1 has temporal layers and a quantizer per frame. Only our patches give them to libaom. */
export const hasAv1LayersAndQuantizer = (): boolean => av1Encoder() === 'libaom' && hasPatchedEncoders()

export const hasDav1d = (): boolean => addonHas('dav1d AV1 decoder')

/** Whether libvpx encodes 10 and 12 bits per sample. FFmpeg's own VP9 decoder always takes them. */
export const encodesVp9HighBitDepth = (): boolean => addonHas('enable-vp9-highbitdepth')

/** Whether there is a software encoder for the profile and bit depth of a valid codec string. */
export const encodesInSoftware = (codec: string): boolean => !/^vp09\.0[23]\./.test(codec) || encodesVp9HighBitDepth()
