// Where the source of a version is published. build.rs names the FFmpeg release and the digest of
// its source archive, together with those of the libraries that are linked.
import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { join } from 'node:path'

import { repository } from './common.mjs'

const releases = 'https://github.com/Brooooooklyn/webcodecs-node/releases/download'

export async function ffmpegSource() {
  const script = await readFile(join(repository, 'build.rs'), 'utf8')
  const tag = /DEFAULT_FFMPEG_RELEASE_TAG: &str = "([^"]+)"/.exec(script)?.[1]
  assert(tag, 'build.rs names no FFmpeg release')
  const file = `${tag}-source.tar.gz`
  const sha256 = new RegExp(`"${file.replaceAll('.', '\\.')}",\\s*"([0-9a-f]{64})"`).exec(script)?.[1]
  assert(sha256, `build.rs has no digest of ${file}`)
  return { tag, file, sha256, url: `${releases}/${tag}/${file}` }
}

export async function packageSource() {
  const { version, napi } = JSON.parse(await readFile(join(repository, 'package.json'), 'utf8'))
  const name = `webcodecs-${version}-source`
  const file = `${name}.tar.gz`
  return { version, name, targets: napi.targets, file, url: `${releases}/v${version}/${file}` }
}
