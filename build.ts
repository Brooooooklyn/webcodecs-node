import { readFile, writeFile } from 'node:fs/promises'

import { NapiCli, createBuildCommand } from '@napi-rs/cli'
import { format, type FormatOptions } from 'oxfmt'

import oxfmtConfig from './.oxfmtrc.json' with { type: 'json' }

// The type tags that napi-rs gives the native objects contain the crate version. With that of the
// package, a release does not take objects of another one, whose memory layout can differ.
const { version } = JSON.parse(await readFile('package.json', 'utf-8'))
const manifest = await readFile('Cargo.toml', 'utf-8')
const updated = manifest.replace(/^version = ".*"$/m, `version = "${version}"`)
if (updated !== manifest) await writeFile('Cargo.toml', updated)

const buildCommand = createBuildCommand(process.argv.slice(2))
const cli = new NapiCli()
const buildOptions = buildCommand.getOptions()
const { task } = await cli.build(buildOptions)
const outputs = await task

for (const output of outputs) {
  if (output.kind !== 'node') {
    const { code } = await format(output.path, await readFile(output.path, 'utf-8'), oxfmtConfig as FormatOptions)
    await writeFile(output.path, code)
  }
}
