// The notices of every crate that is linked into the addon, for all targets. tools/package-licenses.mjs
// puts them into the packages as licenses/rust-crates.txt. As a program, this prints them.
import assert from 'node:assert/strict'
import { execFile } from 'node:child_process'
import { readFile, readdir } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'

const root = fileURLToPath(new URL('..', import.meta.url))
const { napi } = JSON.parse(await readFile(join(root, 'package.json'), 'utf8'))

// These crates have no file with their license, but their repository has one
const missing = { 'https://github.com/napi-rs/napi-rs': 'napi-rs-LICENSE.txt' }

/** The crates that are linked for a target: no build scripts, tests or procedural macros. */
async function linkedCrates(target) {
  const args = ['metadata', '--locked', '--format-version', '1', '--filter-platform', target]
  const { stdout } = await promisify(execFile)('cargo', args, { cwd: root, maxBuffer: 1 << 28 })
  const { packages, resolve } = JSON.parse(stdout)
  const packageOf = new Map(packages.map((entry) => [entry.id, entry]))
  const nodeOf = new Map(resolve.nodes.map((node) => [node.id, node]))
  const found = new Map()
  const visit = (id) => {
    const crate = packageOf.get(id)
    if (found.has(id) || crate.targets.some(({ kind }) => kind.includes('proc-macro'))) return
    found.set(id, crate)
    for (const { pkg, dep_kinds } of nodeOf.get(id).deps) {
      if (dep_kinds.some(({ kind }) => kind === null)) visit(pkg)
    }
  }
  visit(resolve.root)
  // Those of this repository are under its own license
  return [...found.values()].filter(({ source }) => source)
}

const noticePrefixes = ['license', 'licence', 'copying', 'copyright', 'notice', 'unlicense']

function isNoticeFilename(name) {
  const lower = name.toLowerCase()
  return noticePrefixes.some((prefix) => lower.startsWith(prefix))
}

async function noticesOf(crate) {
  const directory = dirname(crate.manifest_path)
  const entries = await readdir(directory, { withFileTypes: true })
  const names = entries.filter((entry) => entry.isFile() && isNoticeFilename(entry.name)).map((entry) => entry.name)
  const paths = names.sort((a, b) => (a < b ? -1 : 1)).map((name) => join(directory, name))
  if (paths.length === 0) {
    assert(
      missing[crate.repository],
      `${crate.name} has no file with its license. Add it to licenses/ and to this script`,
    )
    paths.push(join(root, 'licenses', missing[crate.repository]))
  }
  const files = paths.map((path) => readFile(path, 'utf8'))
  return (await Promise.all(files)).map((text) => text.replaceAll('\r\n', '\n').trim())
}

export async function rustNotices() {
  const crates = new Map()
  for (const list of await Promise.all(napi.targets.map(linkedCrates))) {
    for (const crate of list) crates.set(`${crate.name} ${crate.version}`, crate)
  }

  // Many crates share a text, which is there once
  const texts = new Map()
  for (const [name, crate] of [...crates].sort(([a], [b]) => (a < b ? -1 : 1))) {
    for (const text of await noticesOf(crate)) texts.set(text, [...(texts.get(text) ?? []), name])
  }

  const line = '='.repeat(80)
  const list = [...crates].map(([name, { license }]) => `${name}: ${license}`).sort()
  const about =
    'The crates that are linked into the native addons of @napi-rs/webcodecs. Not every target has all of them.'
  const sections = [
    `${about}\n\n${list.join('\n')}`,
    ...[...texts].map(([text, names]) => `${names.join(', ')}\n${'-'.repeat(80)}\n\n${text}`),
  ]
  return `${sections.join(`\n\n${line}\n`)}\n`
}

if (process.argv[1] === fileURLToPath(import.meta.url)) process.stdout.write(await rustNotices())
