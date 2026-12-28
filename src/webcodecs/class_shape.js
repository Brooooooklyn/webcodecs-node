// What browsers have and napi-rs cannot give the exported classes. This runs when the module is
// loaded, before anybody else can use the classes.
/* oxlint-disable no-unused-expressions -- the last value of a script is what running it returns */
/* oxlint-disable typescript/unbound-method -- apply() gives the accessors their `this` */
;(exports) => {
  'use strict'
  const { defineProperty, entries, getOwnPropertyDescriptor, getOwnPropertyDescriptors, getPrototypeOf } = Object
  const { apply } = Reflect
  const { TypeError } = globalThis
  const none = []

  /** napi-rs throws a plain Error with this code when an accessor gets a `this` of another class. */
  const illegalInvocation = (error) => (error?.code === 'InvalidArg' ? new TypeError('Illegal invocation') : error)

  for (const [name, Class] of entries(exports)) {
    // Functions have a prototype as well
    if (typeof Class !== 'function' || !/^[A-Z]/.test(name)) continue
    const { prototype } = Class
    for (const [key, { get, set }] of entries(getOwnPropertyDescriptors(prototype))) {
      if (!get) continue
      const accessor = getOwnPropertyDescriptor(
        {
          get [key]() {
            try {
              return apply(get, this, none)
            } catch (error) {
              throw illegalInvocation(error)
            }
          },
          set [key](value) {
            try {
              apply(set, this, [value])
            } catch (error) {
              throw illegalInvocation(error)
            }
          },
        },
        key,
      )
      defineProperty(prototype, key, { get: accessor.get, set: set && accessor.set })
    }
    defineProperty(prototype, Symbol.toStringTag, { value: name, configurable: true })
  }
  const asyncIteratorPrototype = getPrototypeOf(getPrototypeOf(async function* () {}).prototype)

  /**
   * An iterator over the chunks of a demuxer. Each of its functions refers to the demuxer, so none
   * outlives it. It is not an async generator: that would let a next() wait for the one before, so
   * a seek() after both came between them. But like one, it reads no more after it has ended.
   */
  const BUSY_ERROR = 'Cannot iterate while a callback demux operation is in progress'

  const iterateChunks = (demuxer, nextChunk) => {
    let hasEnded = false
    return {
      __proto__: asyncIteratorPrototype,
      async next() {
        if (hasEnded) return { value: undefined, done: true }
        let value
        let busy = false
        try {
          value = await apply(nextChunk, demuxer, none)
        } catch (error) {
          if (error?.message === BUSY_ERROR) busy = true
          throw error
        } finally {
          // End on EOF and terminal errors, but leave the iterator open after a temporary busy error.
          if (!value && !busy) hasEnded = true
        }
        return value ? { value, done: false } : { value: undefined, done: true }
      },
      async return(value) {
        hasEnded = true
        return { value: await value, done: true }
      },
      async throw(reason) {
        hasEnded = true
        throw reason
      },
    }
  }

  for (const { prototype } of [exports.Mp4Demuxer, exports.WebMDemuxer, exports.MkvDemuxer]) {
    const { nextChunk } = prototype
    delete prototype.nextChunk
    const { get: state } = getOwnPropertyDescriptor(prototype, 'state')
    defineProperty(prototype, Symbol.asyncIterator, {
      value: {
        [Symbol.asyncIterator]() {
          // Refuses a `this` of another class
          apply(state, this, none)
          return iterateChunks(this, nextChunk)
        },
      }[Symbol.asyncIterator],
      writable: true,
      configurable: true,
    })
  }
  // As for every interface with an indexed getter
  defineProperty(exports.ImageTrackList.prototype, Symbol.iterator, {
    value: Array.prototype.values,
    writable: true,
    configurable: true,
  })
}
