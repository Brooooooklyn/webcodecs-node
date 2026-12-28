/**
 * Small, narrow and long pictures. The codec libraries have bugs there that write outside of their
 * buffers, so the encoders run in child processes, on glibc with checks of the heap. What
 * isConfigSupported() accepts has to encode, and what it refuses has to fail.
 */

import { execFile } from 'node:child_process'

import test from 'ava'

import type { VideoEncoderConfig } from '../index.js'
import { underAsan } from './helpers/asan.js'
import { av1Encoder, hasAv1LayersAndQuantizer } from './helpers/ffmpeg-archive.js'

const FRAMES = 30

// CI sets WEBCODECS_LOG. The child runs without it: execFile() ends a child whose log is above 1 MiB.
const env: NodeJS.ProcessEnv = {
  ...process.env,
  // Where this library does not exist, the loader only prints a warning. AddressSanitizer checks the heap itself.
  ...(!underAsan && {
    LD_PRELOAD: 'libc_malloc_debug.so.0',
    GLIBC_TUNABLES: 'glibc.malloc.check=3',
    MALLOC_CHECK_: '3',
  }),
}
delete env.WEBCODECS_LOG

interface Line {
  config?: VideoEncoderConfig
  supported?: boolean
  chunks?: number
  error?: string
}

/** What each config led to. The last one has no result if the process crashed. */
function run(configs: VideoEncoderConfig[]): Promise<{ lines: Line[]; exit: string }> {
  return new Promise((resolve) => {
    const args = ['__test__/helpers/encoder-sizes-probe.cjs', JSON.stringify(configs)]
    const child = execFile(process.execPath, args, { env, timeout: 240_000, maxBuffer: 2 ** 26 }, (error, stdout) => {
      const lines = stdout.split('\n').flatMap((line) => (line.startsWith('{') ? [JSON.parse(line) as Line] : []))
      resolve({ lines, exit: error ? `${child.signalCode ?? child.exitCode}` : 'ok' })
    })
  })
}

type Size = [width: number, height: number]

const MODES: Partial<VideoEncoderConfig>[] = (['quality', 'realtime'] as const).flatMap((latencyMode) =>
  (['constant', 'variable', 'quantizer'] as const).map((bitrateMode) => ({ latencyMode, bitrateMode })),
)

function configs(codecs: string[], sizes: Size[], modes = MODES): VideoEncoderConfig[] {
  return codecs.flatMap((codec) =>
    sizes.flatMap(([width, height]) =>
      modes.map((mode) => ({
        codec,
        width,
        height,
        framerate: 30,
        hardwareAcceleration: 'prefer-software' as const,
        ...mode,
      })),
    ),
  )
}

const CASES: Record<string, VideoEncoderConfig[]> = {
  'HEVC up to 48 samples wide': [
    ...configs(
      ['hvc1.1.6.L93.B0', 'hvc1.2.4.L93.B0', 'hvc1.4.10.L93.98.08'],
      [
        [16, 16],
        [18, 34],
        [34, 32],
        [48, 16],
        [48, 48],
        [50, 16],
      ],
    ),
    ...configs(
      ['hvc1.1.6.L93.B0', 'hvc1.2.4.L93.B0'],
      [
        [32, 32],
        [66, 66],
      ],
      [{ alpha: 'keep' }],
    ),
  ],
  'HEVC with small coding tree units, high levels and rates': [
    ...configs(
      ['hvc1.1.6.L150.B0', 'hvc1.2.4.H186.B0'],
      [
        [64, 16],
        [24, 64],
        [320, 24],
        [24, 320],
        [32, 32],
        [32, 128],
        [4200, 16],
        [64, 32],
      ],
    ),
    ...configs(
      ['hevc', 'hvc1.1.6.L30.B0', 'hvc1.1.6.L156.B0'],
      [
        [64, 16],
        [320, 24],
        [64, 64],
      ],
      [{ bitrate: 1e9 }, { bitrate: 3e7, latencyMode: 'realtime', framerate: 1e6 }],
    ),
    ...configs(
      ['hevc', 'hvc1.1.6.L186.B0'],
      [
        [8192, 24],
        [24, 8192],
      ],
      [{}, { bitrateMode: 'quantizer' }],
    ),
  ],
  'H.264': configs(
    ['h264', 'avc1.640033', 'avc1.6E0033', 'avc1.F40033'],
    [
      [2, 2],
      [2, 64],
      [64, 2],
      [18, 34],
      [2048, 2],
    ],
  ),
  'VP8 and VP9': [
    ...configs(
      ['vp8', 'vp09.00.10.08', 'vp09.01.10.08.03', 'vp09.02.10.10'],
      [
        [1, 1],
        [1, 33],
        [33, 1],
        [17, 17],
        [66, 9],
      ],
    ),
    // Its output buffer has to hold two pictures of this size, in blocks of 8 lines.
    ...configs(['vp09.00.10.08'], [[16_383, 1]], [{ bitrate: 3e7 }, { bitrate: 1e9 }]),
  ],
  AV1: [
    ...configs(
      ['av01.0.04M.08', 'av01.1.04H.10.0.000'],
      [
        [1, 1],
        [1, 33],
        [33, 1],
        [17, 17],
        [66, 9],
      ],
    ),
    // More than one tile, or more tiles than superblocks.
    ...configs(
      ['av01.0.13M.08'],
      [
        [4097, 2],
        [16_384, 60],
        [60, 16_384],
      ],
      [{ latencyMode: 'realtime' }],
    ),
  ],
}

/** rav1e, the AV1 encoder of Windows x64, takes no side below 16 samples. */
const encodesAv1 = ({ width, height, bitrateMode }: VideoEncoderConfig) =>
  (av1Encoder() === 'libaom' || Math.min(width, height) >= 16) &&
  (bitrateMode !== 'quantizer' || hasAv1LayersAndQuantizer())

for (const [name, wanted] of Object.entries(CASES)) {
  test(`${name}: isConfigSupported() tells the truth and nothing damages the heap`, async (t) => {
    const { lines, exit } = await run(wanted)
    t.is(exit, 'ok', `crashed with ${JSON.stringify(lines.at(-1))}`)
    t.is(lines.length, 2 * wanted.length)
    const wrong: Line[] = []
    const encoded: VideoEncoderConfig[] = []
    for (let i = 0; i < lines.length; i += 2) {
      const { supported, chunks, error } = lines[i + 1]
      const right = supported ? chunks === FRAMES && !error : chunks === 0 && !!error
      if (!right) wrong.push(lines[i], lines[i + 1])
      if (supported) encoded.push(wanted[i / 2])
    }
    t.deepEqual(wrong, [])
    if (name === 'AV1') t.deepEqual(encoded, wanted.filter(encodesAv1))
    else t.true(encoded.length > wanted.length / 2, `${encoded.length} of ${wanted.length} encoded`)
  })
}
