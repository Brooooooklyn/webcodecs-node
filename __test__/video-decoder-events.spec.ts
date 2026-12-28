/**
 * What `decodeQueueSize` shows in a dequeue event.
 */

import test from 'ava'

import { waitFor } from './helpers/index.js'
import { collectingDecoder, encodeVideo, videoCodecs } from './helpers/video-chunks.js'

/** Lets the worker go on while JS is busy. */
function block(ms: number) {
  const end = performance.now() + ms
  while (performance.now() < end) {}
}

test('decodeQueueSize does not change during a dequeue event, and is smaller in the next', async (t) => {
  const { config, chunks } = await encodeVideo(videoCodecs.vp8, 12)
  const { decoder, errors, close } = collectingDecoder()
  const sizes: number[] = []
  decoder.ondequeue = () => {
    const before = decoder.decodeQueueSize
    block(30)
    sizes.push(before, decoder.decodeQueueSize)
  }
  decoder.configure(config)
  for (const chunk of chunks) decoder.decode(chunk)
  t.is(decoder.decodeQueueSize, 12)
  await waitFor(() => sizes.at(-1) === 0, 'the event of the last decode')

  t.deepEqual(errors, [])
  const seen = sizes.filter((_, i) => i % 2 === 0)
  t.deepEqual(
    sizes.filter((_, i) => i % 2 === 1),
    seen,
  )
  t.deepEqual(
    seen,
    [...new Set(seen)].toSorted((a, b) => b - a),
  )
  close()
})

test('decodeQueueSize follows what a dequeue listener does', async (t) => {
  const { config, chunks } = await encodeVideo(videoCodecs.vp8, 4)
  const { decoder, errors, close } = collectingDecoder()
  const steps = new Promise<number[]>((resolve) => {
    decoder.addEventListener(
      'dequeue',
      () => {
        const sizes = [decoder.decodeQueueSize]
        decoder.decode(chunks[0])
        sizes.push(decoder.decodeQueueSize)
        decoder.reset()
        sizes.push(decoder.decodeQueueSize)
        decoder.configure(config)
        decoder.decode(chunks[0])
        sizes.push(decoder.decodeQueueSize)
        resolve(sizes)
      },
      { once: true },
    )
  })
  decoder.configure(config)
  for (const chunk of chunks) decoder.decode(chunk)

  const [first, ...rest] = await steps
  t.true(first < 4)
  t.deepEqual(rest, [first + 1, 0, 1])
  await decoder.flush()
  t.is(decoder.decodeQueueSize, 0)
  t.deepEqual(errors, [])
  close()
})
