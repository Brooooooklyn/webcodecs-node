/**
 * What the FFmpeg archive of each platform has.
 *
 * The other specs ask the helpers what to expect from an encoder. A codec library that goes missing
 * from an archive changes what they expect, so it has to fail here.
 */

import test from 'ava'

import { encodeMovingFrames } from './helpers/encode.js'
import {
  av1Encoder,
  encodesVp9HighBitDepth,
  hasAv1LayersAndQuantizer,
  hasDav1d,
  hasOpusPrediction,
  hasPatchedEncoders,
} from './helpers/ffmpeg-archive.js'

const windows = process.platform === 'win32'

test('AV1 is encoded by rav1e on Windows x64 and by libaom everywhere else', (t) => {
  t.is(av1Encoder(), windows && process.arch === 'x64' ? 'rav1e' : 'libaom')
})

test('AV1 is decoded by dav1d on Windows, and everywhere with our patches', (t) => {
  t.is(hasDav1d(), windows || hasPatchedEncoders())
})

test('an archive has all of our patches or none', async (t) => {
  t.is(hasOpusPrediction(), hasPatchedEncoders())
  // x265 writes its version into the stream. We only let a patched one use frame threads.
  const { outputs } = await encodeMovingFrames(
    {
      codec: 'hvc1.1.6.L93.B0',
      width: 64,
      height: 64,
      hardwareAcceleration: 'prefer-software',
      hevc: { format: 'annexb' },
    },
    1,
  )
  const [, version] = /x265 \(build \d+\) - ([^:]*):/.exec(Buffer.from(outputs[0].data).toString('latin1')) ?? []
  t.is(version?.endsWith('+flushfix'), hasPatchedEncoders(), version)
})

test('libvpx has high bit depth, on Windows only since our patches', (t) => {
  t.is(encodesVp9HighBitDepth(), !windows || hasPatchedEncoders())
})

test('only a patched libaom has AV1 layers and a quantizer per frame', (t) => {
  t.is(hasAv1LayersAndQuantizer(), hasPatchedEncoders() && !(windows && process.arch === 'x64'))
})
