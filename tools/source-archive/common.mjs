import assert from 'node:assert/strict'
import { execFile, execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { createHash } from 'node:crypto'
import { createReadStream } from 'node:fs'
import { mkdir } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'

export const repository = fileURLToPath(new URL('../..', import.meta.url))

/** Run a program, show what it prints, and fail if it fails. */
export async function run(command, args, options = {}) {
  const child = spawn(command, args, { stdio: ['ignore', 'inherit', 'inherit'], ...options })
  const [code] = await once(child, 'close')
  assert.equal(code, 0, `${command} ${args.join(' ')} failed`)
}

const execute = promisify(execFile)

/** Run a program and return what it prints. */
export async function output(command, args, options = {}) {
  const { stdout } = await execute(command, args, { encoding: 'utf8', maxBuffer: 64 << 20, ...options })
  return stdout
}

export async function digest(file, algorithm = 'sha256') {
  const hash = createHash(algorithm)
  for await (const chunk of createReadStream(file)) hash.update(chunk)
  return hash.digest('hex')
}

/** Download a file and check its digest, which `expected` holds as `{ sha256 }` or `{ sha512 }`. */
export async function download(url, file, expected) {
  await run('curl', [
    '--fail',
    '--silent',
    '--show-error',
    '--location',
    '--retry',
    '5',
    '--retry-all-errors',
    '--output',
    file,
    url,
  ])
  const algorithm = expected.sha512 ? 'sha512' : 'sha256'
  assert.equal(await digest(file, algorithm), expected[algorithm], `${url} is not the expected file`)
}

/** The tracked files of this repository at a commit, or some of them, in a new directory. */
export async function exportRepository(commit, directory, paths = []) {
  const command = ['-C', repository, 'archive', '--format=tar', commit, ...paths]
  const tar = execFileSync('git', command, { maxBuffer: 1 << 30 })
  await mkdir(directory, { recursive: true })
  execFileSync('tar', ['-x', '-C', directory], { input: tar })
}

/** Pack a directory. The same content gives the same archive. */
export async function pack(parent, name, commit, file) {
  const time = (await output('git', ['-C', repository, 'log', '-1', '--format=%ct', commit])).trim()
  // Not the user, the time and the umask of this machine
  const options = ['--sort=name', '--owner=0', '--group=0', '--numeric-owner', '--mode=u=rwX,go=rX', `--mtime=@${time}`]
  const command = 'set -o pipefail; out=$1; shift; tar "$@" | gzip -n > "$out"'
  await run('bash', ['-c', command, 'pack', file, ...options, '-c', '-C', parent, name])
  console.log(`${await digest(file)}  ${file}`)
}
