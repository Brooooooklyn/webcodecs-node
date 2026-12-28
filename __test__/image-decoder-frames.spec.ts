/**
 * ImageDecoder decodes the frames of an animation one at a time, when decode() asks for them, and
 * keeps a bounded number of bytes of them.
 *
 * Two AVIF fixtures were made for this file with FFmpeg's libaom-av1 encoder:
 * - anim-loop3.avif: testsrc2, 64x48, 4 frames, -loop 3
 * - anim-gop5-alpha.avif: testsrc2 with testsrc as alpha, 160x96, 15 frames, -g 5
 */

import test from 'ava'
import { execFile } from 'node:child_process'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { availableParallelism } from 'node:os'
import { dirname, extname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'

import { ImageDecoder } from '../index.js'
import { underAsan } from './helpers/asan.js'
import { bmp, gif, png, pngChunk } from './helpers/image-files.js'

const fixtures = join(dirname(fileURLToPath(import.meta.url)), 'fixtures')
const file = (name: string) => new Uint8Array(readFileSync(join(fixtures, name)))
const typeOf = (name: string) => `image/${extname(name).slice(1)}`

const failedFrame = (index: number) => ({
  name: 'EncodingError',
  message: `Failed to decode frame at index ${index}`,
})

// ============================================================================
// Memory
// ============================================================================

const SIDE = 4096
const FRAMES = 12
const WHITE_ON_BLACK = [
  [0, 0, 0],
  [255, 255, 255],
]
/** Set the interlace flag of a PNG */
function interlaced(file: Uint8Array) {
  const header = Buffer.from(file.subarray(16, 16 + 13))
  header[12] = 1
  return new Uint8Array(Buffer.concat([file.subarray(0, 8), pngChunk('IHDR', header), file.subarray(8 + 25)]))
}
const be32 = (...values: number[]) => values.flatMap((v) => [v >>> 24, (v >> 16) & 255, (v >> 8) & 255, v & 255])

/** Black; frame i makes pixel i of the first row white */
const manyFramesGif = () =>
  gif(
    SIDE,
    SIDE,
    WHITE_ON_BLACK,
    Array.from({ length: FRAMES }, (_, x) => ({ x, y: 0, width: 1, height: 1, indices: [1], dispose: 1, delay: 4 })),
  )

/** The same as an APNG of one bit per pixel */
function manyFramesPng() {
  const row = Array.from({ length: SIDE / 8 }, () => 0)
  const first = png(SIDE, SIDE, 0, 1, [[0x80, ...row.slice(1)], ...Array.from({ length: SIDE - 1 }, () => row)])
  const pixel = png(1, 1, 0, 1, [[0x80]])
  // the data of the IDAT of `pixel`, after its signature, its IHDR and the IDAT's header
  const idat = [...pixel.subarray(8 + 25 + 8, pixel.length - 12 - 4)]
  let sequence = 0
  const control = (side: number, x: number) =>
    pngChunk('fcTL', [...be32(sequence++, side, side, x, 0), 0, 1, 0, 25, 0, 0])
  const head = [pngChunk('acTL', be32(FRAMES, 0)), control(SIDE, 0)]
  const rest = Array.from({ length: FRAMES - 1 }, (_, i) => [
    control(1, i + 1),
    pngChunk('fdAT', [...be32(sequence++), ...idat]),
  ]).flat()
  return new Uint8Array(
    Buffer.concat([first.subarray(0, 8 + 25), ...head, first.subarray(8 + 25, -12), ...rest, first.subarray(-12)]),
  )
}

/** The first frame of a lossless WebP animation again and again, each time two pixels nearer to the left edge */
function manyFramesWebp() {
  const source = Buffer.from(file('png-webp/anim-vp8l-loop0.webp'))
  const [head, frame] = [source.subarray(0, 44), source.subarray(44, 44 + 8 + 0x52)]
  const frames = Array.from({ length: FRAMES }, (_, i) => {
    const copy = Buffer.from(frame)
    copy.writeUIntLE(FRAMES - i, 8, 3)
    // it blends over the canvas, and leaves it as it is
    copy[8 + 15] = 0
    return copy
  })
  const out = Buffer.concat([head, ...frames])
  out.writeUInt32LE(out.length - 8, 4)
  out.writeUIntLE(SIDE - 1, 24, 3)
  out.writeUIntLE(SIDE - 1, 27, 3)
  return new Uint8Array(out)
}

/**
 * In a process of its own: how far the peak RSS rose, in MiB, by tracks.ready, by frame 0, and by
 * all frames, one by one with close(); then some of them again. Also the first pixels of each frame.
 */
const PROBE = `
const { ImageDecoder } = require('./index.js');
(async () => {
  const [type, data] = process.argv[1].split(',');
  const start = process.resourceUsage().maxRSS;
  const grown = () => Math.round((process.resourceUsage().maxRSS - start) / 1024);
  const decoder = new ImageDecoder({ type, data: Buffer.from(data, 'base64') });
  await decoder.tracks.ready;
  const { frameCount } = decoder.tracks.selectedTrack;
  const ready = grown();
  const rowOf = async (frameIndex) => {
    const { image } = await decoder.decode({ frameIndex });
    const rect = { x: 0, y: 0, width: 64, height: 1 };
    const row = Buffer.alloc(image.allocationSize({ rect }));
    await image.copyTo(row, { rect });
    image.close();
    return row.toString('base64');
  };
  const rows = [await rowOf(0)];
  const first = grown();
  for (let i = 1; i < frameCount; i++) rows.push(await rowOf(i));
  const again = {};
  for (const i of [0, 5, 3]) again[i] = await rowOf(i);
  console.log(JSON.stringify({ ready, first, all: grown(), rows, again }));
})();`

for (const [name, type, make] of [
  ['GIF', 'image/gif', manyFramesGif],
  ['APNG', 'image/png', manyFramesPng],
  ['WebP', 'image/webp', manyFramesWebp],
] as const) {
  test(`ImageDecoder: a small ${name} with many large frames takes the memory of the frames in use`, async (t) => {
    t.timeout(110_000)
    const data = make()
    t.true(data.length < 8192, `${data.length} bytes`)
    const { stdout } = await promisify(execFile)(process.execPath, [
      '-e',
      PROBE,
      `${type},${Buffer.from(data).toString('base64')}`,
    ])
    const { ready, first, all, rows, again } = JSON.parse(stdout) as {
      ready: number
      first: number
      all: number
      rows: string[]
      again: Record<string, string>
    }
    // A frame takes 64 MiB, and all of them 768 MiB. The track comes without any.
    t.true(ready < 48, `${ready} MiB for tracks.ready`)
    t.true(first < 200, `${first} MiB for frame 0`)
    t.true(all < 250, `${all} MiB for all frames`)
    t.is(rows.length, FRAMES)
    t.is(new Set(rows).size, FRAMES, 'every frame differs from the ones before it')
    for (const [i, row] of Object.entries(again)) t.is(row, rows[Number(i)], `frame ${i} again`)
  })
}

/** In a process of its own: how far the peak RSS rose, in MiB, by many pictures at the same time */
const AT_ONCE = `
const { ImageDecoder } = require('./index.js');
const { readFileSync } = require('node:fs');
// On Linux, the other number starts with that of the parent
const peak = () => process.platform === 'linux'
  ? Number(/VmHWM:\\s*(\\d+)/.exec(readFileSync('/proc/self/status', 'latin1'))[1])
  : process.resourceUsage().maxRSS;
(async () => {
  const [count, side, base64] = process.argv.slice(1);
  const data = Buffer.from(base64, 'base64');
  const start = peak();
  const widths = await Promise.all(Array.from({ length: Number(count) }, async () => {
    const init = { type: 'image/jpeg', data, desiredWidth: Number(side), desiredHeight: Number(side) };
    const decoder = new ImageDecoder(init);
    const { image } = await decoder.decode();
    const { codedWidth } = image;
    image.close();
    decoder.close();
    return codedWidth;
  }));
  console.log(JSON.stringify({ widths: [...new Set(widths)], grown: Math.round((peak() - start) / 1024) }));
})();`

test('ImageDecoder: many pictures at the same time take the memory of as many as there are cores', async (t) => {
  if (underAsan) return t.pass('it keeps freed memory')
  // A progressive JPEG takes 15 MiB while it is decoded, for the coefficients of all its blocks, and its picture in
  // an eighth of the size only half a MiB. So those that are decoded but wait for a slow JS thread do not count.
  const side = 2816
  const size = [side >> 8, side & 255]
  const blocks = (side / 8) ** 2
  const segment = (marker: number, ...data: number[]) => Buffer.from([0xff, marker, 0, data.length + 2, ...data])
  /** A Huffman table with one symbol, for the code 0 */
  const table = (id: number, symbol: number) => segment(0xc4, id, 1, ...Array<number>(15).fill(0), symbol)
  // 14 bits for 8192 blocks without coefficients
  const empty = Buffer.alloc(Math.ceil((Math.ceil(blocks / 8192) * 14) / 8))
  // A scan for each coefficient, so that the decodes last long enough to be there at the same time
  const scans = Array.from({ length: 63 }, (_, i) => [segment(0xda, 1, 1, 0, i + 1, i + 1, 0), empty])
  const data = Buffer.concat([
    Buffer.from([0xff, 0xd8]),
    segment(0xdb, 0, ...Array<number>(64).fill(1)),
    table(0, 0),
    table(0x10, 0xd0),
    segment(0xc2, 8, ...size, ...size, 1, 1, 0x11, 0),
    segment(0xda, 1, 1, 0, 0, 0, 0),
    Buffer.alloc(blocks / 8),
    ...scans.flat(),
    Buffer.from([0xff, 0xd9]),
  ])
  const count = 16 * Math.max(2, availableParallelism())
  const args = ['-e', AT_ONCE, String(count), String(side / 8), data.toString('base64')]
  // Else glibc keeps the memory of every thread that decoded, not only of those that do at the same time
  const env = { ...process.env, MALLOC_MMAP_THRESHOLD_: '131072' }
  const { stdout } = await promisify(execFile)(process.execPath, args, { env })
  const { widths, grown } = JSON.parse(stdout) as { widths: number[]; grown: number }
  t.deepEqual(widths, [side / 8])
  const limit = (count * 15) / (process.platform === 'linux' ? 4 : 2)
  t.true(grown < limit, `${grown} MiB for ${count} pictures`)
})

/** A gray AVIF of 256x256 pixels, 263 bytes: one tile whose blocks all skip */
const GRAY_AVIF = Buffer.from(
  'AAAAHGZ0eXBhdmlmAAAAAGF2aWZtaWYxbWlhZgAAANBtZXRhAAAAAAAAACFoZGxyAAAAAAAAAABwaWN0AAAAAAAAAAAAAAAAAAAAAA5waXRtAAAAAAABAAAAHmlsb2MAAAAARAAAAQABAAAAAQAAAPQAAAATAAAAI2lpbmYAAAAAAAEAAAAVaW5mZQIAAAAAAQAAYXYwMQAAAABUaXBycAAAADZpcGNvAAAAFGlzcGUAAAAAAAABAAAAAQAAAAAOcGl4aQAAAAABCAAAAAxhdjFDgR8cAAAAABZpcG1hAAAAAAAAAAEAAQMBAoMAAAAbbWRhdAoIH//AP8A/4FQyBxMgAAAA1Gg=',
  'base64',
)

function avifWith(change: (data: Buffer) => void) {
  const data = Buffer.from(GRAY_AVIF)
  change(data)
  return data
}

/** `anim-loop3.avif` with `count` samples of 1 byte in its chunk */
function avifWithSamples(count: number) {
  const data = Buffer.from(file('avif/anim-loop3.avif'))
  const at = (box: string) => data.indexOf(box) + 8
  data.writeUInt32BE(count, at('stsc') + 8)
  data.writeUInt32BE(1, at('stsz'))
  return data
}

const HUGE = `
const { ImageDecoder } = require('./index.js');
(async () => {
  const start = process.resourceUsage().maxRSS;
  const seen = [];
  for (const arg of process.argv.slice(1)) {
    const [type, data] = arg.split(',');
    const decoder = new ImageDecoder({ type, data: Buffer.from(data, 'base64') });
    const ready = await decoder.tracks.ready.then(() => 'ready', (e) => e.name);
    const decoded = await decoder.decode().then(({ image }) => 'frame', (e) => e.name);
    seen.push([ready, decoded, Math.round((process.resourceUsage().maxRSS - start) / 1024)]);
    decoder.close();
  }
  console.log(JSON.stringify(seen));
})();`

test('ImageDecoder: a small file that declares a huge image, or too many, fails before it takes the memory, like Chrome', async (t) => {
  t.timeout(110_000)
  const ispe = GRAY_AVIF.indexOf('ispe') + 8
  // the sequence header OBU: 16 bits for each side
  const sequence = GRAY_AVIF.indexOf(Buffer.from([0x0a, 8, 0x1f, 0xff, 0xc0, 0x3f, 0xc0, 0x3f, 0xe0])) + 4
  const size = (width: number, height: number) =>
    avifWith((data) => data.writeUInt32BE(height, data.writeUInt32BE(width, ispe)))
  const failed = ['ready', 'EncodingError']
  // over Chrome's limit for the size of an AVIF
  const rejected = ['InvalidStateError', 'InvalidStateError']
  const wholeFrame = { x: 0, y: 0, width: 16000, height: 16000, indices: [1] }
  // a box of the version that has 32 bits for the count of its entries, which are at `count`
  const entries = (box: string, version: number, count: number) =>
    avifWith((data) => {
      const start = data.indexOf(box) + 4
      data[start] = version
      data.writeUInt16BE(0x0fff, start + count)
    })
  // the first property of the tiles is their size: the two of the first row get another one
  const emptyTiles = Buffer.from(file('avif/grid8_420.avif'))
  for (const property of [21, 28]) emptyTiles[emptyTiles.indexOf('ipma') + property] = 2
  const cases: [string, string, Uint8Array, string[]][] = [
    ['PNG', 'image/png', png(16000, 16000, 6, 16, [[0]]), failed],
    ['interlaced PNG', 'image/png', interlaced(png(16000, 16000, 6, 16, [[0]])), failed],
    ['GIF', 'image/gif', gif(16000, 16000, WHITE_ON_BLACK, [wholeFrame]), failed],
    ['BMP', 'image/bmp', bmp(16000, 16000, 32, [], { raw: [1, 2, 3, 4] }), failed],
    ['AVIF', 'image/avif', GRAY_AVIF, ['ready', 'frame']],
    ['AVIF of 16384x16385', 'image/avif', size(16384, 16385), rejected],
    ['AVIF of 32769x1', 'image/avif', size(32769, 1), rejected],
    // over the limit for its images, which take 70 bytes each
    ['AVIF of 20000000 images', 'image/avif', avifWithSamples(20_000_000), rejected],
    ['AV1 of 65536x65536', 'image/avif', avifWith((data) => data.fill(0xff, sequence, sequence + 4)), failed],
    // FFmpeg's mov demuxer takes 2 GiB for each of these two, and never ends with the third
    ["AVIF with 2^28 'infe' boxes", 'image/avif', entries('iinf', 1, 4), rejected],
    ["AVIF with 2^28 'iloc' entries", 'image/avif', entries('iloc', 2, 6), rejected],
    ['AVIF grid with tiles of no size', 'image/avif', emptyTiles, rejected],
  ]
  const files = cases.map(([, type, data]) => `${type},${Buffer.from(data).toString('base64')}`)
  const { stdout } = await promisify(execFile)(process.execPath, ['-e', HUGE, ...files], { timeout: 100_000 })
  const seen = JSON.parse(stdout) as [string, string, number][]
  t.is(seen.length, cases.length)
  for (const [i, [ready, decoded, grown]] of seen.entries()) {
    const [name, , data, expected] = cases[i]
    t.true(data.length < 5000, name)
    t.deepEqual([ready, decoded], expected, name)
    t.true(grown < 150, `${name}: ${grown} MiB`)
  }
})

// ============================================================================
// Order
// ============================================================================

/** What copyTo() gives for frame `index`, with its times */
async function digest(decoder: ImageDecoder, index: number) {
  const { image } = await decoder.decode({ frameIndex: index })
  const bytes = new Uint8Array(image.allocationSize())
  await image.copyTo(bytes)
  const text = `${image.format} ${image.timestamp} ${image.duration} ${createHash('sha256').update(bytes).digest('hex')}`
  image.close()
  return text
}

const indices = Array.from({ length: 16 * 16 }, (_, i) => (i % 5 ? 1 + (i % 3) : 0))
/** Frames that keep, clear and restore, of different sizes, in part transparent */
const MIXED_GIF = gif(
  16,
  16,
  [
    [0, 0, 0],
    [255, 0, 0],
    [0, 255, 0],
    [0, 0, 255],
  ],
  Array.from({ length: 30 }, (_, i) => {
    const [x, y] = [(i * 5) % 11, (i * 3) % 7]
    const [width, height] = i % 9 === 0 ? [16, 16] : [16 - x - (i % 4), 16 - y - (i % 5)]
    return {
      ...(i % 9 === 0 ? { x: 0, y: 0 } : { x, y }),
      width,
      height,
      indices: indices.slice(0, width * height),
      transparent: i % 2 ? 0 : undefined,
      dispose: [1, 1, 3, 2, 0][i % 5],
      delay: 1 + i,
    }
  }),
)

test('ImageDecoder: every order of decode() calls gives the same frames', async (t) => {
  const files: [string, Uint8Array, string][] = [
    ['mixed GIF', MIXED_GIF, 'image/gif'],
    ...[
      'animated.gif',
      'png-webp/apng-blend.png',
      'png-webp/anim-mux.webp',
      'png-webp/anim-alpha-lossy.webp',
      'avif/anim-gop5-alpha.avif',
      'avif/panim8_420a.avif',
      'jxl/anim-alpha.jxl',
      'jxl/anim-boxes-loop3.jxl',
    ].map((name): [string, Uint8Array, string] => [name, file(name), typeOf(name)]),
  ]
  for (const [name, data, type] of files) {
    const decoder = new ImageDecoder({ data, type })
    await decoder.tracks.ready
    const { frameCount } = decoder.tracks.selectedTrack!
    t.true(frameCount > 1, name)
    const frames: string[] = []
    for (let i = 0; i < frameCount; i++) frames.push(await digest(decoder, i))
    decoder.close()

    const last = frameCount - 1
    const back = frames.map((_, i) => last - i)
    const jumps = frames.map((_, i) => (i * 7 + 3) % frameCount)
    for (const order of [back, [last, 0, last], jumps]) {
      const other = new ImageDecoder({ data, type })
      for (const i of order) t.is(await digest(other, i), frames[i], `${name} frame ${i} of ${order.join()}`)
      other.close()
    }
    // All calls at once, with a reset() between two rounds of them
    const other = new ImageDecoder({ data, type })
    const aborted = Promise.allSettled(back.map((i) => other.decode({ frameIndex: i })))
    await other.tracks.ready
    other.reset()
    t.deepEqual(
      await Promise.all(jumps.map((i) => digest(other, i))),
      jumps.map((i) => frames[i]),
      name,
    )
    for (const result of await aborted) {
      if (result.status === 'fulfilled') result.value.image.close()
      else t.is((result.reason as Error).name, 'AbortError', name)
    }
    other.close()
  }
})

test('ImageDecoder: the result of decode() gives the same image each time', async (t) => {
  const decoder = new ImageDecoder({ data: file('animated.gif'), type: 'image/gif' })
  const result = await decoder.decode({ frameIndex: 1 })
  t.is(result.image, result.image)
  t.deepEqual(Object.keys(result).sort(), ['complete', 'image'])
  result.image.close()
  t.is(result.image.format, null)
  decoder.close()
})

// ============================================================================
// AVIF, compared with Chrome 159
// ============================================================================

test('ImageDecoder: an AVIF sequence is animated, and repeats as its edit list says, like Chrome', async (t) => {
  for (const [name, frameCount, animated, repetitionCount] of [
    ['anim-loop3.avif', 4, true, 2],
    ['anim-gop5-alpha.avif', 15, true, Infinity],
    ['panim8_420a.avif', 3, true, Infinity],
    ['avis1_8_420.avif', 1, false, 0],
    ['a8_420.avif', 1, false, 0],
  ] as const) {
    const decoder = new ImageDecoder({ data: file(`avif/${name}`), type: 'image/avif' })
    await decoder.tracks.ready
    const track = decoder.tracks.selectedTrack!
    t.deepEqual(
      [track.frameCount, track.animated, track.repetitionCount],
      [frameCount, animated, repetitionCount],
      name,
    )
    decoder.close()
  }
})

test('ImageDecoder: an AVIF frame with bad data fails with the ones that need it, and later ones do not, like Chrome', async (t) => {
  const data = file('avif/anim-gop5-alpha.avif')
  const good = new ImageDecoder({ data, type: 'image/avif' })
  const frames = await Promise.all([0, 5, 7].map((i) => digest(good, i)))
  good.close()
  // where frame 1 is in the file: its color, and its alpha
  for (const at of [3492, 4891]) {
    const bad = data.slice().fill(255, at, at + 60)
    const decoder = new ImageDecoder({ data: bad, type: 'image/avif' })
    t.is(await digest(decoder, 0), frames[0])
    // frame 5 is a key frame
    t.is(await digest(decoder, 5), frames[1])
    t.is(await digest(decoder, 7), frames[2])
    await t.throwsAsync(decoder.decode({ frameIndex: 2 }), failedFrame(2))
    // the failure closes the decoder
    await t.throwsAsync(decoder.decode({ frameIndex: 0 }), { name: 'InvalidStateError' })
  }
})

test('ImageDecoder: an AVIF whose picture does not convert, or is cut short, closes the decoder, like Chrome', async (t) => {
  const whole = file('avif/a8_420.avif')
  for (const data of [file('avif/n400m14.avif'), whole.subarray(0, whole.length - 100)]) {
    const decoder = new ImageDecoder({ data, type: 'image/avif' })
    await decoder.tracks.ready
    await t.throwsAsync(decoder.decode(), failedFrame(0))
    t.true(decoder.closed)
  }
})

test('ImageDecoder: an AVIF on a stream waits for the data of its picture', async (t) => {
  // one picture, and a grid (which FFmpeg's demuxer reads)
  for (const name of ['a8_420.avif', 'grid8_420.avif']) {
    const data = file(`avif/${name}`)
    const whole = new ImageDecoder({ data, type: 'image/avif' })
    const expected = await digest(whole, 0)
    whole.close()
    for (let part = 1; part <= 10; part++) {
      const cut = part === 10 ? data.length - 1 : Math.floor((data.length * part) / 10)
      let controller!: ReadableStreamDefaultController<Uint8Array>
      const stream = new ReadableStream<Uint8Array>({ start: (c) => void (controller = c) })
      const decoder = new ImageDecoder({ data: stream, type: 'image/avif' })
      const frame = digest(decoder, 0)
      controller.enqueue(data.slice(0, cut))
      // time for the decoder to look at what is there
      await Promise.race([frame, new Promise((resolve) => setTimeout(resolve, 20))])
      controller.enqueue(data.slice(cut))
      controller.close()
      t.is(await frame, expected, `${name} cut at ${cut}`)
      await decoder.completed
      decoder.close()
    }
  }
})
