/**
 * What a decoder makes up for the damaged part of a picture must come from the picture, never from
 * memory that held something else.
 */
import { execFileSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

import test from 'ava'

import { VideoFrame } from '../index.js'
import { encodeVideo, videoCodecs } from './helpers/video-chunks.js'

const here = fileURLToPath(new URL('.', import.meta.url))

/** Pseudorandom, so that every part of the picture takes many bytes. */
function random(seed: number) {
  let state = seed
  return () => {
    state = (Math.imul(state, 1103515245) + 12345) >>> 0
    return (state >>> 8) / 2 ** 24
  }
}

function noise(n: number, width: number, height: number): VideoFrame {
  const next = random(n + 1)
  const data = Uint8Array.from({ length: (width * height * 3) / 2 }, () => next() * 256)
  return new VideoFrame(data, { format: 'I420', codedWidth: width, codedHeight: height, timestamp: 0 })
}

/** The picture itself, cut off at some places, and with other bytes at some places. */
function* damaged(data: Buffer, next: () => number): Generator<[string, Buffer]> {
  yield ['whole', data]
  for (let i = 0; i < 4; i++) {
    yield [`cut ${i}`, data.subarray(0, Math.floor(data.length * (0.25 + 0.7 * next())))]
    const changed = Buffer.from(data)
    for (let change = 0; change < 4; change++) {
      changed[Math.floor(data.length * (0.2 + 0.79 * next()))] = next() * 256
    }
    yield [`changed ${i}`, changed]
  }
}

test('no memory of something else shows in a damaged picture', async (t) => {
  const pictures: Record<string, unknown> = {}
  const next = random(7)
  const add = (name: string, picture: object, data: Buffer) => {
    for (const [damage, bytes] of damaged(data, next)) {
      pictures[`${name}, ${damage}`] = { ...picture, data: bytes.toString('base64') }
    }
  }
  for (const [name, codec] of Object.entries(videoCodecs)) {
    const { config, chunks } = await encodeVideo({ ...codec, width: 200, height: 136 }, 1, 0, noise)
    const data = Buffer.alloc(chunks[0].byteLength)
    chunks[0].copyTo(data)
    const description = config.description && Buffer.from(config.description as ArrayBuffer).toString('base64')
    add(name, { config: { ...config, description } }, data)
  }
  for (const [file, image] of [
    ['test.png', 'image/png'],
    ['animated.gif', 'image/gif'],
    ['jpeg/420-37x9.jpg', 'image/jpeg'],
    ['jpeg/444-progressive-33x17.jpg', 'image/jpeg'],
    ['png-webp/anim-alpha-lossy.webp', 'image/webp'],
    ['png-webp/anim-alpha-lossless.webp', 'image/webp'],
  ]) {
    add(file, { image }, readFileSync(join(here, 'fixtures', file)))
  }

  const directory = mkdtempSync(join(tmpdir(), 'webcodecs-damaged-'))
  try {
    const file = join(directory, 'pictures.json')
    writeFileSync(file, JSON.stringify(pictures))
    // glibc fills new and freed memory with a pattern that depends on this. Other systems ignore it.
    const decodeWith = (pattern: string): Record<string, string[]> =>
      JSON.parse(
        execFileSync(process.execPath, [join(here, 'helpers/damaged-media-probe.cjs'), file], {
          env: { ...process.env, MALLOC_PERTURB_: pattern },
          encoding: 'utf8',
          stdio: ['ignore', 'pipe', 'ignore'],
          timeout: 100_000,
        }),
      )
    const expected = decodeWith('0')
    for (const name of [...Object.keys(videoCodecs), 'test.png', 'animated.gif']) {
      t.is(expected[`${name}, whole`].length, 2, name)
    }
    for (const pattern of ['85', '170']) {
      t.deepEqual(decodeWith(pattern), expected)
    }
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
})
