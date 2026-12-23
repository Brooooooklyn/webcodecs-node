// What browsers have and napi-rs cannot give the exported classes. This runs when the module is
// loaded, before anybody else can use the classes.
/* oxlint-disable no-unused-expressions -- the last value of a script is what running it returns */
/* oxlint-disable typescript/unbound-method -- apply() gives the accessors their `this` */
;(exports) => {
  'use strict'
  const { defineProperty, entries, getOwnPropertyDescriptor, getOwnPropertyDescriptors } = Object
  const { apply } = Reflect
  const none = []

  /** napi-rs throws a plain Error with this code when an accessor gets a `this` of another class. */
  const illegalInvocation = (error) =>
    error?.code === 'InvalidArg' ? new TypeError('Illegal invocation') : error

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
  // As for every interface with an indexed getter
  defineProperty(exports.ImageTrackList.prototype, Symbol.iterator, {
    value: Array.prototype.values,
    writable: true,
    configurable: true,
  })
}
