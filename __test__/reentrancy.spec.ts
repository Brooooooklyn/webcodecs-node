/**
 * JS that runs in the middle of a method may call any method of the same object: neither a lock nor
 * a half-done change of state may be in its way.
 */

import { spawnSync } from 'node:child_process'

import test from 'ava'

// CI sets WEBCODECS_LOG. The child runs without it: execFile() ends a child whose log is above 1 MiB.
const env = { ...process.env }
delete env.WEBCODECS_LOG

test('a Uint8Array constructor that was replaced before the load can use the muxer that calls it', (t) => {
  const script = `
    const Native = Uint8Array
    let within
    globalThis.Uint8Array = class extends Native {
      constructor(...args) {
        super(...args)
        const call = within
        within = undefined
        call?.()
      }
    }
    const { EncodedAudioChunk, Mp4Muxer } = require('./index.js')
    const seen = []
    for (const streaming of [undefined, { bufferCapacity: 4096 }]) {
      const file = (muxer) => (streaming ? muxer.read() : muxer.finalize())
      for (const call of [(muxer) => muxer.state, file, (muxer) => muxer.close()]) {
        const muxer = new Mp4Muxer({ fragmented: true, streaming })
        muxer.addAudioTrack({ codec: 'opus', sampleRate: 48000, numberOfChannels: 2 })
        const data = new Native(8000)
        muxer.addAudioChunk(new EncodedAudioChunk({ type: 'key', timestamp: 0, duration: 20000, data }))
        if (streaming) muxer.flush()
        let inner
        within = () => (inner = call(muxer))
        try {
          const { length } = file(muxer)
          seen.push([inner?.length > 0, length > 0])
        } catch (error) {
          seen.push([inner?.length > 0, error.message])
        }
      }
    }
    console.log(JSON.stringify(seen))
  `
  // It waited for a lock of its own thread.
  const options = { env, encoding: 'utf8', timeout: 60_000, killSignal: 'SIGKILL' } as const
  const { stdout, stderr } = spawnSync(process.execPath, ['-e', script], options)
  t.deepEqual(
    JSON.parse(stdout || 'null'),
    [
      [true, true],
      [true, 'Muxer already finalized'],
      [false, 'Muxer is closed'],
      [true, true],
      [true, true],
      [false, 'Muxer is closed'],
    ],
    stderr,
  )
})

for (const name of ['VideoEncoder', 'VideoDecoder', 'AudioEncoder', 'AudioDecoder', 'ImageDecoder', 'Mp4Demuxer']) {
  test(`${name}: every method can be called from inside every other one`, (t) => {
    const { status, signal, stdout, stderr } = spawnSync(
      process.execPath,
      ['__test__/helpers/reentrancy-probe.cjs', name],
      { env, encoding: 'utf8', timeout: 90_000, killSignal: 'SIGKILL' },
    )
    t.is(status, 0, `${signal}, the last of: ${stderr.slice(-1000)}`)
    // The rest of the methods make no promise. Bun tells async_hooks of none, so it has fewer.
    t.true(Number(stdout) > 20, stdout)
  })
}
