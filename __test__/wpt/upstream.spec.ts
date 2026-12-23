/**
 * WPT's tests of the classes that hold data, unmodified: upstream/ holds copies of the files at
 * https://github.com/web-platform-tests/wpt/tree/146d8da75992b51c71af28aedcd679e6bb26761c/webcodecs
 */

import { runUpstream } from '../helpers/testharness.js'

runUpstream('encoded-video-chunk.any.js')

runUpstream('encoded-audio-chunk.any.js')

runUpstream('audio-data.any.js')

runUpstream('transfering.https.any.js')

runUpstream('videoFrame-construction.any.js', {
  skip: [
    // A canvas of @napi-rs/canvas is never empty: see video-frame-canvas.spec.ts
    'Test constructing w/ unusable image argument throws: emtpy Canvas.',
    'Test constructing w/ unusable image argument throws: closed ImageBitmap.',
  ],
  differs: {
    'Test we can construct a I420AP12 VideoFrame': 'FFmpeg has no such pixel format',
    'Test we can construct a I422AP12 VideoFrame': 'not a format of this package',
    'Test we can construct a I444AP12 VideoFrame': 'not a format of this package',
  },
})

runUpstream('videoFrame-copyTo.any.js', {
  differs: {
    // The spec lets a user agent copy only the visible rectangle, which Chrome does
    'copyTo from byte data with codedHeight larger than visibleRect height': 'the coded size stays as given',
  },
})

runUpstream('videoFrame-copyTo-rgb.any.js', {
  // Compared with drawImage() of the frame. video-frame-copyto-colorspace.spec.ts compares with
  // pixels recorded from Chrome.
  skip: [/^Convert 4x4 /, /^Convert 4-color canvas frame /],
})

runUpstream('videoFrame-odd-size.any.js')

runUpstream('videoFrame-orientation.any.js', {
  // Compared with drawImage() of the frame
  skip: ['Test oriented VideoFrame from ArrayBuffer', 'Test orientation of wrapped VideoFrame'],
})
