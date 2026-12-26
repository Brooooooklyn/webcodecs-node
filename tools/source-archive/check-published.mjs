// Fails unless everyone can download the source of this version, and it is the right one.
import assert from 'node:assert/strict'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { digest, download } from './common.mjs'
import { ffmpegSource, packageSource } from './links.mjs'

assert(process.argv.length <= 3, 'Usage: node tools/source-archive/check-published.mjs [directory of addon.mjs]')
const [local] = process.argv.slice(2)
const sources = [await ffmpegSource()]
if (local) {
  const source = await packageSource()
  sources.push({ ...source, sha256: await digest(join(local, source.file)) })
}

const work = await mkdtemp(join(tmpdir(), 'source-archive-'))
try {
  // curl has no credentials here
  await Promise.all(sources.map(({ url, file, sha256 }) => download(url, join(work, file), { sha256 })))
  for (const { url, sha256 } of sources) console.log(`${sha256}  ${url}`)
} finally {
  await rm(work, { recursive: true, force: true })
}
