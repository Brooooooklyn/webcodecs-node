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

/** testharness.js's test object. */
function testObject(t: ExecutionContext) {
  return {
    add_cleanup: (cleanup: () => void) => t.teardown(cleanup),
    unreached_func: (description: string) => () => t.fail(description),
  }
}

/**
 * Registers every test of an upstream file.
 *
 * `skip` names tests that need something Node or `@napi-rs/canvas` does not have; those of a pattern
 * are reported as one. `differs` names tests whose assertions this package does not meet, with the
 * reason: they have to fail.
 */
export function runUpstream(
  file: string,
  { skip = [], differs = {} }: { skip?: Array<string | RegExp>; differs?: Record<string, string> } = {},
) {
  const read = (name: string) => readFileSync(join(upstream, name), 'utf8')
  const source = read(file)
  const scripts = [...source.matchAll(/^\/\/ META: script=.*\/(.*)$/gm)].map(([, name]) => read(name))

  const register = (run: (t: ReturnType<typeof testObject>) => unknown, name: string) => {
    const title = `${file}: ${name}`
    const implementation = async (t: ExecutionContext) => {
      await run(testObject(t))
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

  const globals = { ...webcodecs, ...asserts, ...browser, test: register, promise_test: register }
  const run = compileFunction([...scripts, source].join('\n'), Object.keys(globals), { filename: file })
  run(...Object.values(globals))
}
