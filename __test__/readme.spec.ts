/**
 * Runs every TypeScript example of README.md, so that they stay right.
 *
 * The examples use a few names and files that they do not make: `context` and `files` have them.
 */

import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import * as fs from 'node:fs'
import { stripTypeScriptTypes } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import test from 'ava'

import * as webcodecs from '../index.js'
import { encodeAudio, encodeVideo } from './helpers/media.js'

const modules: Record<string, () => Promise<object> | object> = {
  '@napi-rs/webcodecs': () => webcodecs,
  '@napi-rs/canvas': () => import('@napi-rs/canvas'),
  'node:fs': () => fs,
}

const root = join(import.meta.dirname, '..')
const examples = [...readFileSync(join(root, 'README.md'), 'utf8').matchAll(/^(#+ .+)$|^```typescript\n([^]*?)^```$/gm)]
  .reduce<{ title: string; code: string }[]>((found, [, heading, code]) => {
    if (heading) found.push({ title: heading.replace(/^#+ /, ''), code: '' })
    else found.push({ title: found.at(-1)!.title, code })
    return found
  }, [])
  .filter(({ code }) => code)

const directory = mkdtempSync(join(tmpdir(), 'webcodecs-readme-'))
const start = process.cwd()

test.before(async () => {
  const video = await encodeVideo({ codec: 'vp09.00.10.08' })
  const audio = await encodeAudio({ codec: 'opus' })
  const muxer = new webcodecs.WebMMuxer()
  muxer.addVideoTrack({ codec: 'vp09.00.10.08', width: 160, height: 96 })
  muxer.addAudioTrack({ codec: 'opus', sampleRate: 48000, numberOfChannels: 2 })
  for (const { chunk, metadata } of video) muxer.addVideoChunk(chunk, metadata)
  for (const { chunk, metadata } of audio) muxer.addAudioChunk(chunk, metadata)
  writeFileSync(join(directory, 'video.webm'), muxer.finalize())
  muxer.close()
  writeFileSync(join(directory, 'video.mp4'), readFileSync(join(import.meta.dirname, 'fixtures/small_buck_bunny.mp4')))
  writeFileSync(join(directory, 'image.png'), readFileSync(join(import.meta.dirname, 'fixtures/test.png')))
  writeFileSync(
    join(directory, 'animation.gif'),
    readFileSync(join(import.meta.dirname, 'fixtures/animated.gif')),
  )
  process.chdir(directory)
})

test.after.always(() => {
  process.chdir(start)
  rmSync(directory, { recursive: true })
})

for (const [index, { title, code }] of examples.entries()) {
  test.serial(`example ${index + 1}: ${title}`, async (t) => {
    const chunks = await encodeVideo({ codec: 'avc1.420028', width: 1920, height: 1080 }, { timestamps: [0, 40_000] })
    const errors: unknown[] = []
    const written: Uint8Array[] = []
    const frame = (format: 'I420' | 'RGBA', bytes: number) =>
      new webcodecs.VideoFrame(new Uint8Array(1920 * 1080 * bytes), {
        format,
        codedWidth: 1920,
        codedHeight: 1080,
        timestamp: 0,
      })
    const names: Record<string, unknown> = {
      console: { log: () => {}, error: (...values: unknown[]) => errors.push(...values) },
      load: async (name: string) => modules[name](),
      decoderConfig: chunks[0].metadata!.decoderConfig,
      chunks: chunks.map(({ chunk }) => chunk),
      encodedChunks: chunks,
      stream: { write: (data: Uint8Array) => written.push(data), end: () => {} },
      i420Data: new Uint8Array(1920 * 1080 * 1.5),
    }
    // An example that shows how to make `frame` brings its own
    if (!/const frame\b/.test(code)) names.frame = frame('I420', 1.5)

    const script = stripTypeScriptTypes(code).replace(
      /^import (\{[^}]*\}) from '([^']+)'$/gm,
      (_, bindings, name) => `const ${bindings} = await load('${name}')`,
    )
    t.notRegex(script, /^import /m)
    const AsyncFunction = (async () => {}).constructor as FunctionConstructor
    await new AsyncFunction(...Object.keys(names), script)(...Object.values(names))

    t.deepEqual(errors, [])
    if (code.includes('stream.write')) t.true(written.length > 0)
    const file = /writeFileSync\('([^']+)'/.exec(code)?.[1]
    if (file) t.true(statSync(file).size > 1000)
  })
}

test('the README has examples', (t) => t.true(examples.length >= 10))
