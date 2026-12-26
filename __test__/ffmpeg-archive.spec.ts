/**
 * What the FFmpeg archive of each platform has.
 *
 * The other specs ask the helpers what to expect from an encoder. A codec library that goes missing
 * from an archive changes what they expect, so it has to fail here.
 */

import test from 'ava'

import {
  av1Encoder,
  encodesVp9HighBitDepth,
  hasAv1LayersAndQuantizer,
  hasDav1d,
  hasOpusPrediction,
  hasPatchedEncoders,
  hasPatchesAfterWebcodecs2,
  limitsMatroska,
  reportsMissingHevcThreads,
} from './helpers/ffmpeg-archive.js'

const windows = process.platform === 'win32'

test('AV1 is encoded by rav1e on Windows x64 and by libaom everywhere else', (t) => {
  t.is(av1Encoder(), windows && process.arch === 'x64' ? 'rav1e' : 'libaom')
})

test('AV1 is decoded by dav1d on Windows, and everywhere with our patches', (t) => {
  t.is(hasDav1d(), windows || hasPatchedEncoders())
})

test('an archive has all of our patches or none', (t) => {
  t.is(hasOpusPrediction(), hasPatchedEncoders())
  t.is(reportsMissingHevcThreads(), hasPatchesAfterWebcodecs2())
  t.is(limitsMatroska(), hasPatchesAfterWebcodecs2())
})

test('libvpx has high bit depth, on Windows only since our patches', (t) => {
  t.is(encodesVp9HighBitDepth(), !windows || hasPatchedEncoders())
})

test('only a patched libaom has AV1 layers and a quantizer per frame', (t) => {
  t.is(hasAv1LayersAndQuantizer(), hasPatchedEncoders() && !(windows && process.arch === 'x64'))
})
