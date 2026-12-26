/**
 * AudioEncoder Codec-Specific Tests (WPT)
 *
 * Ported from W3C Web Platform Tests:
 * https://github.com/web-platform-tests/wpt/blob/master/webcodecs/audio-encoder-codec-specific.https.any.js
 */

import test from 'ava'

import { AudioData, AudioDecoder, AudioEncoder, EncodedAudioChunk, type AudioEncoderConfig } from '../../index.js'
import { generateSilence } from '../helpers/audio-generator.js'
import { makeAudioData } from '../helpers/wpt-utils.js'

/** Encode 10 s that are silent but for the first and last 100 ms */
async function encodeMostlySilence(config: AudioEncoderConfig): Promise<EncodedAudioChunk[]> {
  const chunks: EncodedAudioChunk[] = []
  const errors: Error[] = []
  const encoder = new AudioEncoder({
    output: (chunk) => chunks.push(chunk),
    error: (error) => errors.push(error),
  })
  encoder.configure(config)
  const { numberOfChannels, sampleRate } = config
  for (let i = 0; i < 100; i++) {
    const data =
      i === 0 || i === 99
        ? makeAudioData(i * 100_000, numberOfChannels, sampleRate, sampleRate / 10, AudioData)
        : generateSilence(sampleRate / 10, numberOfChannels, sampleRate, 'f32-planar', i * 100_000)
    encoder.encode(data)
    data.close()
  }
  await encoder.flush()
  encoder.close()
  if (errors.length > 0) throw errors[0]
  return chunks
}

const totalBytes = (chunks: EncodedAudioChunk[]) => chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0)

const OPUS = { codec: 'opus', sampleRate: 48000, numberOfChannels: 2, bitrate: 256000 }

test('AudioEncoder: the Opus DTX flag works', async (t) => {
  const normal = await encodeMostlySilence({ ...OPUS, opus: { usedtx: false } })
  const dtx = await encodeMostlySilence({ ...OPUS, opus: { usedtx: true } })
  t.true(dtx.length < normal.length / 2, `${dtx.length} chunks with DTX, ${normal.length} without`)
})

test('AudioEncoder: the Opus bitrateMode flag works', async (t) => {
  const constant = totalBytes(await encodeMostlySilence({ ...OPUS, bitrateMode: 'constant' }))
  const variable = totalBytes(await encodeMostlySilence({ ...OPUS, bitrateMode: 'variable' }))
  t.true(variable < constant / 2, `${variable} bytes variable, ${constant} constant`)
})

for (const duration of [7500, 30000, 120000]) {
  test(`AudioEncoder: Opus frame duration ${duration}`, async (t) => {
    const outputs: EncodedAudioChunk[] = []
    const errors: Error[] = []
    let decodedFrames = 0
    const decoder = new AudioDecoder({
      output: (data) => {
        decodedFrames += data.numberOfFrames
        data.close()
      },
      error: (error) => errors.push(error),
    })
    decoder.configure({ codec: 'opus', numberOfChannels: 2, sampleRate: 48000 })
    const encoder = new AudioEncoder({
      output: (chunk) => {
        outputs.push(chunk)
        decoder.decode(chunk)
      },
      error: (error) => errors.push(error),
    })
    encoder.configure({ ...OPUS, bitrateMode: 'constant', opus: { frameDuration: duration } })

    for (let i = 0; i < 100; i++) {
      const data = makeAudioData(i * 100_000, 2, 48000, 4800, AudioData)
      encoder.encode(data)
      data.close()
    }
    await encoder.flush()
    await decoder.flush()
    encoder.close()
    decoder.close()

    t.deepEqual(errors, [])
    t.deepEqual(
      outputs.filter((chunk) => chunk.duration !== duration),
      [],
    )
    t.true(outputs.length * duration >= 10_000_000)
    t.is(decodedFrames, (outputs.length * duration * 48) / 1000, 'every frame of every chunk is decoded')
  })
}

// WPT compares variable and constant AAC, and allows for one of them to be
// missing. FFmpeg's encoder cannot hold a constant rate.
test('AudioEncoder: AAC reports that it has no constant bitrate mode', async (t) => {
  const config = { codec: 'mp4a.40.2', sampleRate: 48000, numberOfChannels: 2, bitrate: 192000 } as const
  t.true((await AudioEncoder.isConfigSupported({ ...config, bitrateMode: 'variable' })).supported)
  t.false((await AudioEncoder.isConfigSupported({ ...config, bitrateMode: 'constant' })).supported)

  const errors: Error[] = []
  const encoder = new AudioEncoder({ output: () => t.fail(), error: (error) => errors.push(error) })
  encoder.configure({ ...config, bitrateMode: 'constant' })
  await t.throwsAsync(encoder.flush(), { instanceOf: DOMException, name: 'NotSupportedError' })
  t.is(errors.length, 1)
})
