// Collects the source of an FFmpeg release of this repository: everything that is linked into its
// archives, at the revisions of tools/build-ffmpeg/sources.json, with our patches and build scripts.
import assert from 'node:assert/strict'
import { existsSync } from 'node:fs'
import { copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'

import { download, exportRepository, output, pack, repository, run } from './common.mjs'

const [tag, revision, destination = '.'] = process.argv.slice(2)
assert(tag && revision, 'Usage: node tools/source-archive/ffmpeg.mjs <release tag> <commit that is built> [directory]')
const commit = (await output('git', ['-C', repository, 'rev-parse', '--verify', `${revision}^{commit}`])).trim()
const pins = JSON.parse(await readFile(join(repository, 'tools/build-ffmpeg/sources.json'), 'utf8'))

const name = `${tag}-source`
const work = await mkdtemp(join(tmpdir(), 'source-archive-'))
const root = join(work, name)
const git = (directory, ...args) => run('git', ['-C', directory, ...args])

/** Check out a commit with the bytes that upstream has, whatever .gitattributes says. */
async function checkout({ repository: url, ref, commit, paths }, directory) {
  await run('git', ['init', '--quiet', directory])
  await git(directory, 'config', 'core.autocrlf', 'false')
  await writeFile(join(directory, '.git/info/attributes'), '* -text -filter -ident -working-tree-encoding\n')
  const filter = paths ? ['--filter=blob:none'] : []
  if (paths) {
    await git(directory, 'remote', 'add', 'origin', url)
    await git(directory, 'sparse-checkout', 'set', '--no-cone', ...paths.map((path) => `/${path}`))
  }
  await git(directory, 'fetch', '--quiet', '--depth=1', ...filter, paths ? 'origin' : url, ref ?? commit)
  const fetched = (await output('git', ['-C', directory, 'rev-parse', 'FETCH_HEAD^{commit}'])).trim()
  assert.equal(fetched, commit, `${url}: ${ref} is not the commit in sources.json any more`)
  await git(directory, 'checkout', '--quiet', '--detach', commit)
}

try {
  await exportRepository(commit, join(root, 'webcodecs-node'))
  // As they are now: the ones of an older commit can be incomplete
  const texts = ['LICENSE', 'LICENSES.md', 'SOURCE_DISTRIBUTION.md', 'THIRD_PARTY_NOTICES.md', 'licenses']
  await exportRepository('HEAD', join(root, 'notices'), texts)

  await mkdir(join(root, 'source'), { recursive: true })
  await mkdir(join(root, 'windows/downloads'), { recursive: true })
  const list = pins.git.filter(({ paths }) => !paths)
  const fetchSource = async (source) => {
    const directory = join(root, 'source', source.directory)
    await checkout(source, directory)
    if (!source.paths) {
      const info = join(root, 'commits', source.directory)
      await mkdir(info, { recursive: true })
      const object = ['-C', directory, 'cat-file', 'commit', source.commit]
      await writeFile(join(info, 'commit'), await output('git', object, { encoding: 'buffer' }))
      const tree = (await output('git', ['-C', directory, 'ls-tree', '-r', source.commit])).split('\n')
      const submodules = tree.filter((line) => line.startsWith('160000 '))
      await writeFile(join(info, 'submodules'), submodules.map((line) => `${line}\n`).join(''))
    }
    if (source.directory === 'aom') {
      // vcpkg makes this file itself, from the repository
      const file = join(root, 'windows/downloads', `aom-${source.commit}.tar.gz`)
      await git(directory, 'archive', source.commit, '-o', file)
    }
    await rm(join(directory, '.git'), { recursive: true })
  }

  const { lame, windows } = pins
  const fetchLame = async () => {
    await download(lame.url, join(work, 'lame.tar.gz'), lame)
    await run('tar', ['-x', '-f', join(work, 'lame.tar.gz'), '-C', join(root, 'source')])
  }

  // The ports with their patches, the scripts that they call, and the archives that they download
  const vcpkg = join(root, 'windows/vcpkg')
  const fetchPorts = async () => {
    const paths = ['LICENSE.txt', 'scripts', 'triplets', ...windows.downloads.map(({ port }) => `ports/${port}`)]
    await checkout({ ...windows.vcpkg, paths: [...paths, 'ports/aom', 'ports/vcpkg-*', 'ports/pkgconf'] }, vcpkg)
    await rm(join(vcpkg, '.git'), { recursive: true })
  }
  const fetchDownload = ({ file, url, sha512 }) => download(url, join(root, 'windows/downloads', file), { sha512 })

  const { gasPreprocessor } = windows
  const results = await Promise.allSettled([
    ...pins.git.map(fetchSource),
    ...windows.downloads.map(fetchDownload),
    fetchLame(),
    fetchPorts(),
    download(gasPreprocessor.url, join(root, 'windows/gas-preprocessor.pl'), gasPreprocessor),
  ])
  // Not Promise.all(): the others would still write while the directory is deleted
  const failures = results.filter(({ status }) => status === 'rejected').map(({ reason }) => reason)
  if (failures.length > 0) throw new AggregateError(failures, failures.map(({ message }) => message).join('\n'))

  // Windows is built from what the ports name
  const aom = pins.git.find(({ directory }) => directory === 'aom').commit
  const built = windows.downloads.map(({ port, file, sha512 }) => ({ port, file, names: sha512 }))
  for (const { port, file, names } of [...built, { port: 'aom', file: `commit ${aom}`, names: `REF ${aom}` }]) {
    const overlay = join(root, 'webcodecs-node/tools/vcpkg-overlays', port, 'portfile.cmake')
    const portfile = existsSync(overlay) ? overlay : join(vcpkg, 'ports', port, 'portfile.cmake')
    assert((await readFile(portfile, 'utf8')).includes(names), `The port ${port} does not take ${file}`)
  }

  // Prove that the archive gives the commits of upstream
  const lines = list.map(({ directory, commit, ref }) => `${directory} ${commit} ${ref ?? '-'}\n`)
  await writeFile(join(root, 'commits/list'), lines.join(''))
  await copyFile(join(repository, 'tools/source-archive/prepare-sources.sh'), join(root, 'prepare-sources.sh'))
  await run('sh', [join(root, 'prepare-sources.sh')])
  for (const { directory } of list) await rm(join(root, 'source', directory, '.git'), { recursive: true })

  // The crates that rav1e is built from
  const rav1e = join(root, 'source/rav1e')
  const config = await output('cargo', ['vendor', '--locked', '--versioned-dirs', '../rav1e-crates'], { cwd: rav1e })
  await writeFile(join(root, 'source/rav1e-crates.toml'), config)

  const readme = await readFile(join(repository, 'tools/source-archive/ffmpeg-README.md'), 'utf8')
  await writeFile(join(root, 'README.md'), readme.replaceAll('{{tag}}', tag).replaceAll('{{commit}}', commit))
  await copyFile(join(repository, 'tools/build-ffmpeg/sources.json'), join(root, 'sources.json'))
  await mkdir(destination, { recursive: true })
  await pack(work, name, commit, resolve(destination, `${name}.tar.gz`))
} finally {
  await rm(work, { recursive: true, force: true })
}
