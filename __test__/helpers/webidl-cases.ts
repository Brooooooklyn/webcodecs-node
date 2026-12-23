/**
 * Every member of every WebCodecs dictionary, and every argument, with every kind of value.
 *
 * `convertEverything` runs in Node.js here and, through `toString()`, in a browser. So it may only
 * use its argument and what both have. It returns, for each table and each value, the outcome.
 *
 * `fixtures/webidl-chrome.json` is `byOutcome()` of what Chrome 159 returned for
 * `convertEverything(globalThis)`.
 */

/** The values of each table by their outcome, which is shorter and easier to read. */
export function byOutcome(results: Record<string, Record<string, string>>) {
  return Object.fromEntries(
    Object.entries(results).map(([table, cells]) => {
      const values: Record<string, string[]> = {}
      for (const [value, outcome] of Object.entries(cells)) {
        ;(values[outcome] ??= []).push(value)
      }
      return [table, values]
    }),
  )
}

type Bag = Record<string, any>

export async function convertEverything(api: Bag): Promise<Record<string, Record<string, string>>> {
  const thrown = { name: 'the exception of the getter' }
  const values: Record<string, () => unknown> = {
    undefined: () => undefined,
    null: () => null,
    true: () => true,
    false: () => false,
    '0': () => 0,
    '-0.9': () => -0.9,
    '-1': () => -1,
    '1.5': () => 1.5,
    '4': () => 4,
    '2^16': () => 2 ** 16,
    '2^31': () => 2 ** 31,
    '2^32 - 1': () => 2 ** 32 - 1,
    '2^32': () => 2 ** 32,
    '2^32 + 4': () => 2 ** 32 + 4,
    '2^53 - 1': () => 2 ** 53 - 1,
    '2^53': () => 2 ** 53,
    '-2^53': () => -(2 ** 53),
    '1e300': () => 1e300,
    NaN: () => NaN,
    Infinity: () => Infinity,
    "''": () => '',
    "'4'": () => '4',
    "' 0x4 '": () => ' 0x4 ',
    "'no such value'": () => 'no such value',
    "'\\0'": () => '\0',
    '4n': () => 4n,
    'Symbol()': () => Symbol('s'),
    '{}': () => ({}),
    '[]': () => [],
    '[4]': () => [4],
    '() => 4': () => () => 4,
    'valueOf 4': () => ({ valueOf: () => 4 }),
    'valueOf throws': () => ({
      valueOf() {
        throw thrown
      },
      toString() {
        throw thrown
      },
    }),
  }

  const show = (value: unknown): string => {
    if (value === undefined || value === null || typeof value !== 'object') {
      return typeof value === 'string' ? `'${value}'` : String(value)
    }
    if (value instanceof ArrayBuffer || ArrayBuffer.isView(value)) {
      return `${value.byteLength} bytes`
    }
    if (Array.isArray(value)) {
      return `[${value.map(show).join(', ')}]`
    }
    const object = ('toJSON' in value ? (value as Bag).toJSON() : value) as Bag
    return `{${Object.keys(object)
      .sort()
      .map((key) => `${key}: ${show(object[key])}`)
      .join(', ')}}`
  }
  const outcome = async (run: () => unknown): Promise<string> => {
    try {
      return show(await run())
    } catch (error) {
      return error === thrown ? 'its exception' : `${(error as Error)?.name}`
    }
  }

  const results: Record<string, Record<string, string>> = {}

  /** Bytes in every kind of buffer. */
  const buffers = (bytes: () => Uint8Array): Record<string, () => unknown> => {
    const buffer = () => bytes().slice().buffer
    const into = <T extends ArrayBufferLike>(target: T) => {
      new Uint8Array(target).set(bytes())
      return target
    }
    const { length } = bytes()
    const detached = () => {
      const gone = buffer()
      structuredClone(gone, { transfer: [gone] })
      return gone
    }
    return {
      Uint8Array: bytes,
      ArrayBuffer: buffer,
      DataView: () => new DataView(buffer()),
      Float64Array: () => new Float64Array(buffer()),
      SharedArrayBuffer: () => into(new SharedArrayBuffer(length)),
      'view of a SharedArrayBuffer': () => new Uint8Array(into(new SharedArrayBuffer(length))),
      'detached ArrayBuffer': detached,
      'view of a detached ArrayBuffer': () => {
        const view = bytes().slice()
        structuredClone(view.buffer, { transfer: [view.buffer] })
        return view
      },
      'resizable ArrayBuffer': () => into(new (ArrayBuffer as any)(length, { maxByteLength: 999 })),
      'view of a resizable ArrayBuffer': () =>
        new Uint8Array(into(new (ArrayBuffer as any)(length, { maxByteLength: 999 }))),
    }
  }
  const transfers: Record<string, () => unknown> = {
    'an ArrayBuffer': () => [new ArrayBuffer(4)],
    'one twice': () => {
      const buffer = new ArrayBuffer(4)
      return [buffer, buffer]
    },
    'a Set': () => new Set([new ArrayBuffer(4)]),
    'a view': () => [new Uint8Array(4)],
    'a SharedArrayBuffer': () => [new SharedArrayBuffer(4)],
    'a detached one': buffers(() => new Uint8Array(8))['detached ArrayBuffer'],
    'in a list a detached one': () => [buffers(() => new Uint8Array(8))['detached ArrayBuffer']()],
  }

  /** `use` gets the dictionary with one member replaced, and says what became of it. */
  const table = async (
    dictionary: string,
    valid: () => Bag,
    members: Record<string, Record<string, () => unknown>>,
    use: (init: Bag, member: string) => unknown,
  ) => {
    for (const [member, more] of Object.entries(members)) {
      const row: Record<string, string> = {}
      for (const [name, value] of Object.entries({ ...values, ...more })) {
        row[name] = await outcome(() => use({ ...valid(), [member]: value() }, member))
      }
      row['getter throws'] = await outcome(() =>
        use(
          Object.defineProperty(valid(), member, {
            enumerable: true,
            get() {
              throw thrown
            },
          }),
          member,
        ),
      )
      results[`${dictionary}.${member}`] = row
    }
  }

  /** The members that are read, in that order. */
  const order = async (dictionary: string, valid: Bag, use: (init: any) => unknown) => {
    const read: string[] = []
    const init = new Proxy(valid, {
      get(target, member) {
        read.push(String(member))
        return target[member as string]
      },
    })
    const result = await outcome(() => use(init))
    results[`${dictionary}: the order`] = { [result]: read.join(', ') }
  }

  /** The dictionary itself. */
  const whole = async (name: string, use: (init: any) => unknown) => {
    const row: Record<string, string> = {}
    for (const [value, make] of Object.entries(values)) {
      row[value] = await outcome(() => use(make()))
    }
    results[name] = row
  }

  const members = (...names: string[]) => Object.fromEntries(names.map((name) => [name, {}]))
  const only = (...names: string[]) => Object.fromEntries(names.map((name) => [name, () => name]))

  // Codec configurations: isConfigSupported() echoes what it understood.
  const codecs: Record<string, [Bag, Record<string, Record<string, () => unknown>>]> = {
    VideoDecoder: [
      {
        codec: 'vp8',
        codedHeight: 16,
        codedWidth: 16,
        displayAspectHeight: 1,
        displayAspectWidth: 1,
      },
      {
        ...members(
          'codec',
          'codedHeight',
          'codedWidth',
          'colorSpace',
          'description',
          'displayAspectHeight',
          'displayAspectWidth',
          'flip',
          'optimizeForLatency',
          'rotation',
        ),
        description: buffers(() => new Uint8Array(8)),
        hardwareAcceleration: only('no-preference', 'prefer-software'),
        colorSpace: {
          "{primaries: 'x'}": () => ({ primaries: 'x' }),
          "{primaries: 'bt709'}": () => ({ primaries: 'bt709' }),
        },
      },
    ],
    VideoEncoder: [
      { codec: 'vp8', width: 16, height: 16, displayWidth: 16, displayHeight: 16 },
      {
        ...members(
          'bitrate',
          'codec',
          'contentHint',
          'displayHeight',
          'displayWidth',
          'framerate',
          'height',
          'scalabilityMode',
          'width',
        ),
        alpha: only('discard'),
        bitrateMode: only('constant', 'variable'),
        hardwareAcceleration: only('no-preference', 'prefer-software'),
        latencyMode: only('quality', 'realtime'),
        avc: {
          "{format: 'annexb'}": () => ({ format: 'annexb' }),
          "{format: 'x'}": () => ({ format: 'x' }),
          '{format: null}': () => ({ format: null }),
          '{format: undefined}': () => ({ format: undefined }),
        },
      },
    ],
    AudioDecoder: [
      { codec: 'opus', numberOfChannels: 2, sampleRate: 48000 },
      {
        ...members('codec', 'numberOfChannels', 'sampleRate'),
        description: buffers(() => new Uint8Array(8)),
      },
    ],
    AudioEncoder: [
      { codec: 'opus', numberOfChannels: 2, sampleRate: 48000 },
      {
        ...members('bitrate', 'codec', 'numberOfChannels', 'sampleRate'),
        bitrateMode: only('constant', 'variable'),
        opus: Object.fromEntries(
          Object.entries({
            application: ['voip', 'x', null],
            complexity: [4, 11, -1, NaN, '4', null],
            format: ['ogg', 'x', null],
            frameDuration: [10000, 10000.5, -1, NaN, '10000', null, 2 ** 53],
            packetlossperc: [4, 101, -1, NaN, '4', null],
            signal: ['music', 'x', null],
            usedtx: [1, '', null],
            useinbandfec: [1, '', null],
          }).flatMap(([member, list]) =>
            list.map((value) => [`{${member}: ${show(value)}}`, () => ({ [member]: value })]),
          ),
        ),
        aac: {
          "{format: 'adts'}": () => ({ format: 'adts' }),
          "{format: 'x'}": () => ({ format: 'x' }),
          '{format: null}': () => ({ format: null }),
        },
        flac: Object.fromEntries(
          Object.entries({
            blockSize: [0, 1024, 1024.5, -1, NaN, '1024', null, 2 ** 32],
            compressLevel: [4, 4.5, 9, -1, NaN, '4', null, 2 ** 32],
          }).flatMap(([member, list]) =>
            list.map((value) => [`{${member}: ${show(value)}}`, () => ({ [member]: value })]),
          ),
        ),
      },
    ],
  }
  const callbacks = { output() {}, error() {} }
  for (const [name, [valid, all]] of Object.entries(codecs)) {
    await table(
      `${name}.isConfigSupported()`,
      () => ({ ...valid }),
      all,
      async (config, member) => {
        // A codec string that is no string goes into the echo as one.
        const { config: echo } = await api[name].isConfigSupported(config)
        return member in echo ? echo[member] : 'not there'
      },
    )
    await table(
      `${name}.configure()`,
      () => ({ ...valid }),
      all,
      (config) => {
        const codec = new api[name](callbacks)
        try {
          codec.configure(config)
          return codec.state
        } finally {
          if (codec.state !== 'closed') codec.close()
        }
      },
    )
    await order(`${name}.isConfigSupported()`, valid, async (config) => {
      await api[name].isConfigSupported(config)
    })
    await order(`new ${name}()`, callbacks, (init) => new api[name](init).state)
    await whole(`${name}.isConfigSupported()`, async (config) => (await api[name].isConfigSupported(config)).supported)
    await whole(`${name}.configure()`, (config) => {
      const codec = new api[name](callbacks)
      try {
        codec.configure(config)
        return codec.state
      } finally {
        codec.close()
      }
    })
    await table(
      `new ${name}()`,
      () => ({ ...callbacks }),
      members('error', 'output'),
      (init) => new api[name](init).state,
    )
    await whole(`new ${name}()`, (init) => new api[name](init).state)
  }

  // Chunks
  for (const name of ['EncodedVideoChunk', 'EncodedAudioChunk']) {
    const chunk = () => ({ type: 'key', timestamp: 1, data: new Uint8Array(4) })
    await table(
      name,
      chunk,
      {
        ...members('duration', 'timestamp'),
        type: only('key', 'delta'),
        data: buffers(() => new Uint8Array(8)),
        transfer: transfers,
      },
      (init, member) => {
        const made = new api[name](init)
        return member === 'data' ? made.byteLength : made[member]
      },
    )
    await order(name, chunk(), (init) => new api[name](init).type)
    await whole(name, (init) => new api[name](init).type)
  }

  // Frames
  const pixels = () => new Uint8Array(512).fill(1)
  const i420 = () => ({
    format: 'I420',
    codedWidth: 8,
    codedHeight: 8,
    displayWidth: 8,
    displayHeight: 8,
    timestamp: 1,
  })
  const withFrame = async (use: (frame: Bag) => unknown) => {
    const frame = new api.VideoFrame(pixels(), i420())
    try {
      return await use(frame)
    } finally {
      frame.close()
    }
  }
  const attributes = (frame: Bag, member: string) => {
    const seen = member in frame ? frame[member] : frame.displayWidth
    const text = show(seen)
    frame.close()
    return text
  }
  const rects: Record<string, () => unknown> = {
    '{x: 1.5}': () => ({ x: 1.5, y: 0, width: 2, height: 2 }),
    '{x: 2, width: 2.9, height: 2.9}': () => ({ x: 2, y: 0, width: 2.9, height: 2.9 }),
    '{x: -0.5}': () => ({ x: -0.5, y: 0, width: 2, height: 2 }),
    '{x: -2}': () => ({ x: -2, y: 0, width: 2, height: 2 }),
    "{x: '2'}": () => ({ x: '2', y: 0, width: 2, height: 2 }),
    '{x: null}': () => ({ x: null, y: 0, width: 2, height: 2 }),
    '{x: undefined}': () => ({ y: 0, width: 2, height: 2 }),
    '{x: NaN}': () => ({ x: NaN, y: 0, width: 2, height: 2 }),
    '{x: Infinity}': () => ({ x: Infinity, y: 0, width: 2, height: 2 }),
    '{width: undefined}': () => ({ x: 0, y: 0, height: 2 }),
    '{width: 0.5}': () => ({ x: 0, y: 0, width: 0.5, height: 2 }),
    '{width: 2^32}': () => ({ x: 0, y: 0, width: 2 ** 32, height: 2 }),
    '{x: 2^32}': () => ({ x: 2 ** 32, y: 0, width: 2, height: 2 }),
    '{x: throws}': () => ({
      get x() {
        throw thrown
      },
    }),
  }
  const layouts = (...planes: Bag[]): Record<string, () => unknown> => ({
    valid: () => planes,
    'a Set': () => new Set(planes),
    'one plane too many': () => [...planes, planes[0]],
    'offset missing': () => [{ stride: 8 }, ...planes.slice(1)],
    'offset null': () => [{ ...planes[0], offset: null }, ...planes.slice(1)],
    'offset -1': () => [{ ...planes[0], offset: -1 }, ...planes.slice(1)],
    'offset 0.5': () => [{ ...planes[0], offset: 0.5 }, ...planes.slice(1)],
    'offset NaN': () => [{ ...planes[0], offset: NaN }, ...planes.slice(1)],
    'offset 2^32': () => [{ ...planes[0], offset: 2 ** 32 }, ...planes.slice(1)],
    "stride '8'": () => [{ ...planes[0], stride: '8' }, ...planes.slice(1)],
    'a null plane': () => [null, ...planes.slice(1)],
    'a number for a plane': () => [4, ...planes.slice(1)],
  })
  const planes = [
    { offset: 0, stride: 8 },
    { offset: 64, stride: 4 },
    { offset: 80, stride: 4 },
  ]
  const spaces: Record<string, () => unknown> = Object.fromEntries(
    Object.entries({
      primaries: ['bt709', 'smpte432', 'film', 'x', null, undefined, 4],
      transfer: ['bt709', 'pq', 'log', 'x', null, undefined, 4],
      matrix: ['bt709', 'rgb', 'bt2020-cl', 'x', null, undefined, 4],
      fullRange: [true, 1, '', 'x', null, undefined],
    }).flatMap(([member, list]) => list.map((value) => [`{${member}: ${show(value)}}`, () => ({ [member]: value })])),
  )
  const both = {
    ...members('displayHeight', 'displayWidth', 'duration', 'flip', 'rotation', 'timestamp'),
    visibleRect: rects,
  }
  await table(
    'VideoFrame(data)',
    i420,
    {
      ...both,
      ...members('codedHeight', 'codedWidth'),
      transfer: transfers,
      format: only('I420A', 'RGBA', 'RGBX'),
      colorSpace: spaces,
      layout: layouts(...planes),
    },
    (init, member) => attributes(new api.VideoFrame(pixels(), init), member),
  )
  await order('VideoFrame(data)', i420(), (init) => new api.VideoFrame(pixels(), init).format)
  await whole('VideoFrame(data)', (init) => attributes(new api.VideoFrame(pixels(), init), 'timestamp'))
  await table(
    'VideoFrame(frame)',
    () => ({ displayWidth: 8, displayHeight: 8 }),
    { ...both, alpha: only('keep', 'discard') },
    (init, member) => {
      const source = new api.VideoFrame(pixels(), { ...i420(), format: 'I420A', codedHeight: 4, duration: 7 })
      try {
        return attributes(new api.VideoFrame(source, init), member === 'alpha' ? 'format' : member)
      } finally {
        source.close()
      }
    },
  )
  await order('VideoFrame(frame)', {}, (init) => withFrame((frame) => new api.VideoFrame(frame, init).format))
  await whole('VideoFrame(frame)', (init) => {
    const source = new api.VideoFrame(pixels(), i420())
    try {
      return attributes(new api.VideoFrame(source, init), 'timestamp')
    } finally {
      source.close()
    }
  })
  await whole('VideoFrame source', (source) => new api.VideoFrame(source, i420()).format)
  for (const [name, make] of Object.entries(buffers(pixels))) {
    ;(results['VideoFrame source'] as Bag)[name] = await outcome(() => new api.VideoFrame(make(), i420()).format)
  }

  const copyMembers = {
    rect: rects,
    layout: layouts(...planes),
    format: only('I420', 'RGBA', 'NV12'),
    colorSpace: only('srgb', 'display-p3', 'rec2020'),
  }
  await table(
    'VideoFrame.copyTo()',
    () => ({}),
    copyMembers,
    (options) => withFrame((frame) => frame.copyTo(new Uint8Array(512), options)),
  )
  await table(
    'VideoFrame.allocationSize()',
    () => ({}),
    copyMembers,
    (options) => withFrame((frame) => frame.allocationSize(options)),
  )
  await order('VideoFrame.copyTo()', {}, (options) => withFrame((frame) => frame.copyTo(new Uint8Array(512), options)))
  await order('VideoFrame.copyTo().rect', { x: 0, y: 0, width: 2, height: 2 }, (rect) =>
    withFrame((frame) => frame.allocationSize({ rect })),
  )
  await order('VideoFrame.copyTo().layout', planes[0], (plane) =>
    withFrame((frame) => frame.allocationSize({ layout: [plane, planes[1], planes[2]] })),
  )
  await whole('VideoFrame.copyTo()', (options) => withFrame((frame) => frame.copyTo(new Uint8Array(512), options)))
  await whole('VideoFrame.allocationSize()', (options) => withFrame((frame) => frame.allocationSize(options)))
  await table(
    'VideoColorSpace',
    () => ({}),
    {
      primaries: only('bt709', 'smpte432'),
      transfer: only('bt709', 'pq'),
      matrix: only('bt709', 'rgb'),
      fullRange: {},
    },
    (init, member) => new api.VideoColorSpace(init)[member],
  )
  await order('VideoColorSpace', {}, (init) => new api.VideoColorSpace(init))
  await whole('VideoColorSpace', (init) => new api.VideoColorSpace(init))

  // Audio data
  const sound = () => ({
    format: 'f32-planar',
    sampleRate: 48000,
    numberOfFrames: 8,
    numberOfChannels: 2,
    timestamp: 1,
    data: new Float32Array(16),
  })
  await table(
    'AudioData',
    sound,
    {
      ...members('numberOfChannels', 'numberOfFrames', 'timestamp'),
      data: buffers(() => new Uint8Array(64)),
      transfer: transfers,
      format: only('u8', 's16', 'f32'),
      sampleRate: { '44100.5': () => 44100.5, "'48000'": () => '48000' },
    },
    (init, member) => {
      const audio = new api.AudioData(init)
      const text = show(
        member === 'data' || member === 'transfer' ? audio.allocationSize({ planeIndex: 0 }) : audio[member],
      )
      audio.close()
      return text
    },
  )
  await order('AudioData', sound(), (init) => new api.AudioData(init).format)
  await whole('AudioData', (init) => new api.AudioData(init).timestamp)
  const copyOptions = {
    ...members('frameCount', 'frameOffset', 'planeIndex'),
    format: only('u8', 's16', 'f32', 'f32-planar'),
  }
  const withSound = async (use: (audio: Bag) => unknown) => {
    const audio = new api.AudioData(sound())
    try {
      return await use(audio)
    } finally {
      audio.close()
    }
  }
  await table(
    'AudioData.allocationSize()',
    () => ({ planeIndex: 0 }),
    copyOptions,
    (options) => withSound((audio) => audio.allocationSize(options)),
  )
  await table(
    'AudioData.copyTo()',
    () => ({ planeIndex: 0 }),
    copyOptions,
    (options) => withSound((audio) => audio.copyTo(new Float32Array(16), options)),
  )
  await whole('AudioData.allocationSize()', (options) => withSound((audio) => audio.allocationSize(options)))
  await order('AudioData.copyTo()', { planeIndex: 0 }, (options) =>
    withSound((audio) => audio.copyTo(new Float32Array(16), options)),
  )
  await whole('AudioData.copyTo()', (options) => withSound((audio) => audio.copyTo(new Float32Array(16), options)))

  // encode() options
  const withEncoder = async (codec: string, use: (encoder: Bag, frame: Bag) => unknown) => {
    let failure: Error | undefined
    const encoder = new api.VideoEncoder({ output() {}, error: (error: Error) => (failure = error) })
    encoder.configure({ codec, width: 8, height: 8, bitrateMode: 'quantizer' })
    try {
      return await withFrame((frame) => use(encoder, frame))
    } finally {
      if (encoder.state !== 'closed') encoder.close()
      if (failure) results.failure = { [codec]: failure.message }
    }
  }
  const quantizers = Object.fromEntries(
    [0, 1.5, -1, 256, 65536, NaN, '4', null, undefined].map((value) => [
      `{quantizer: ${show(value)}}`,
      () => ({ quantizer: value }),
    ]),
  )
  await table(
    'VideoEncoder.encode()',
    () => ({}),
    { keyFrame: {}, avc: quantizers, vp9: quantizers, av1: quantizers, hevc: quantizers },
    (options) => withEncoder('vp8', (encoder, frame) => encoder.encode(frame, options)),
  )
  await order('VideoEncoder.encode()', {}, (options) =>
    withEncoder('vp8', (encoder, frame) => encoder.encode(frame, options)),
  )
  await whole('VideoEncoder.encode()', (options) =>
    withEncoder('vp8', (encoder, frame) => encoder.encode(frame, options)),
  )

  // Images: a 1x1 GIF
  const gif = () =>
    Uint8Array.from(atob('R0lGODlhAQABAIAAAP///wAAACH5BAAAAAAALAAAAAABAAEAAAICRAEAOw=='), (character) =>
      character.charCodeAt(0),
    )
  const image = () => ({ type: 'image/gif', data: gif() })
  await table(
    'ImageDecoder',
    () => ({ ...image(), desiredWidth: 1, desiredHeight: 1 }),
    {
      ...members('desiredHeight', 'desiredWidth', 'preferAnimation'),
      data: buffers(() => {
        const bytes = new Uint8Array(48)
        bytes.set(gif())
        return bytes
      }),
      transfer: transfers,
      type: only('image/gif', 'IMAGE/GIF'),
      colorSpaceConversion: only('none', 'default'),
    },
    (init) => new api.ImageDecoder(init).type,
  )
  await order('ImageDecoder', image(), (init) => new api.ImageDecoder(init).type)
  await whole('ImageDecoder', (init) => new api.ImageDecoder(init).type)
  await table(
    'ImageDecoder.decode()',
    () => ({}),
    members('completeFramesOnly', 'frameIndex'),
    async (options) => (await new api.ImageDecoder(image()).decode(options)).complete,
  )
  await order(
    'ImageDecoder.decode()',
    {},
    async (options) => (await new api.ImageDecoder(image()).decode(options)).complete,
  )
  await whole(
    'ImageDecoder.decode()',
    async (options) => (await new api.ImageDecoder(image()).decode(options)).complete,
  )
  await whole('ImageDecoder.isTypeSupported()', (type) => api.ImageDecoder.isTypeSupported(type))

  // Arguments that are missing or no object of the class
  const chunk = (name: string) => new api[name]({ type: 'key', timestamp: 1, data: new Uint8Array(4) })
  const small = new Uint8Array(2)
  const calls: Record<string, [() => Bag, Record<string, Record<string, () => unknown>>]> = {
    ...Object.fromEntries(
      Object.entries(codecs).map(([name, [config]]) => {
        const operation = name.endsWith('Decoder') ? 'decode' : 'encode'
        return [
          name,
          [
            () => {
              const codec = new api[name](callbacks)
              codec.configure(config)
              return codec
            },
            { [operation]: { 'an EncodedVideoChunk': () => chunk('EncodedVideoChunk') }, configure: {} },
          ],
        ]
      }),
    ),
    EncodedVideoChunk: [() => chunk('EncodedVideoChunk'), { copyTo: { 'too small': () => small } }],
    EncodedAudioChunk: [() => chunk('EncodedAudioChunk'), { copyTo: { 'too small': () => small } }],
    VideoFrame: [() => new api.VideoFrame(pixels(), i420()), { copyTo: { 'too small': () => small } }],
    AudioData: [() => new api.AudioData(sound()), { copyTo: { 'too small': () => small }, allocationSize: {} }],
  }
  const nothing: Record<string, (() => unknown) | null> = { 'no argument': null, ...values }
  for (const [name, [make, methods]] of Object.entries(calls)) {
    for (const [method, more] of Object.entries(methods)) {
      const row: Record<string, string> = {}
      for (const [label, value] of Object.entries({ ...nothing, ...more })) {
        const object = make()
        row[label] = await outcome(() => (value ? object[method](value()) : object[method]()))
        if (object.close && object.state !== 'closed') object.close()
      }
      results[`${name}.${method}(argument)`] = row
    }
  }
  const constructors: Record<string, (() => unknown)[]> = {
    EncodedVideoChunk: [],
    EncodedAudioChunk: [],
    VideoFrame: [() => pixels()],
    AudioData: [],
    ImageDecoder: [],
    VideoColorSpace: [],
    VideoDecoder: [],
    VideoEncoder: [],
    AudioDecoder: [],
    AudioEncoder: [],
  }
  for (const [name, args] of Object.entries(constructors)) {
    results[`new ${name}() without a dictionary`] = {
      'no argument': await outcome(() => typeof new api[name](...args.map((value) => value()))),
      'as a function': await outcome(() => typeof api[name](...args.map((value) => value()))),
    }
  }
  results['static methods without an argument'] = Object.fromEntries(
    await Promise.all(
      [...Object.keys(codecs).map((name) => [name, 'isConfigSupported']), ['ImageDecoder', 'isTypeSupported']].map(
        async ([name, method]) => [
          `${name}.${method}()`,
          [
            await outcome(() => api[name][method]()),
            // Rejects, does not throw
            await outcome(() => typeof api[name][method]().catch(() => {})),
          ].join(', '),
        ],
      ),
    ),
  )
  return results
}
