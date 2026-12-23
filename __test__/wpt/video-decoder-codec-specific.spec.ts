/**
 * VideoDecoder Codec-Specific Tests (WPT)
 *
 * Every test of these files, with every assertion:
 * - https://github.com/web-platform-tests/wpt/blob/master/webcodecs/videoDecoder-codec-specific.https.any.js
 * - https://github.com/web-platform-tests/wpt/blob/master/webcodecs/videoDecoder-codec-specific-orientation.https.any.js
 * - https://github.com/web-platform-tests/wpt/blob/master/webcodecs/videoDecoder-h264-sei.https.any.js
 * - https://github.com/web-platform-tests/wpt/blob/master/webcodecs/videoDecoder-interlaced-h264.https.any.js
 */

import test from 'ava'
import type { ExecutionContext } from 'ava'

import { EncodedVideoChunk, VideoDecoder } from '../../index.js'
import type { VideoFrame } from '../../index.js'
import { wptVideo } from '../helpers/wpt-videos.js'
import type { WptVideoName } from '../helpers/wpt-videos.js'

interface Callbacks {
  output?: (frame: VideoFrame) => void
  error?: (error: Error) => void
}

/** Like t.step(): what a callback throws fails this test only, not the process. */
function step(t: ExecutionContext, body: () => void) {
  try {
    body()
  } catch (e) {
    try {
      t.fail(String(e))
    } catch {}
  }
}

/** `callbacks` can change after the decoder is made. A call without a callback fails the test. */
function createVideoDecoder(t: ExecutionContext, callbacks: Callbacks = {}): VideoDecoder {
  const decoder = new VideoDecoder({
    output: (frame) =>
      step(t, () => {
        if (callbacks.output) callbacks.output(frame)
        else t.fail('unexpected output()')
      }),
    error: (e) =>
      step(t, () => {
        if (callbacks.error) callbacks.error(e)
        else t.fail(`unexpected error(): ${e.message}`)
      }),
  })
  t.teardown(() => {
    if (decoder.state !== 'closed') decoder.close()
  })
  return decoder
}

// A page stays open. Node ends when nothing but a decoder is at work, before the output comes.
let keepAlive: NodeJS.Timeout
test.before(() => {
  keepAlive = setInterval(() => {}, 1000)
})
test.after.always(() => clearInterval(keepAlive))

const variants: WptVideoName[] = ['av1', 'vp8', 'vp9', 'h264_avc', 'h264_annexb', 'h265_hevc', 'h265_annexb']

for (const name of variants) {
  const { config: CONFIG, data: CHUNK_DATA, chunks: CHUNKS, corruptChunk } = wptVideo(name)
  // One at a time, like the promise_test()s of a page.
  const wpt = (title: string, body: (t: ExecutionContext) => Promise<void> | void) =>
    test.serial(`${name}: ${title}`, body)

  wpt('isConfigSupported()', async (t) => {
    const support = await VideoDecoder.isConfigSupported(CONFIG)
    t.true(support.supported)
  })

  wpt('isConfigSupported() with 1080p crop', async (t) => {
    const support = await VideoDecoder.isConfigSupported({
      codec: CONFIG.codec,
      codedWidth: 1920,
      codedHeight: 1088,
      displayAspectWidth: 1920,
      displayAspectHeight: 1080,
    })
    t.true(support.supported)
  })

  wpt('isConfigSupported() returns a parsed configuration', async (t) => {
    const config = {
      ...CONFIG,
      colorSpace: { primaries: 'bt709' as const },
      futureConfigFeature: 'foo',
    }
    const support = await VideoDecoder.isConfigSupported(config)
    t.true(support.supported)
    t.is(support.config.codec, config.codec)
    t.is(support.config.codedWidth, config.codedWidth)
    t.is(support.config.codedHeight, config.codedHeight)
    t.is(support.config.displayAspectWidth, config.displayAspectWidth)
    t.is(support.config.displayAspectHeight, config.displayAspectHeight)
    t.is(support.config.colorSpace?.primaries, config.colorSpace.primaries)
    t.is(support.config.colorSpace?.transfer, null)
    t.is(support.config.colorSpace?.matrix, null)
    t.is(support.config.colorSpace?.fullRange, null)
    t.false(Object.hasOwn(support.config, 'futureConfigFeature'))

    if (config.description) {
      t.not(support.config.description, config.description)
      t.deepEqual(
        new Uint8Array(support.config.description as ArrayBuffer, 0),
        new Uint8Array(config.description as ArrayBuffer, 0),
      )
    } else {
      t.false(Object.hasOwn(support.config, 'description'))
    }
  })

  wpt('invalid configs', async (t) => {
    for (const config of [
      { ...CONFIG, codedWidth: 0 },
      { ...CONFIG, displayAspectWidth: 0 },
    ]) {
      await t.throwsAsync(VideoDecoder.isConfigSupported(config), { instanceOf: TypeError })
      const decoder = createVideoDecoder(t)
      t.throws(() => decoder.configure(config), { instanceOf: TypeError })
      t.is(decoder.state, 'unconfigured')
    }
  })

  wpt('configure()', (t) => {
    const decoder = createVideoDecoder(t)
    decoder.configure(CONFIG)
    t.is(decoder.state, 'configured')
  })

  wpt('Decode a key frame', async (t) => {
    const callbacks: Callbacks = {}
    const decoder = createVideoDecoder(t, callbacks)
    decoder.configure(CONFIG)
    decoder.decode(CHUNKS[0])

    let outputs = 0
    callbacks.output = (frame) => {
      outputs++
      t.is(frame.timestamp, CHUNKS[0].timestamp)
      t.is(frame.duration, CHUNKS[0].duration)
      frame.close()
    }

    await decoder.flush()
    t.is(outputs, 1)
  })

  wpt('configure() outputs the frames of the chunks decoded before it', async (t) => {
    const timestamps: number[] = []
    const decoder = createVideoDecoder(t, {
      output: (frame) => {
        timestamps.push(frame.timestamp)
        frame.close()
      },
    })

    decoder.configure(CONFIG)
    for (const chunk of CHUNKS) decoder.decode(chunk)
    decoder.configure(CONFIG)
    await decoder.flush()

    t.deepEqual(
      timestamps.toSorted((a, b) => a - b),
      CHUNKS.map((chunk) => chunk.timestamp).toSorted((a, b) => a - b),
    )
  })

  wpt('Decode a non key frame first fails', (t) => {
    const decoder = createVideoDecoder(t)
    decoder.configure(CONFIG)
    t.is(CHUNKS[1].type, 'delta')
    t.throws(() => decoder.decode(CHUNKS[1]), { instanceOf: DOMException, name: 'DataError' })
  })

  wpt('Decode a key frame marked as delta fails', (t) => {
    const decoder = createVideoDecoder(t)
    decoder.configure(CONFIG)
    const mismarked = new EncodedVideoChunk({ type: 'delta', timestamp: 0, duration: 1, data: CHUNK_DATA[0] })
    t.throws(() => decoder.decode(mismarked), { instanceOf: DOMException, name: 'DataError' })
  })

  wpt('reset() suppresses outputs', async (t) => {
    const callbacks: Callbacks = {}
    const decoder = createVideoDecoder(t, callbacks)
    const keyChunk = (timestamp: number) => new EncodedVideoChunk({ type: 'key', timestamp, data: CHUNK_DATA[0] })

    decoder.configure(CONFIG)
    for (let i = 0; i < 16; i++) decoder.decode(keyChunk(0))
    t.true(decoder.decodeQueueSize > 0)

    // Wait for the first output, then reset the decoder.
    let outputs = 0
    await new Promise<void>((resolve) => {
      callbacks.output = (frame) => {
        outputs++
        t.is(outputs, 1)
        t.is(frame.timestamp, 0)
        frame.close()
        decoder.reset()
        t.is(decoder.decodeQueueSize, 0)
        resolve()
      }
    })

    decoder.configure(CONFIG)
    for (let i = 0; i < 4; i++) decoder.decode(keyChunk(1))

    // Expect future outputs to come from after the reset.
    callbacks.output = (frame) => {
      outputs++
      t.is(frame.timestamp, 1)
      frame.close()
    }

    await decoder.flush()
    t.is(outputs, 5)
    t.is(decoder.decodeQueueSize, 0)
  })

  wpt('unconfigured VideoDecoder operations', async (t) => {
    const decoder = createVideoDecoder(t)
    t.is(decoder.state, 'unconfigured')
    decoder.reset()
    t.is(decoder.state, 'unconfigured')
    const invalid = { instanceOf: DOMException, name: 'InvalidStateError' }
    t.throws(() => decoder.decode(CHUNKS[0]), invalid)
    await t.throwsAsync(decoder.flush(), invalid)
  })

  wpt('closed VideoDecoder operations', async (t) => {
    const decoder = createVideoDecoder(t)
    decoder.close()
    t.is(decoder.state, 'closed')
    const invalid = { instanceOf: DOMException, name: 'InvalidStateError' }
    t.throws(() => decoder.configure(CONFIG), invalid)
    t.throws(() => decoder.reset(), invalid)
    t.throws(() => decoder.close(), invalid)
    t.throws(() => decoder.decode(CHUNKS[0]), invalid)
    await t.throwsAsync(decoder.flush(), invalid)
  })

  for (const [title, badChunk] of [
    ['Decode empty frame', () => new EncodedVideoChunk({ type: 'key', timestamp: 1, data: new ArrayBuffer(0) })],
    ['Decode corrupt frame', () => corruptChunk(2)],
  ] as const) {
    wpt(title, async (t) => {
      const errors: Error[] = []
      let outputs = 0
      const decoder = createVideoDecoder(t, {
        output: (frame) => {
          outputs++
          frame.close()
        },
        error: (e) => errors.push(e),
      })
      decoder.configure(CONFIG)
      decoder.decode(CHUNKS[0]) // Decode keyframe first.
      decoder.decode(badChunk())

      let errorsBeforeFlush: number | undefined
      const flushed = decoder.flush().catch((e) => {
        errorsBeforeFlush = errors.length
        throw e
      })
      await t.throwsAsync(flushed, { instanceOf: DOMException, name: 'EncodingError' })
      t.is(errorsBeforeFlush, 1, 'error() runs before flush() rejects')

      t.true(outputs <= 1)
      t.true(errors[0] instanceof DOMException)
      t.is(errors[0].name, 'EncodingError')
      t.is(decoder.state, 'closed')
    })
  }

  wpt('Close while decoding corrupt frame', async (t) => {
    const decoder = createVideoDecoder(t)
    decoder.configure(CONFIG)
    decoder.decode(CHUNKS[0]) // Decode keyframe first.
    decoder.decode(corruptChunk(1))

    // Neither output() nor error() is called.
    const flushDone = decoder.flush()
    decoder.close()
    await t.throwsAsync(flushDone, { instanceOf: DOMException, name: 'AbortError' })
  })

  wpt('decoding after flush', async (t) => {
    let outputs = 0
    const decoder = createVideoDecoder(t, {
      output: (frame) => {
        outputs++
        frame.close()
      },
    })
    decoder.configure(CONFIG)
    decoder.decode(CHUNKS[0])
    await decoder.flush()
    t.is(outputs, 1)

    decoder.decode(CHUNKS[0])
    await decoder.flush()
    t.is(outputs, 2)
  })

  wpt('decoding with negative timestamp', async (t) => {
    let outputs = 0
    const decoder = createVideoDecoder(t, {
      output: (frame) => {
        outputs++
        t.is(frame.timestamp, -42)
        frame.close()
      },
    })
    decoder.configure(CONFIG)
    decoder.decode(new EncodedVideoChunk({ type: 'key', timestamp: -42, data: CHUNK_DATA[0] }))
    await decoder.flush()
    t.is(outputs, 1)
  })

  wpt('reset during flush', async (t) => {
    const callbacks: Callbacks = {}
    const decoder = createVideoDecoder(t, callbacks)
    decoder.configure(CONFIG)
    decoder.decode(CHUNKS[0])
    decoder.decode(CHUNKS[1])
    const flushDone = decoder.flush()
    const rejected = t.throwsAsync(flushDone, { instanceOf: DOMException, name: 'AbortError' })

    // Wait for the first output, then reset.
    let outputs = 0
    await new Promise<void>((resolve) => {
      callbacks.output = (frame) => {
        outputs++
        t.is(outputs, 1)
        decoder.reset()
        frame.close()
        resolve()
      }
    })

    await rejected
    t.is(outputs, 1)
  })

  wpt('new flush after reset in a flush callback', async (t) => {
    const callbacks: Callbacks = {}
    const decoder = createVideoDecoder(t, callbacks)
    decoder.configure(CONFIG)
    decoder.decode(CHUNKS[0])
    const rejected = t.throwsAsync(decoder.flush(), { instanceOf: DOMException, name: 'AbortError' })

    let outputs = 0
    // An array: a promise as the result would be awaited here.
    const [flushDoneInCallback] = await new Promise<Promise<void>[]>((resolve) => {
      callbacks.output = (frame) => {
        decoder.reset()
        frame.close()

        callbacks.output = (frame) => {
          outputs++
          frame.close()
        }
        decoder.configure(CONFIG)
        decoder.decode(CHUNKS[0])
        resolve([decoder.flush()])
      }
    })

    await rejected
    await flushDoneInCallback
    t.is(outputs, 1)
  })

  wpt('decoding a corrupt frame after reset in a flush callback', async (t) => {
    const callbacks: Callbacks = { error: () => {} }
    const decoder = createVideoDecoder(t, callbacks)
    decoder.configure(CONFIG)
    decoder.decode(CHUNKS[0])
    const rejected = t.throwsAsync(decoder.flush(), { instanceOf: DOMException, name: 'AbortError' })

    await new Promise<void>((resolve, reject) => {
      callbacks.output = (frame) => {
        decoder.reset()
        frame.close()

        callbacks.output = (frame) => frame.close()
        decoder.configure(CONFIG)
        decoder.decode(CHUNKS[0])
        decoder.decode(corruptChunk(1))
        t.throwsAsync(decoder.flush(), { instanceOf: DOMException, name: 'EncodingError' }).then(
          () => resolve(),
          reject,
        )
      }
    })
    await rejected
  })

  wpt('low-latency decoding', async (t) => {
    const callbacks: Callbacks = {}
    const decoder = createVideoDecoder(t, callbacks)
    decoder.configure({ ...CONFIG, optimizeForLatency: true })
    decoder.decode(CHUNKS[0])

    // The frame should be output without flushing.
    await new Promise<void>((resolve) => {
      callbacks.output = (frame) => {
        frame.close()
        resolve()
      }
    })
    t.pass()
  })

  wpt('decodeQueueSize', async (t) => {
    const decoder = createVideoDecoder(t, { output: (frame) => frame.close() })
    t.is(decoder.decodeQueueSize, 0) // No decodes yet.
    decoder.configure(CONFIG)
    t.is(decoder.decodeQueueSize, 0) // Still no decodes.

    let lastDequeueSize = Infinity
    decoder.ondequeue = () =>
      step(t, () => {
        t.true(lastDequeueSize > 0, 'Dequeue event after queue empty')
        t.true(lastDequeueSize > decoder.decodeQueueSize, 'Dequeue event without decreased queue size')
        lastDequeueSize = decoder.decodeQueueSize
      })

    for (const chunk of CHUNKS) decoder.decode(chunk)
    t.true(decoder.decodeQueueSize >= 0)
    t.true(decoder.decodeQueueSize <= CHUNKS.length)

    await decoder.flush()
    // We can guarantee that all decodes are processed after a flush.
    t.is(decoder.decodeQueueSize, 0)
    // Last dequeue event should fire when the queue is empty.
    t.is(lastDequeueSize, 0)

    lastDequeueSize = Infinity
    for (const chunk of CHUNKS) decoder.decode(chunk)
    t.true(decoder.decodeQueueSize >= 0)
    decoder.reset()
    t.is(decoder.decodeQueueSize, 0)
  })

  wpt('configure, reset, configure does not stall', async (t) => {
    let outputs = 0
    const decoder = createVideoDecoder(t, {
      output: (frame) => {
        outputs++
        t.is(frame.timestamp, CHUNKS[0].timestamp)
        t.is(frame.duration, CHUNKS[0].duration)
        frame.close()
      },
    })
    decoder.configure(CONFIG)
    decoder.reset()
    decoder.configure(CONFIG)
    decoder.decode(CHUNKS[0])
    await decoder.flush()
    t.is(outputs, 1)
  })

  wpt('decoding chunks with duplicate timestamps preserves durations', async (t) => {
    const durations: Array<number | null> = []
    const decoder = createVideoDecoder(t, {
      output: (frame) => {
        t.is(frame.timestamp, 0)
        durations.push(frame.duration)
        frame.close()
      },
    })
    decoder.configure(CONFIG)
    for (const duration of [111, 222]) {
      decoder.decode(new EncodedVideoChunk({ type: 'key', timestamp: 0, duration, data: CHUNK_DATA[0] }))
    }
    await decoder.flush()
    t.deepEqual(durations, [111, 222])
  })

  wpt('isConfigSupported() with orientation', async (t) => {
    const support = await VideoDecoder.isConfigSupported({ ...CONFIG, rotation: 90, flip: true })
    t.true(support.supported)
    t.is(support.config.rotation, 90)
    t.true(support.config.flip)
  })

  wpt('Decode frames with orientation metadata', async (t) => {
    const orientations: unknown[] = []
    const decoder = createVideoDecoder(t, {
      output: (frame) => {
        orientations.push([frame.rotation, frame.flip])
        frame.close()
      },
    })
    for (const [rotation, flip] of [
      [90, true],
      [180, false],
    ] as const) {
      decoder.configure({ ...CONFIG, rotation, flip })
      decoder.decode(CHUNKS[0])
      decoder.decode(CHUNKS[1])
      await decoder.flush()
      t.deepEqual(orientations.splice(0), [
        [rotation, flip],
        [rotation, flip],
      ])
    }
  })
}

for (const name of ['h264_sei_avc', 'h264_sei_annexb'] as const) {
  test.serial(`${name}: H.264 SEI recovery point frames are treated as keyframes`, async (t) => {
    const { config, chunks } = wptVideo(name)
    let outputs = 0
    const decoder = createVideoDecoder(t, {
      output: (frame) => {
        outputs++
        t.is(frame.timestamp, chunks[5].timestamp)
        t.is(frame.duration, chunks[5].duration)
        frame.close()
      },
    })
    decoder.configure(config)
    // Frame 0 is IDR, frame 5 is SEI recovery point.
    decoder.decode(chunks[5])
    await decoder.flush()
    t.is(outputs, 1)
  })
}

test.serial('h264_interlaced_avc: decoding h.264 interlaced content', async (t) => {
  const { config, chunks } = wptVideo('h264_interlaced_avc')
  let outputs = 0
  const decoder = createVideoDecoder(t, {
    output: (frame) => {
      outputs++
      t.is(frame.timestamp, 0)
      frame.close()
    },
  })
  decoder.configure(config)
  decoder.decode(chunks[0])
  await decoder.flush()
  t.is(outputs, 1)
})

// Not in WPT, whose setup file has the video but no test for it.
test.serial('h264_444_avc: 4:4:4 comes out as I444', async (t) => {
  const { config, chunks } = wptVideo('h264_444_avc')
  const timestamps: number[] = []
  const decoder = createVideoDecoder(t, {
    output: (frame) => {
      timestamps.push(frame.timestamp)
      t.is(frame.format, 'I444')
      t.deepEqual([frame.codedWidth, frame.codedHeight], [320, 240])
      frame.close()
    },
  })
  decoder.configure(config)
  for (const chunk of chunks) decoder.decode(chunk)
  await decoder.flush()
  // It has B-frames.
  t.deepEqual(
    timestamps.toSorted((a, b) => a - b),
    chunks.map((chunk) => chunk.timestamp),
  )
})
