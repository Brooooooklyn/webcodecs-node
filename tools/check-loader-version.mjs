// The generated index.js embeds the package version in its binding version
// check, and Cargo.toml embeds it in native type tags. Fail before publishing
// if either copy does not match package.json, so a release cannot ship a loader
// or native addon with a mismatched version.
import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { join } from 'node:path'

function readCargoPackageVersion(toml) {
  let inPackage = false
  for (const rawLine of toml.split('\n')) {
    const line = rawLine.trim()
    if (!line || line.startsWith('#')) continue
    if (line.startsWith('[')) {
      if (inPackage) break
      const headerEnd = line.indexOf(']')
      if (headerEnd !== -1 && line.slice(1, headerEnd).trim() === 'package') {
        inPackage = true
      }
      continue
    }
    if (!inPackage) continue
    const eq = line.indexOf('=')
    if (eq === -1 || line.slice(0, eq).trim() !== 'version') continue
    const value = line.slice(eq + 1).trim()
    const quote = value[0]
    assert(quote === '"' || quote === "'", `Cargo.toml [package] version is not a string literal: ${line}`)
    const endQuote = value.indexOf(quote, 1)
    assert(endQuote !== -1, `Cargo.toml [package] version has an unterminated string: ${line}`)
    return value.slice(1, endQuote)
  }
  assert.fail('Cargo.toml has no [package] version entry')
}

const root = process.cwd()
const { version } = JSON.parse(await readFile(join(root, 'package.json'), 'utf8'))
const loader = await readFile(join(root, 'index.js'), 'utf8')
const embedded = [
  ...loader.matchAll(/bindingPackageVersion !== '([^']+)'/g),
  ...loader.matchAll(/version mismatch, expected (\S+) but got/g),
].map((match) => match[1])

assert(embedded.length > 0, 'index.js has no binding version check; the loader format changed')
const stale = [...new Set(embedded.filter((found) => found !== version))]
assert.deepEqual(stale, [], `index.js expects ${stale.join(', ')} but package.json is ${version}; rebuild index.js`)

const cargoVersion = readCargoPackageVersion(await readFile(join(root, 'Cargo.toml'), 'utf8'))
assert.equal(
  cargoVersion,
  version,
  `Cargo.toml [package] version is ${cargoVersion} but package.json is ${version}; sync Cargo.toml`,
)

console.log(`index.js (${embedded.length} places) and Cargo.toml match package.json (${version})`)
