/**
 * What a codec keeps alive. Its callbacks usually refer to the codec itself, and often to a lot
 * more, so neither may keep the other alive: not after close(), not after an error, and not when
 * JS just drops the codec.
 */

import { execFile } from 'node:child_process'
import { promisify } from 'node:util'

import test from 'ava'

import { RAV1E_DELAY, av1Encoder } from './helpers/ffmpeg-archive.js'

const execFileAsync = promisify(execFile)

// CI sets WEBCODECS_LOG. The child runs without it: execFile() ends a child whose log is above 1 MiB.
const env = { ...process.env }
delete env.WEBCODECS_LOG

/** Runs Node and resolves with the JSON it prints. */
async function runNode(...args: string[]): Promise<unknown> {
  const { stdout } = await execFileAsync(process.execPath, args, { env, timeout: 120_000 })
  return JSON.parse(stdout)
}

interface Survivors {
  codecs: number
  captured: number
  closed: boolean
  closedKeeps: number
}

for (const name of ['VideoEncoder', 'VideoDecoder', 'AudioEncoder', 'AudioDecoder']) {
  test(`${name}: the codec and what its callbacks capture are collected`, async (t) => {
    const survivors = await runNode('--expose-gc', '__test__/helpers/codec-gc-probe.cjs', name)
    const results = Object.entries(survivors as Record<string, Survivors>)
    t.is(results.length, 8)
    for (const [scenario, { codecs, captured, closed, closedKeeps }] of results) {
      t.is(codecs, 0, `${scenario}: codecs left`)
      t.is(captured, 0, `${scenario}: captured buffers left`)
      t.is(closed, /close|error/.test(scenario), `${scenario}: closed`)
      t.is(closedKeeps, 0, `${scenario}: a closed codec that is still referenced keeps the captured buffer`)
    }
  })
}

test('garbage collection does not wait for a codec that still works', async (t) => {
  // rav1e returns a frame only when it has so many later ones, and nothing here flushes.
  const frames = 8 + (av1Encoder() === 'rav1e' ? RAV1E_DELAY : 0)
  const script = `
    const { VideoEncoder, VideoFrame } = require('./index.js')
    let outputs = 0
    ;(() => {
      const encoder = new VideoEncoder({ output: () => outputs++, error: console.error })
      encoder.configure({ codec: 'av01.0.05M.08', width: 1280, height: 720, latencyMode: 'realtime' })
      for (let i = 0; i < ${frames}; i++) {
        const data = new Uint8Array(1280 * 720 * 1.5).map((_, n) => (n * (i + 3)) >> 4)
        const frame = new VideoFrame(data, { format: 'I420', codedWidth: 1280, codedHeight: 720, timestamp: i * 33333 })
        encoder.encode(frame)
        frame.close()
      }
    })()
    const turn = () => new Promise((resolve) => setImmediate(resolve))
    async function main() {
      // The queued frames reach the worker, and the codec goes out of reach.
      await turn()
      for (let i = 0; i < 3; i++) {
        global.gc()
        await turn()
      }
      let turns = 0
      while (outputs < 8) {
        await turn()
        turns++
      }
      console.log(JSON.stringify({ outputs, turns }))
    }
    main()
  `
  const { outputs, turns } = (await runNode('--expose-gc', '-e', script)) as { outputs: number; turns: number }
  t.is(outputs, 8)
  // JS runs on while the worker encodes. Had it waited for the worker, all outputs would be there.
  t.true(turns > 20, `${turns} turns of the event loop`)
})

test('an env that ends in the middle of FFmpeg calls stops its codecs', async (t) => {
  for (const args of [[], ['exit']]) {
    t.deepEqual(await runNode('__test__/helpers/codec-env-end-probe.cjs', ...args), [1, 1])
  }
})
