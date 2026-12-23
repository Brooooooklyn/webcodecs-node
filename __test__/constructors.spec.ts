/**
 * Every exported class is constructed with `new` only, as in a browser. Node-API itself calls the
 * constructor of a native class like any function.
 */

import test from 'ava'

import * as webcodecs from '../index.js'

type Callable = (this: unknown, ...args: unknown[]) => unknown

const codecInit = { output() {}, error() {} }
const chunkInit = { type: 'key', timestamp: 0, data: new Uint8Array(1) }

/** Arguments that every class with a constructor accepts */
const constructors: Record<string, unknown[]> = {
  VideoEncoder: [codecInit],
  VideoDecoder: [codecInit],
  AudioEncoder: [codecInit],
  AudioDecoder: [codecInit],
  VideoFrame: [new Uint8Array(64), { format: 'RGBA', codedWidth: 4, codedHeight: 4, timestamp: 0 }],
  VideoColorSpace: [],
  DOMRectReadOnly: [],
  AudioData: [
    {
      format: 'f32',
      sampleRate: 48_000,
      numberOfFrames: 4,
      numberOfChannels: 1,
      timestamp: 0,
      data: new Float32Array(4),
    },
  ],
  EncodedVideoChunk: [chunkInit],
  EncodedAudioChunk: [chunkInit],
  ImageDecoder: [{ type: 'image/png', data: new Uint8Array(64) }],
  Mp4Demuxer: [{ error() {} }],
  WebMDemuxer: [{ error() {} }],
  MkvDemuxer: [{ error() {} }],
  Mp4Muxer: [],
  WebMMuxer: [],
  MkvMuxer: [],
}

/** Classes whose objects only the module makes */
const illegal = ['ImageDecodeResult', 'ImageTrack', 'ImageTrackList']

const exported = webcodecs as unknown as Record<string, unknown>

test('this file knows every exported class', (t) => {
  const isClass = (name: string) => /^[A-Z]/.test(name) && typeof exported[name] === 'function'
  const classes = Object.keys(exported).filter(isClass)
  t.deepEqual(classes.sort(), [...Object.keys(constructors), ...illegal].sort())
})

for (const [name, args] of Object.entries(constructors)) {
  test(`${name}() without new throws a TypeError`, (t) => {
    const Class = exported[name] as new (...args: unknown[]) => object
    const call = exported[name] as Callable
    const existing = new Class(...args)
    t.true(existing instanceof Class)
    class Derived extends Class {}
    t.true(new Derived(...args) instanceof Derived)
    const expected = { instanceOf: TypeError, message: `Class constructor ${name} cannot be invoked without 'new'` }
    // Twice, as the first call was once taken for a construction of its `this`.
    for (const [index, self] of [undefined, undefined, exported, {}, null, 1, existing].entries()) {
      t.throws(() => call.apply(self, args), expected, `this number ${index}`)
    }
    if ('close' in existing) (existing.close as () => void)()
  })
}

for (const name of illegal) {
  test(`${name} cannot be constructed`, (t) => {
    const Class = exported[name] as new () => object
    t.throws(() => new Class(), { instanceOf: TypeError, message: 'Illegal constructor' })
    t.throws(() => (exported[name] as Callable)(), { instanceOf: TypeError, message: 'Illegal constructor' })
  })
}
