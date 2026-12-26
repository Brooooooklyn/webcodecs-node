// Collects the source of a version of the package: this repository, and the crates of Cargo.lock.
// The source of FFmpeg and the codec libraries is the archive that build.rs names.
import assert from 'node:assert/strict'
import { glob, mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { basename, join, resolve } from 'node:path'

import { digest, exportRepository, output, pack, repository } from './common.mjs'
import { ffmpegSource, packageSource } from './links.mjs'

const [binaries, destination = 'release-source'] = process.argv.slice(2)
assert(binaries, 'Usage: node tools/source-archive/addon.mjs <directory with the *.node files> [directory]')

const commit = (await output('git', ['-C', repository, 'rev-parse', 'HEAD'])).trim()
const changed = await output('git', ['-C', repository, 'status', '--porcelain', '--untracked-files=no'])
assert.equal(changed, '', 'The binaries are built from the commit, so nothing may be changed')
const { version, name, targets } = await packageSource()
const ffmpeg = await ffmpegSource()

const work = await mkdtemp(join(tmpdir(), 'source-archive-'))
const root = join(work, name)
try {
  const project = join(root, 'webcodecs-node')
  await exportRepository(commit, project)

  // Fails if Cargo.lock does not fit Cargo.toml
  await output('cargo', ['vendor', '--locked', '--versioned-dirs', join(root, 'crates')], { cwd: project })
  const config = `
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "../crates"
`
  await writeFile(join(root, 'crates.toml'), config.trimStart())

  const files = []
  for await (const file of glob('**/*.node', { cwd: binaries })) files.push(file)
  assert.equal(files.length, targets.length, `${binaries} has not one binary for each target`)
  const list = []
  for (const file of files.sort()) {
    const path = join(binaries, file)
    // The paths of the standard library in panic messages name the commit of the compiler
    const compiler = /\/rustc\/([0-9a-f]{40})\//.exec((await readFile(path)).toString('latin1'))
    assert(compiler, `${file} does not name its compiler`)
    list.push({
      file: basename(file),
      size: (await stat(path)).size,
      sha256: await digest(path),
      rustCommit: compiler[1],
      ffmpegRelease: ffmpeg.tag,
    })
  }
  assert.equal(new Set(list.map(({ file }) => file)).size, list.length, 'A binary is there twice')
  await writeFile(join(root, 'binaries.json'), `${JSON.stringify({ version, commit, binaries: list }, null, 2)}\n`)

  const readme = await readFile(join(project, 'tools/source-archive/addon-README.md'), 'utf8')
  const values = { version, commit, ffmpegUrl: ffmpeg.url, ffmpegSha256: ffmpeg.sha256 }
  const text = Object.entries(values).reduce((text, [key, value]) => text.replaceAll(`{{${key}}}`, value), readme)
  assert(!text.includes('{{'), 'A placeholder of addon-README.md has no value')
  await writeFile(join(root, 'README.md'), text)

  await mkdir(destination, { recursive: true })
  await pack(work, name, commit, resolve(destination, `${name}.tar.gz`))
} finally {
  await rm(work, { recursive: true, force: true })
}
