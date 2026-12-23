/**
 * Runs WPT's own `.any.js` files (../wpt/upstream) under ava: the parts of testharness.js that
 * they use, and an OffscreenCanvas made of `@napi-rs/canvas`.
 */

import test, { type ExecutionContext } from 'ava'
import { createCanvas, type Canvas } from '@napi-rs/canvas'
import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { inspect, isDeepStrictEqual } from 'node:util'
import { compileFunction } from 'node:vm'

import * as webcodecs from '../../index.js'

const upstream = join(dirname(fileURLToPath(import.meta.url)), '../wpt/upstream')

type Callback = (...args: unknown[]) => unknown

const show = (value: unknown) => inspect(value, { breakLength: Infinity })

function check(ok: boolean, what: string, description = '') {
  if (!ok) throw new Error(description ? `${description}: ${what}` : what)
}

function checkThrown(error: unknown, expected: string | (new () => Error), description?: string) {
  const isExpected =
    typeof expected === 'string'
      ? error instanceof DOMException && error.name === expected
      : (error as Error | undefined)?.constructor === expected
  const name = typeof expected === 'string' ? expected : expected.name
  check(isExpected, `expected ${name}, got ${show(error)}`, description)
}

function thrownBy(run: Callback): unknown {
  try {
    run()
  } catch (error) {
    return error
  }
  return undefined
}

const rejectionOf = (promise: Promise<unknown>) =>
  promise.then(
    () => undefined,
    (error: unknown) => error,
  )

const asserts = {
  assert_true: (actual: unknown, description?: string) =>
    check(actual === true, `expected true, got ${show(actual)}`, description),
  assert_false: (actual: unknown, description?: string) =>
    check(actual === false, `expected false, got ${show(actual)}`, description),
  assert_equals: (actual: unknown, expected: unknown, description?: string) =>
    check(Object.is(actual, expected), `expected ${show(expected)}, got ${show(actual)}`, description),
  assert_not_equals: (actual: unknown, expected: unknown, description?: string) =>
    check(!Object.is(actual, expected), `got disallowed value ${show(actual)}`, description),
  assert_object_equals: (actual: object, expected: object, description?: string) =>
    check(
      isDeepStrictEqual({ ...actual }, { ...expected }),
      `expected ${show(expected)}, got ${show(actual)}`,
      description,
    ),
  assert_array_equals: (actual: ArrayLike<unknown>, expected: ArrayLike<unknown>, description?: string) => {
    check(actual.length === expected.length, `expected length ${expected.length}, got ${actual.length}`, description)
    for (let i = 0; i < actual.length; i++) {
      check(
        Object.is(actual[i], expected[i]),
        `[${i}]: expected ${show(expected[i])}, got ${show(actual[i])}`,
        description,
      )
    }
  },
  assert_approx_equals: (actual: number, expected: number, epsilon: number, description?: string) =>
    check(Math.abs(actual - expected) <= epsilon, `expected ${expected} +/- ${epsilon}, got ${actual}`, description),
  assert_greater_than: (actual: number, expected: number, description?: string) =>
    check(actual > expected, `expected more than ${expected}, got ${actual}`, description),
  assert_greater_than_equal: (actual: number, expected: number, description?: string) =>
    check(actual >= expected, `expected at least ${expected}, got ${actual}`, description),
  assert_less_than_equal: (actual: number, expected: number, description?: string) =>
    check(actual <= expected, `expected at most ${expected}, got ${actual}`, description),
  assert_unreached: (description?: string) => check(false, 'reached unreachable code', description),
  assert_implements_optional: (condition: unknown, description?: string) =>
    check(Boolean(condition), 'optional feature is missing', description),
  assert_throws_js: (constructor: new () => Error, run: Callback, description?: string) =>
    checkThrown(thrownBy(run), constructor, description),
  assert_throws_dom: (name: string, run: Callback, description?: string) =>
    checkThrown(thrownBy(run), name, description),
  promise_rejects_js: async (
    _: unknown,
    constructor: new () => Error,
    promise: Promise<unknown>,
    description?: string,
  ) => checkThrown(await rejectionOf(promise), constructor, description),
  promise_rejects_dom: async (_: unknown, name: string, promise: Promise<unknown>, description?: string) =>
    checkThrown(await rejectionOf(promise), name, description),
}

/** Node has no ImageBitmap: a canvas takes its place. */
function asOffscreenCanvas(canvas: Canvas) {
  return Object.assign(canvas, { transferToImageBitmap: () => canvas })
}

const browser = {
  self: globalThis,
  step_timeout: setTimeout,
  fetch: async (name: string) => ({
    arrayBuffer: async () => new Uint8Array(readFileSync(join(upstream, '../../fixtures/wpt', name))).buffer,
  }),
  OffscreenCanvas: function OffscreenCanvas(width: number, height: number) {
    return asOffscreenCanvas(createCanvas(width, height))
  },
  createImageBitmap: async (image: Canvas, x: number, y: number, width: number, height: number) => {
    const canvas = createCanvas(width, height)
    canvas.getContext('2d').drawImage(image, x, y, width, height, 0, 0, width, height)
    return asOffscreenCanvas(canvas)
  },
}

/** testharness.js's test object. `finished` settles with done() or the first failed step. */
function testObject(t: ExecutionContext) {
  let done = () => {}
  let fail = (_error: unknown) => {}
  const finished = new Promise<void>((resolve, reject) => {
    done = resolve
    fail = reject
  })
  finished.catch(() => {})
  const step =
    (run: Callback, isLast = false) =>
    (...args: unknown[]) => {
      try {
        const result = run(...args)
        if (isLast) done()
        return result
      } catch (error) {
        fail(error)
      }
      return undefined
    }
  return {
    finished,
    done,
    add_cleanup: (cleanup: () => void) => t.teardown(cleanup),
    step: (run: Callback) => step(run)(),
    step_func: (run: Callback) => step(run),
    step_func_done: (run: Callback) => step(run, true),
    step_wait: async (condition: () => boolean) => {
      while (!condition()) await new Promise((resolve) => setTimeout(resolve, 10))
    },
    unreached_func: (description: string) => step(() => asserts.assert_unreached(description)),
  }
}

type TestObject = ReturnType<typeof testObject>

/**
 * Registers every test of an upstream file.
 *
 * `skip` names tests that need something Node or `@napi-rs/canvas` does not have; those of a pattern
 * are reported as one. `differs` names tests whose assertions this package does not meet, with the
 * reason: they have to fail. `variant` is one of the file's `META: variant` lines.
 */
export function runUpstream(
  file: string,
  {
    skip = [],
    differs = {},
    variant = '',
  }: { skip?: Array<string | RegExp>; differs?: Record<string, string>; variant?: string } = {},
) {
  const read = (name: string) => readFileSync(join(upstream, name), 'utf8')
  const source = read(file)
  const scripts = [...source.matchAll(/^\/\/ META: script=.*\/(.*)$/gm)].map(([, name]) => read(name))

  const registerAs = (isAsyncTest: boolean) => (run: (t: TestObject) => unknown, name: string) => {
    const title = `${file}${variant}: ${name}`
    const implementation = async (t: ExecutionContext) => {
      const object = testObject(t)
      // A codec does not keep the process alive, which the tests expect of a browser.
      const keepAlive = setInterval(() => {}, 1000)
      try {
        const returned = Promise.resolve(run(object))
        // A failed step fails the test at once, whatever the test still waits for.
        await (isAsyncTest ? object.finished : Promise.race([returned, object.finished]))
      } finally {
        clearInterval(keepAlive)
      }
      t.pass()
    }
    if (skip.some((entry) => (typeof entry === 'string' ? entry === name : entry.test(name)))) return
    if (name in differs) {
      test.serial.failing(`${title} (${differs[name]})`, implementation)
    } else {
      test.serial(title, implementation)
    }
  }

  for (const entry of skip) test.serial.skip(`${file}: ${String(entry)}`, () => {})

  const globals = {
    ...webcodecs,
    ...asserts,
    ...browser,
    location: { search: variant },
    test: registerAs(false),
    promise_test: registerAs(false),
    async_test: registerAs(true),
    promise_setup: (setup: () => Promise<void>) => test.serial.before(setup),
  }
  const run = compileFunction([...scripts, source].join('\n'), Object.keys(globals), { filename: file })
  run(...Object.values(globals))
}
