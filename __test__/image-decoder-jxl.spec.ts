/**
 * ImageDecoder for JPEG XL.
 *
 * fixtures/jxl/chrome159.json holds what Chrome 159.0.8154.112 with
 * --enable-features=JXLImageFormat gives for the files next to it (made with libjxl's encoder):
 * for each frame its format, timestamp, duration, and the first 8 bytes of the SHA-256 of its
 * pixels. Our frames with alpha are RGBA, where Chrome's are BGRA.
 *
 * FFmpeg's decoder can run for ever on data that ends early or goes on after the image. A test
 * that finds such a hang fails through ava's timeout.
 */

import test from 'ava'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import { ImageDecoder, type VideoFrame } from '../index.js'

const fixtures = join(dirname(fileURLToPath(import.meta.url)), 'fixtures', 'jxl')
const type = 'image/jxl'

type ChromeFrame = [format: string, timestamp: number, duration: number | null, sha256: string]
interface ChromeImage {
  animated: boolean
  repetitionCount: string
  frames: ChromeFrame[]
}
const chrome: Record<string, ChromeImage> = JSON.parse(readFileSync(join(fixtures, 'chrome159.json'), 'utf8')).files

const file = (name: string) => new Uint8Array(readFileSync(join(fixtures, name)))

async function describe(frame: VideoFrame): Promise<ChromeFrame> {
  const bytes = new Uint8Array(frame.allocationSize())
  await frame.copyTo(bytes)
  let { format } = frame
  if (format === 'RGBA') {
    format = 'BGRA'
    for (let i = 0; i < bytes.length; i += 4) {
      ;[bytes[i], bytes[i + 2]] = [bytes[i + 2], bytes[i]]
    }
  }
  const seen: ChromeFrame = [
    format!,
    frame.timestamp,
    frame.duration,
    createHash('sha256').update(bytes).digest('hex').slice(0, 16),
  ]
  frame.close()
  return seen
}

/** What a decode() gives: the frame as `describe`, or the error's name */
async function decode(decoder: ImageDecoder, frameIndex: number) {
  try {
    return await describe((await decoder.decode({ frameIndex })).image)
  } catch (error) {
    return (error as Error).name
  }
}

async function readAll(decoder: ImageDecoder) {
  await decoder.tracks.ready
  const { animated, repetitionCount, frameCount } = decoder.tracks.selectedTrack!
  const frames = []
  for (let i = 0; i < frameCount; i++) {
    frames.push(await decode(decoder, i))
  }
  return { animated, repetitionCount: String(repetitionCount), frames }
}

function streamOf(...chunks: Uint8Array[]) {
  return new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) {
        controller.enqueue(chunk)
      }
      controller.close()
    },
  })
}

const box = (name: string, payload: Uint8Array) => {
  const header = Buffer.alloc(8)
  header.writeUInt32BE(payload.length + 8)
  header.write(name, 4, 'latin1')
  return Buffer.concat([header, payload])
}

for (const [name, expected] of Object.entries(chrome)) {
  test(`${name}: track, frames and times are Chrome's`, async (t) => {
    const buffered = new ImageDecoder({ data: file(name), type })
    t.deepEqual(await readAll(buffered), expected)
    t.is(await decode(buffered, expected.frames.length), 'RangeError')
    buffered.close()

    const data = file(name)
    const streamed = new ImageDecoder({ data: streamOf(data.subarray(0, 300), data.subarray(300)), type })
    await streamed.completed
    t.deepEqual(await readAll(streamed), expected)
    streamed.close()
  })

  test(`${name}: frames in any order are the same`, async (t) => {
    const decoder = new ImageDecoder({ data: file(name), type })
    const last = expected.frames.length - 1
    for (const i of [last, 0, last >> 1, last, 0]) {
      t.deepEqual(await decode(decoder, i), expected.frames[i], `frame ${i}`)
    }
    decoder.close()
  })

  // It chooses between the tracks of a file, and a JPEG XL has one
  test(`${name}: preferAnimation changes nothing`, async (t) => {
    for (const preferAnimation of [false, true]) {
      const decoder = new ImageDecoder({ data: file(name), type, preferAnimation })
      t.deepEqual(await readAll(decoder), expected)
      decoder.close()
    }
  })

  // On the FFmpeg archive of today, bytes after a codestream, or a box cut short after it, made
  // the decode of a whole image run for ever.
  test(`${name}: bytes after the image change nothing`, async (t) => {
    const data = file(name)
    for (const tail of [
      Buffer.from([0]),
      Buffer.from([0, 0, 0, 32, 0x45, 0x78, 0x69, 0x66]),
      Buffer.alloc(5000, 0xff),
    ]) {
      const decoder = new ImageDecoder({ data: Buffer.concat([data, tail]), type })
      t.deepEqual(await readAll(decoder), expected, `${tail.length} bytes after it`)
      decoder.close()
    }
  })

  test(`${name}: data cut anywhere settles with a frame of the whole file or an EncodingError`, async (t) => {
    const data = file(name)
    const step = Math.ceil(data.length / 40)
    for (let length = data.length - 1; length > 0; length -= step) {
      const cut = data.subarray(0, length)
      for (const source of [cut, streamOf(cut)]) {
        const decoder = new ImageDecoder({ data: source, type })
        const seen = await decode(decoder, 0)
        if (seen !== 'EncodingError') {
          t.deepEqual(seen, expected.frames[0], `cut at ${length}`)
        }
        // Before the end of a stream, a frame that has not come is a RangeError
        await decoder.completed.catch(() => {})
        // the last frame is never whole, but for the boxes after it
        const last = await decode(decoder, expected.frames.length - 1)
        t.true(['EncodingError', 'InvalidStateError'].includes(last as string), `cut at ${length}: ${String(last)}`)
        t.true(decoder.closed)
      }
    }
  })
}

test('a stream gives the frames whose data has come', async (t) => {
  const { frames } = chrome['anim-alpha.jxl']
  const data = file('anim-alpha.jxl')
  let controller!: ReadableStreamDefaultController<Uint8Array>
  const decoder = new ImageDecoder({
    data: new ReadableStream<Uint8Array>({ start: (c) => void (controller = c) }),
    type,
  })
  const [first, last] = [decode(decoder, 0), decode(decoder, frames.length - 1)]
  controller.enqueue(data.subarray(0, data.length - 1))
  await decoder.tracks.ready
  t.deepEqual(await first, frames[0])
  controller.enqueue(data.subarray(data.length - 1))
  controller.close()
  t.deepEqual(await last, frames.at(-1))
  await decoder.completed
  decoder.close()
})

test('data that is no image settles', async (t) => {
  const container = file('anim-boxes-loop3.jxl').subarray(0, 12)
  for (const data of [
    [0xff],
    [0xff, 0x0a],
    [0],
    [0, 0, 0],
    [0xff, 0x0b, 0xff],
    [...container],
    [...container, 0, 0, 0],
    [...container, ...box('jxlc', Buffer.alloc(0))],
    [...container, ...box('jxlc', Buffer.from([0xff]))],
    [...container, ...box('jxlp', Buffer.from([0x80, 0, 0, 0, 0xff]))],
    [...container, 0, 0, 0, 1, 0x6a, 0x78, 0x6c, 0x63, 0, 0, 0, 0, 0, 0, 0, 3],
  ]) {
    const decoder = new ImageDecoder({ data: new Uint8Array(data), type })
    const decoded = decode(decoder, 0)
    await t.throwsAsync(decoder.tracks.ready, { name: 'InvalidStateError' }, data.join(' '))
    t.is(await decoded, 'EncodingError', data.join(' '))
    t.true(decoder.closed)
  }
})

test('damaged frames settle', async (t) => {
  for (const [name, { frames }] of Object.entries(chrome)) {
    for (const byte of [0, 0xff, 0x55]) {
      for (let i = 1; i < 20; i++) {
        const data = file(name)
        data.fill(byte, Math.floor((data.length * i) / 20), Math.floor((data.length * i) / 20) + 8)
        const decoder = new ImageDecoder({ data, type })
        const seen = await Promise.all(frames.map((_, index) => decode(decoder, index)))
        t.is(seen.length, frames.length)
        decoder.close()
      }
    }
  }
})

/** Decodes the first frame of each file while the process may not start another thread */
const WITHOUT_THREADS = `
const { execFileSync, spawnSync } = require('node:child_process');
const { createHash } = require('node:crypto');
const { readFileSync } = require('node:fs');
const { ImageDecoder } = require('./index.js');
const files = process.argv.slice(1).map((name) => readFileSync(name));
const decode = async (data) => {
  const decoder = new ImageDecoder({ type: 'image/jxl', data });
  const { image } = await decoder.decode();
  const bytes = Buffer.alloc(image.allocationSize());
  await image.copyTo(bytes);
  return createHash('sha256').update(bytes).digest('hex');
};
(async () => {
  // Now there is the thread that decodes
  const before = [];
  for (const data of files) before.push(await decode(data));
  try {
    execFileSync('prlimit', ['--pid', String(process.pid), '--nproc=1:1']);
    // The limit is not for root
    if (process.getuid() === 0) process.setuid(65534);
  } catch {}
  const limited = spawnSync('true').error?.code === 'EAGAIN';
  const after = [];
  for (const data of files) after.push(await decode(data));
  console.log(JSON.stringify({ limited, before, after }));
})();`

// libjxl's own threads end the process then
test('a picture needs no thread of its own', (t) => {
  const files = Object.keys(chrome).map((name) => join(fixtures, name))
  // Not leakCheckingEnv(): to look for leaks takes a thread, too
  const { WEBCODECS_LOG: _, ...env } = process.env
  const stdout = execFileSync(process.execPath, ['-e', WITHOUT_THREADS, ...files], { encoding: 'utf8', env })
  const { limited, before, after } = JSON.parse(stdout) as { limited: boolean; before: string[]; after: string[] }
  t.is(before.length, files.length)
  t.deepEqual(after, before)
  if (!limited) t.log('There is no way here to limit the threads')
})

/** The names in the table of an ELF library for the dynamic linker: what it has for others, and needs of them */
function dynamicSymbols(elf: Buffer) {
  const sections = Array.from({ length: elf.readUInt16LE(60) }, (_, i) => {
    const at = Number(elf.readBigUInt64LE(40)) + i * elf.readUInt16LE(58)
    const [offset, size] = [24, 32].map((field) => Number(elf.readBigUInt64LE(at + field)))
    return { type: elf.readUInt32LE(at + 4), link: elf.readUInt32LE(at + 40), offset, size }
  })
  // SHT_DYNSYM
  const table = sections.find(({ type }) => type === 11)!
  return Array.from({ length: table.size / 24 }, (_, i) => {
    const name = sections[table.link].offset + elf.readUInt32LE(table.offset + i * 24)
    return elf.toString('latin1', name, elf.indexOf(0, name))
  })
}

// Else those of a library that is there already come first: the system's libvips brings libjxl's
test('the threads of a picture do not come from another library', (t) => {
  const file = Object.keys(createRequire(import.meta.url).cache).find((name) => /webcodecs[^/\\]*\.node$/.test(name))!
  const addon = readFileSync(file)
  // 64-bit ELF
  if (addon.readUInt32BE(0) !== 0x7f454c46 || addon[4] !== 2) return t.pass('only for Linux')
  const names = dynamicSymbols(addon)
  t.true(names.includes('napi_register_module_v1'))
  t.deepEqual(
    names.filter((name) => /jxl/i.test(name) && !name.startsWith('webcodecs_')),
    [],
  )
})
