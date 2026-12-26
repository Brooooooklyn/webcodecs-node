# Licenses

| What                                                            | License                                               |
| --------------------------------------------------------------- | ----------------------------------------------------- |
| The source of this project, except for the files named below    | [MIT](LICENSE)                                        |
| The native packages `@napi-rs/webcodecs-*`, each as a whole     | [GPL 3.0](licenses/ffmpeg-COPYING.GPLv3.txt) or later |
| The FFmpeg archives in the releases of this project, as a whole | [GPL 3.0](licenses/ffmpeg-COPYING.GPLv3.txt) or later |

The native packages contain the native addon, into which FFmpeg, x264, x265 and other libraries are linked. x264 and x265
are under the GPL 2.0 or later, and some of the other parts need version 3. FFmpeg is configured with `--enable-gpl` and
`--enable-version3`; [its own explanation](licenses/ffmpeg-LICENSE.md.txt) describes what follows from that. The package
`@napi-rs/webcodecs` has no binary, but installs the native package for the platform.

So the MIT license does not cover an addon with these libraries. It still applies to the source of this project, and the
libraries keep their own licenses.

The field `license` in the npm packages points to this file. It does not offer a choice between MIT and GPL for the
binaries.

## Files in the repository with another license

- `vendor/libjpeg-turbo`: see the files with license texts there.
- `src/ffi/jpeg_blink.c`: LGPL 2.1 or later, MPL 1.1 or GPL 2.0, as its header says.
- `tools/build-ffmpeg/patches`: the licenses of the files that they change in FFmpeg and x265.
- `src` and `crates/pixel-simd` have some code from other projects. The headers of the files and
  [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) name them.
- `tools/vcpkg-overlays`: changed ports of vcpkg, under the MIT license of Microsoft in its `LICENSE.txt`.
- The Web Platform Tests in `__test__/wpt/upstream`, their media files in `__test__/fixtures/wpt`, and the tests and helpers
  that name them as their origin in `__test__/wpt`, `__test__/helpers` and `__test__/integration`: the
  3-clause BSD license in `__test__/wpt/upstream/LICENSE`, copyright web-platform-tests contributors.
- `__test__/fixtures/small_buck_bunny.mp4`: 20 seconds of Big Buck Bunny, encoded again. (c) copyright 2008, Blender Foundation /
  www.bigbuckbunny.org, under the [Creative Commons Attribution 3.0](https://creativecommons.org/licenses/by/3.0/) license.

## Notices and source

- [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) lists what is in the binaries. The texts are in the directory `licenses`.
- [SOURCE_DISTRIBUTION.md](SOURCE_DISTRIBUTION.md) says where the complete source of the binaries is, and which versions
  were published without it.

These files describe what the project does. They are not legal advice.