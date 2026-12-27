/**
 * A demuxer reads one container, from the bytes or the file it was given, and
 * opens nothing else, whatever that input says.
 */

import test from 'ava'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

import {
  type EncodedVideoChunkMetadata,
  type EncodedVideoChunk,
  ImageDecoder,
  MkvDemuxer,
  MkvMuxer,
  Mp4Demuxer,
  VideoEncoder,
  WebMDemuxer,
} from '../index.js'
import { box, demuxAll, element, findBox, replaceBox } from './helpers/containers.js'
import { generateSolidColorI420Frame, TestColors } from './helpers/index.js'

const FIXTURES = path.join(path.dirname(fileURLToPath(import.meta.url)), 'fixtures')
const MP4 = path.join(FIXTURES, 'small_buck_bunny.mp4')
// A path that ffconcat's own "safe" mode lets through, from ava's working directory
const RELATIVE_MP4 = path.relative(process.cwd(), MP4).split(path.sep).join('/')
const DEMUXERS = [Mp4Demuxer, WebMDemuxer, MkvDemuxer]

let directory: string
let webm: Buffer

test.before(async () => {
  directory = fs.mkdtempSync(path.join(os.tmpdir(), 'webcodecs-containers-'))
  webm = await makeLiveMkv()
})

test.after.always(() => {
  fs.rmSync(directory, { recursive: true, force: true })
})

/** A small VP8 file with a Segment of unknown size and no index, so tests can add elements. */
async function makeLiveMkv(): Promise<Buffer> {
  const muxer = new MkvMuxer({ live: true })
  muxer.addVideoTrack({ codec: 'vp8', width: 64, height: 64 })
  const encoder = new VideoEncoder({
    output: (chunk: EncodedVideoChunk, metadata?: EncodedVideoChunkMetadata) => muxer.addVideoChunk(chunk, metadata),
    error: (error) => {
      throw error
    },
  })
  encoder.configure({ codec: 'vp8', width: 64, height: 64, bitrate: 100_000 })
  for (let i = 0; i < 3; i++) {
    const frame = generateSolidColorI420Frame(64, 64, TestColors.red, i * 40_000)
    encoder.encode(frame, { keyFrame: i === 0 })
    frame.close()
  }
  await encoder.flush()
  encoder.close()
  const data = Buffer.from(muxer.finalize())
  muxer.close()
  return data
}

function errorOf(promise: Promise<unknown>): Promise<Error | undefined> {
  return promise.then(
    () => undefined,
    (error: Error) => error,
  )
}

// ============================================================================
// Text that names other files
// ============================================================================

const PLAYLISTS = {
  ffconcat: `ffconcat version 1.0\nfile '${RELATIVE_MP4}'\n`,
  'ffconcat with an option': `ffconcat version 1.0\nfile '${RELATIVE_MP4}'\noption safe 0\n`,
  hls: `#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXTINF:10,\n${RELATIVE_MP4}\n#EXT-X-ENDLIST\n`,
  dash: `<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011"><Period><BaseURL>${RELATIVE_MP4}</BaseURL></Period></MPD>`,
  sdp: `v=0\no=- 0 0 IN IP4 127.0.0.1\ns=x\nc=IN IP4 127.0.0.1\nt=0 0\nm=video 5004 RTP/AVP 96\na=rtpmap:96 H264/90000\n`,
}

for (const [name, text] of Object.entries(PLAYLISTS)) {
  test(`a ${name} text opens no other file`, async (t) => {
    const file = path.join(directory, `${name.replaceAll(' ', '-')}.mp4`)
    fs.writeFileSync(file, text)
    for (const Demuxer of DEMUXERS) {
      const fromBuffer = await errorOf(demuxAll(Demuxer, Buffer.from(text)))
      const what = Demuxer === Mp4Demuxer ? 'an MP4 file' : 'a Matroska or WebM file'
      t.is(fromBuffer?.message, `Failed to open buffer: The input is not ${what}`, Demuxer.name)
      const fromFile = await errorOf(demuxAll(Demuxer, file))
      t.is(fromFile?.message, `Failed to open '${file}': The input is not ${what}`, Demuxer.name)
    }
  })
}

for (const type of ['image/jxl', 'image/avif']) {
  test(`ImageDecoder: an ffconcat text as ${type} opens no other file`, async (t) => {
    const png = path.relative(process.cwd(), path.join(FIXTURES, 'test.png')).split(path.sep).join('/')
    const messages: string[] = []
    for (const name of [png, `${png}-does-not-exist`]) {
      const decoder = new ImageDecoder({ data: Buffer.from(`ffconcat version 1.0\nfile '${name}'\n`), type })
      decoder.completed.catch(() => {})
      const error = await errorOf(decoder.decode())
      messages.push(error?.message ?? 'decoded')
      decoder.close()
    }
    t.not(messages[0], 'decoded')
    t.is(messages[0], messages[1], 'the error must not tell whether the file exists')
    t.notRegex(messages[0], /png/i, 'the error must not tell what the file holds')
  })
}

test('boxes in front of or behind the meta box of an AVIF do not hide it from Mp4Demuxer', async (t) => {
  // FFmpeg would make a track of each tile, and can take for ever with those of a broken file
  const image = fs.readFileSync(path.join(FIXTURES, 'avif/grid8_420.avif'))
  const free = (count: number) => Buffer.concat(Array.from({ length: count }, () => box('free')))
  const start = image.readUInt32BE(0)
  const before = (count: number) => Buffer.concat([image.subarray(0, start), free(count), image.subarray(start)])
  const isImage = 'Failed to open buffer: The input is an AVIF or HEIF image, not an MP4 movie'
  for (const [data, message] of [
    [Buffer.concat([image, free(1000)]), isImage],
    [Buffer.concat([image, free(20_000)]), isImage],
    [before(1000), isImage],
    [before(20_000), 'Failed to open buffer: The input has more than 10000 boxes before its moov box'],
  ] as const) {
    t.is((await errorOf(demuxAll(Mp4Demuxer, data)))?.message, message)
  }
  // Movies can have many boxes in front as well
  const movie = fs.readFileSync(path.join(FIXTURES, 'h264_p3.mp4'))
  const moov = findBox(movie, 'moov')!.start
  const { video } = await demuxAll(Mp4Demuxer, movie)
  const spread = Buffer.concat([movie.subarray(0, moov), free(5000), movie.subarray(moov)])
  t.is((await demuxAll(Mp4Demuxer, spread)).video.length, video.length)
})

// ============================================================================
// References inside a real container
// ============================================================================

/** A Macintosh alias record that names `file`: QuickTime's external data reference. */
function aliasDataReference(file: string): Buffer {
  const name = Buffer.from(path.basename(file))
  const directoryName = Buffer.from(path.basename(path.dirname(file)))
  const absolute = Buffer.from(file)
  const pascal = (text: Buffer, length: number) =>
    Buffer.concat([Buffer.from([Math.min(text.length, length)]), text.subarray(0, length)], length + 1)
  const item = (type: number, text: Buffer) => {
    const header = Buffer.alloc(4)
    header.writeUInt16BE(type)
    header.writeUInt16BE(text.length, 2)
    return Buffer.concat([header, text, Buffer.alloc(text.length % 2)])
  }
  const levels = Buffer.alloc(4)
  levels.writeInt16BE(1)
  levels.writeInt16BE(1, 2)
  return box(
    'alis',
    Buffer.alloc(4), // version and flags: not in this file
    Buffer.alloc(10),
    pascal(Buffer.from('disk'), 27),
    Buffer.alloc(12),
    pascal(name, 63),
    Buffer.alloc(16),
    levels,
    Buffer.alloc(16),
    item(0, directoryName),
    item(2, absolute),
    item(18, absolute),
    Buffer.from([0xff, 0xff, 0, 0]),
  )
}

test('Mp4Demuxer: an external data reference is not followed', async (t) => {
  // The samples of the file, after `mdat` so that the box can grow
  const source = fs.readFileSync(path.join(FIXTURES, 'wpt', 'h264.mp4'))
  const mdat = findBox(source, 'mdat')!
  const moov = findBox(source, 'moov')!
  t.true(mdat.start < moov.start, 'the fixture must have mdat first')

  const secret = path.join(directory, 'secret.bin')
  fs.writeFileSync(secret, Buffer.alloc(source.length, 0x5a))
  const count = Buffer.from([0, 0, 0, 0, 0, 0, 0, 1])
  const crafted = replaceBox(source, 'moov/trak/mdia/minf/dinf/dref', box('dref', count, aliasDataReference(secret)))
  const file = path.join(directory, 'dref.mp4')
  fs.writeFileSync(file, crafted)

  t.true((await demuxAll(Mp4Demuxer, source)).video.length > 0)
  for (const input of [crafted, file]) {
    const { tracks, video, audio } = await demuxAll(Mp4Demuxer, input)
    t.true(tracks.length > 0)
    // The samples are in the other file, so there are none
    t.is(video.length + audio.length, 0)
  }
})

test('MkvDemuxer: attachments and linked segments are not opened', async (t) => {
  const text = (value: string) => Buffer.from(value)
  const attachments = element(
    0x1941a469,
    element(
      0x61a7,
      element(0x466e, text(RELATIVE_MP4)), // FileName
      element(0x4660, text('application/x-ffconcat')), // FileMimeType
      element(0x465c, text(PLAYLISTS.ffconcat)), // FileData
      element(0x46ae, Buffer.from([1])), // FileUID
    ),
  )
  const info = element(
    0x1549a966,
    element(0x2ad7b1, Buffer.from([0x0f, 0x42, 0x40])), // TimestampScale
    element(0x3cb923, Buffer.alloc(16, 1)), // PrevUUID
    element(0x3c83ab, text(RELATIVE_MP4)), // PrevFilename
    element(0x3eb923, Buffer.alloc(16, 2)), // NextUUID
    element(0x3e83bb, text(RELATIVE_MP4)), // NextFilename
  )
  // Right after the header of the Segment (4 bytes of ID, 8 of unknown size)
  const segment = webm.indexOf(Buffer.from('18538067', 'hex')) + 12
  const crafted = Buffer.concat([webm.subarray(0, segment), info, attachments, webm.subarray(segment)])

  for (const Demuxer of [MkvDemuxer, WebMDemuxer]) {
    const { tracks, video } = await demuxAll(Demuxer, crafted)
    t.deepEqual(
      tracks.map((track) => track.codec),
      ['vp8'],
    )
    t.is(video.length, 3)
  }
})

// ============================================================================
// Paths that look like FFmpeg URLs
// ============================================================================

for (const url of [
  `file:${MP4}`,
  pathToFileURL(MP4).href,
  `concat:${MP4}|${MP4}`,
  `subfile:,,start,0,end,0,,:${MP4}`,
  `cache:${MP4}`,
  `async:${MP4}`,
  `md5:${MP4}`,
  `crypto:${MP4}`,
  `crypto+file:${MP4}`,
  `data:video/mp4;base64,AAAA`,
  'pipe:0',
  'fd:0',
  'http://127.0.0.1:9/video.mp4',
  'tcp://127.0.0.1:9',
  'rtmp://127.0.0.1:9/x',
]) {
  test(`load() takes ${/^[^:]*:(\/\/)?/.exec(url)![0]} as a file name`, async (t) => {
    for (const Demuxer of DEMUXERS) {
      const error = await errorOf(demuxAll(Demuxer, url))
      const { message } = error ?? new Error('loaded')
      t.true(message.startsWith(`Failed to open '${url}': `), message)
      // Windows does not allow the colon in a name
      t.regex(message, /\(os error \d+\)/, Demuxer.name)
      let advice = ''
      if (url.includes('://')) advice = '. load() takes file names only, use loadBuffer() for downloaded data'
      if (url.startsWith('file://')) {
        advice = '. load() takes file names only, fileURLToPath() turns a file: URL into one'
      }
      t.is(message.replace(/.*\(os error \d+\)/, ''), advice)
    }
  })
}

const testOddNames = process.platform === 'win32' ? test.skip : test

testOddNames('load() opens a file whose name looks like a URL', async (t) => {
  for (const name of ['concat:a|b.mp4', 'data:video.mp4', '%d.mp4', "it's 100% \u00fc\u6f22.mp4"]) {
    const file = path.join(directory, name)
    fs.copyFileSync(MP4, file)
    const { video } = await demuxAll(Mp4Demuxer, file)
    t.true(video.length > 0, name)
  }
})

test('load() rejects a directory and a name with a NUL', async (t) => {
  for (const name of [directory, `${MP4}\0.txt`]) {
    const error = await errorOf(demuxAll(Mp4Demuxer, name))
    t.true(error?.message.startsWith(`Failed to open '${name}': `), error?.message)
  }
})

// ============================================================================
// The wrong container
// ============================================================================

test('the error names the container that was given', async (t) => {
  const mp4 = fs.readFileSync(MP4)
  const wrongMkv = await errorOf(demuxAll(Mp4Demuxer, webm))
  t.is(wrongMkv?.message, 'Failed to open buffer: The input is a Matroska or WebM file, not MP4')
  for (const Demuxer of [WebMDemuxer, MkvDemuxer]) {
    const error = await errorOf(demuxAll(Demuxer, mp4))
    t.is(error?.message, 'Failed to open buffer: The input is an MP4 file, not Matroska or WebM')
    const fromFile = await errorOf(demuxAll(Demuxer, MP4))
    t.is(fromFile?.message, `Failed to open '${MP4}': The input is an MP4 file, not Matroska or WebM`)
  }
  const files = ['sfx.mp3', 'sfx.flac', 'sfx-opus.ogg', 'sfx-pcm-s16.wav', 'h264.annexb', 'sfx.adts']
  const others = files.map((name) => fs.readFileSync(path.join(FIXTURES, 'wpt', name)))
  for (const other of [...others, Buffer.alloc(0), Buffer.alloc(100_000, 7)]) {
    for (const Demuxer of DEMUXERS) {
      const error = await errorOf(demuxAll(Demuxer, other))
      const what = Demuxer === Mp4Demuxer ? 'an MP4 file' : 'a Matroska or WebM file'
      t.is(error?.message, `Failed to open buffer: The input is not ${what}`)
    }
  }
})

test('a demuxer can load again after a refused input', async (t) => {
  const demuxer = new Mp4Demuxer({ error: (error) => t.fail(error.message) })
  await t.throwsAsync(demuxer.loadBuffer(webm))
  const missing = path.join(directory, 'missing.mp4')
  const error = await t.throwsAsync(demuxer.load(missing))
  t.true(error?.message.startsWith(`Failed to open '${missing}': `), error?.message)
  // OS error messages are localized on Windows; error 2 is ENOENT / ERROR_FILE_NOT_FOUND everywhere.
  t.true(error?.message.includes('(os error 2)'), error?.message)
  t.is(demuxer.state, 'unloaded')
  await demuxer.load(MP4)
  t.is(demuxer.state, 'ready')
  demuxer.close()
})
