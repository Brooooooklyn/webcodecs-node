# Third-party notices

The native packages `@napi-rs/webcodecs-*` contain the software below. The license texts are in the directory `licenses`,
whose [`manifest.json`](licenses/manifest.json) names the origin and the digest of each file. All packages have the same
files, also those of a component that is not on their platform. [LICENSES.md](LICENSES.md) says which license an addon has
as a whole.

This software is based in part on the work of the Independent JPEG Group.

## Linked libraries

The files named `<component>-notices.txt` have the notices in the headers of source files that name other holders or terms
than the license file of the component. They were collected from the files that are compiled for our targets.

| Component            | Version                                                         | Targets                             | License and files in `licenses`                                                                                                                                                                          |
| -------------------- | --------------------------------------------------------------- | ----------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| FFmpeg               | `n9.0.2` with our patches                                       | All                                 | GPL-3.0-or-later as configured. Parts are under the BSD, MIT, ISC, IJG, zlib and Boost licenses: `ffmpeg-LICENSE.md.txt`, `ffmpeg-COPYING.*.txt`, `ffmpeg-notices.txt`                                   |
| x264                 | `0480cb05` (Linux, macOS), `31e19f92` (Windows)                 | All                                 | GPL-2.0-or-later. Parts are under the ISC license and that of the Khronos Group: `x264-COPYING.txt`, `x264-x264.h.txt`, `x264-windows-x264.h.txt`, `x264-notices.txt`                                    |
| x265                 | `Release_4.1` with our patches                                  | All                                 | GPL-2.0-or-later, x86inc.asm ISC: `x265-COPYING.txt`, `x265-source-x265.h.txt`, `x265-notices.txt`                                                                                                       |
| LAME, with mpglib    | `3.100`                                                         | All                                 | LGPL-2.0-or-later: `lame-COPYING.txt`, `lame-LICENSE.txt`, `lame-notices.txt`                                                                                                                            |
| libvpx               | `v1.15.2`                                                       | All                                 | BSD-3-Clause and a patent grant, x86inc.asm ISC: `libvpx-LICENSE.txt`, `libvpx-PATENTS.txt`, `libvpx-notices.txt`                                                                                        |
| libaom               | `v3.13.1`                                                       | All but Windows x64                 | BSD-2-Clause and the AOM Patent License 1.0. Parts are under the BSD-3-Clause and BSD-3-Clause-Clear licenses: `aom-LICENSE.txt`, `aom-PATENTS.txt`, `aom-notices.txt`; x86inc.asm: `libvpx-notices.txt` |
| rav1e                | `v0.8.1`                                                        | Windows x64                         | BSD-2-Clause and the AOM Patent License 1.0: `rav1e-LICENSE.txt`, `rav1e-PATENTS.txt`, `rav1e-notices.txt`. Its crates and Rust standard library: `rav1e-crates.txt`                                     |
| dav1d                | `1.5.1`                                                         | All                                 | BSD-2-Clause and the AOM Patent License 1.0, x86inc.asm ISC: `dav1d-COPYING.txt`, `aom-PATENTS.txt`, `dav1d-notices.txt`                                                                                 |
| Opus                 | `v1.5.2`                                                        | All                                 | BSD-3-Clause and patent grants: `opus-COPYING.txt`, `opus-notices.txt`                                                                                                                                   |
| libogg               | `v1.3.5` (Linux, macOS), `v1.3.6` (Windows)                     | All                                 | BSD-3-Clause: `ogg-COPYING.txt`, `ogg-windows-COPYING.txt`                                                                                                                                               |
| libvorbis            | `v1.3.7`                                                        | All                                 | BSD-3-Clause, and the terms of the Technische Universitaet Berlin for `lpc.c`: `vorbis-COPYING.txt`, `vorbis-notices.txt`                                                                                |
| libwebp, libsharpyuv | `v1.6.0`                                                        | All                                 | BSD-3-Clause and a patent grant: `libwebp-COPYING.txt`, `libwebp-PATENTS.txt`                                                                                                                            |
| zlib                 | `v1.3.1`                                                        | All                                 | zlib: `zlib-LICENSE.txt`                                                                                                                                                                                 |
| libjxl               | `v0.11.1`                                                       | All                                 | BSD-3-Clause and a patent grant, code after xorshift MIT: `libjxl-LICENSE.txt`, `libjxl-PATENTS.txt`, `libjxl-notices.txt`                                                                               |
| Highway              | `1.3.0`                                                         | All                                 | Apache-2.0 or BSD-3-Clause: `highway-LICENSE.txt`, `highway-LICENSE-BSD3.txt`, `highway-notices.txt`                                                                                                     |
| Brotli               | `v1.1.1`                                                        | All                                 | MIT: `brotli-LICENSE.txt`                                                                                                                                                                                |
| Little CMS           | `lcms2.16` (Linux, macOS), `lcms2.17` (Windows)                 | All                                 | MIT, and the terms of softSurfer for a function in `cmssm.c`: `lcms2-LICENSE.txt`, `lcms2-windows-LICENSE.txt`, `lcms2-notices.txt`                                                                      |
| nv-codec-headers     | `n13.0.19.0`                                                    | Linux except armv7, and Windows x64 | MIT: `nv-codec-headers-nvEncodeAPI.h.txt`, `nv-codec-headers-notices.txt`                                                                                                                                |
| AMF headers          | `v1.5.2`                                                        | Windows x64                         | MIT: `amf-LICENSE.txt`                                                                                                                                                                                   |
| libjpeg-turbo        | `3.1.0` as in Chrome `155.0.8059.79`, in `vendor/libjpeg-turbo` | All                                 | IJG, BSD-3-Clause and zlib: `libjpeg-turbo-LICENSE.md.txt`, `libjpeg-turbo-README.ijg.txt`, `libjpeg-turbo-CHROMIUM_LICENSE.txt`, `libjpeg-turbo-jsimdext.inc.txt`                                       |
| Rust crates          | As in `Cargo.lock`                                              | All                                 | MIT, Apache-2.0, ISC and Unlicense: `rust-crates.txt`, which is made from `Cargo.lock` and only in the npm packages                                                                                      |

## Run-time libraries of the compilers

They are linked statically. This project takes them for System Libraries in the sense of section 1 of the GPL, so the source
archives do not have them.

| Component                       | Targets            | License and files in `licenses`                                                                                 |
| ------------------------------- | ------------------ | --------------------------------------------------------------------------------------------------------------- |
| Rust standard library           | All                | MIT, Unicode-3.0 and Apache-2.0 WITH LLVM-exception: `rust-std-NOTICES.txt`                                     |
| libc++ and libc++abi of LLVM    | Linux except armv7 | Apache-2.0 WITH LLVM-exception, older code NCSA or MIT: `llvm-libcxx-LICENSE.txt`, `llvm-libcxxabi-LICENSE.txt` |
| libunwind of LLVM               | Linux with musl    | As above: `llvm-libunwind-LICENSE.txt`                                                                          |
| compiler-rt of LLVM             | All                | As above: `llvm-compiler-rt-LICENSE.txt`                                                                        |
| Start files of GCC and glibc    | Linux with glibc   | GPL-3.0 with the GCC Runtime Library Exception, and LGPL-2.1 with an unlimited permission to link               |
| C++ library of Microsoft        | Windows            | Apache-2.0 WITH LLVM-exception, with the notices in `msvc-stl-NOTICE.txt`                                       |
| C run-time library of Microsoft | Windows x64        | The terms of Visual Studio. Its mathematical functions of AMD, MIT: `amd-win-libm-notices.txt`                  |

All other run-time libraries are those of the system.

## Code in this project that comes from others

| Code                                                                                  | Origin                                                                                               | License and files in `licenses`                                                                                   |
| ------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `src/ffi/jpeg_blink.c`                                                                | Blink's `jpeg_image_decoder.cc` from Chrome `155.0.8059.79`, rewritten in C                          | LGPL-2.1-or-later, MPL-1.1 or GPL-2.0, with the notice below: `ffmpeg-COPYING.LGPLv2.1.txt`                       |
| `src/webcodecs/webp.rs`, `crates/pixel-simd/src/webp`                                 | Parts of libwebp, rewritten in Rust                                                                  | BSD-3-Clause and a patent grant: `libwebp-COPYING.txt`, `libwebp-PATENTS.txt`                                     |
| `src/webcodecs/avif_rgb.rs`, `crates/pixel-simd/src/avif`                             | Conversions of libyuv `2dd42573` and CrabbyAvif `3da6b895`, rewritten in Rust                        | BSD-3-Clause and a patent grant: `libyuv-LICENSE.txt`, `libyuv-PATENTS.txt`; Apache-2.0: `crabbyavif-LICENSE.txt` |
| `src/webcodecs/animation.rs`, `src/webcodecs/apng.rs`, `src/webcodecs/gif_decoder.rs` | Rules of Skia `29ed1e87a0a5` for the frames of animations, rewritten in Rust                         | BSD-3-Clause: `skia-LICENSE.txt`                                                                                  |
| `src/webcodecs/icc.rs`                                                                | Rules of Skia and its skcms for ICC profiles, rewritten in Rust                                      | BSD-3-Clause: `skia-LICENSE.txt`                                                                                  |
| `src/webcodecs/gif_decoder.rs`                                                        | Parts of the GIF decoder of Wuffs `v0.3.3`, rewritten in Rust and changed                            | Apache-2.0, Copyright 2017 The Wuffs Authors: `wuffs-LICENSE.txt`                                                 |
| `src/webcodecs/webp.rs`                                                               | Rules of Blink from Chrome `155.0.8059.79` for drawing the frames of an animation, rewritten in Rust | BSD-3-Clause and BSD-2-Clause: `chromium-LICENSE.txt`, `blink-image-frame-notice.txt`                             |
| `Bitfield` in `crates/pixel-simd/src/lib.rs`                                          | The `image` crate `0.25.10`                                                                          | MIT: `image-LICENSE.txt`                                                                                          |

The notice of `jpeg_image_decoder.cc`: Copyright (C) 2006 Apple Computer, Inc. Portions are Copyright (C) 2001-6
mozilla.org. The header of `src/ffi/jpeg_blink.c` has all of it.

## Changes

- **FFmpeg and x265** are built with the patches in `tools/build-ffmpeg/patches`. Each names the changed files, what
  changes and why, and the date. The source archive has those of its release. The repository can have newer ones for the next.
- **The JPEG code in FFmpeg**: the FFmpeg project changed the files `jfdctfst.c`, `jfdctint_template.c` and `jrevdct.c` of
  the Independent JPEG Group in `libavcodec`. It renamed the functions, made `jfdctint` a template for several bit depths,
  and added transforms of 2-4-8, 4x4, 2x2 and 1x1 samples. Our patches do not touch them.
- **libjpeg-turbo** in `vendor/libjpeg-turbo` is an unmodified copy of files from Chromium. `README.chromium` there lists
  the changes that Chromium made. The SIMD code has the zlib license, which the IJG license includes, as `LICENSE.md` says.
- **vcpkg** applies the patches of its ports to the libraries for Windows, or those in `tools/vcpkg-overlays`.

The source archive of an FFmpeg release has all these changes, see [SOURCE_DISTRIBUTION.md](SOURCE_DISTRIBUTION.md).

## Notices that upstream does not have

- FFmpeg names Aaron D. Gifford (SHA-2), Sebastian Gesemann (`dsd2pcm`) and Nicolas P. Rougier (filters of `libswscale`)
  as authors of code under BSD licenses, but does not contain the text of these licenses.
- `fft.c` of LAME has a statement of its author Ron Mayer instead of a license. It is in `lame-notices.txt`.