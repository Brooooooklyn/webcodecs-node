# Source of the binaries

The native packages `@napi-rs/webcodecs-*` and the FFmpeg archives of this repository contain GPL code. The GNU General
Public License asks whoever distributes such binaries to give access to their complete source. This project publishes it
at the same place as the binaries, in two archives that everyone can download.

## Where it is

| Archive                             | In the GitHub release       | Content                                                                               |
| ----------------------------------- | --------------------------- | ------------------------------------------------------------------------------------- |
| `webcodecs-<version>-source.tar.gz` | `v<version>` of the package | This project at the commit of the release, `Cargo.lock`, and the source of its crates |
| `<FFmpeg release>-source.tar.gz`    | The FFmpeg release          | FFmpeg and all codec libraries, with our patches and the build scripts                |

The README of every native package has the links for its version. The first archive names the second one, with its
SHA-256 digest. In the repository, `build.rs` has that name and digest next to those of the static libraries.

Each archive has a README with the steps to build from it.

## What is in the FFmpeg archive

- The unmodified sources of FFmpeg and of each library in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), at the commits
  that `tools/build-ffmpeg/sources.json` pins. With them is the commit object of upstream.
  `prepare-sources.sh` makes git repositories from both, which have the commit IDs of upstream only if no file differs.
  Two have no commit object: LAME is the source archive of Debian, whose digest `sources.json` has, and of AMF there are only
  the headers.
- This repository at the commit that built the release: the build tool, the workflow with every command and option, and the
  changes to FFmpeg and x265 in `tools/build-ffmpeg/patches`. Each patch says what it changes and why, and has its date.
- For Windows, the archives that vcpkg builds from, its ports with their patches, and the ports that replace some of them.
- For Windows x64, rav1e with the source of its crates. The library itself is the build of the rav1e project.

## What is not in the archives

Section 1 of the GPL leaves out general-purpose tools and the System Libraries:

- Compilers, linkers, assemblers, Meson, CMake, MSYS2, vcpkg itself, Node.js and pnpm. The workflows name them.
- The run-time libraries that come with the compilers: those of Rust, LLVM and GCC, the start files of glibc, and on Windows
  the C and C++ libraries of Microsoft. [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) lists them. The C
  library of Microsoft is not free software; this project takes it for a System Library.
- The libraries of the operating system and of the drivers of NVIDIA and AMD, which are loaded at run time.

## How releases are checked

- The build tool, the Windows jobs and the source archive take the same revisions, and fail if a tag has moved or a download
  has another digest. A unit test compares the workflow with `sources.json`.
- The workflow creates an FFmpeg release only together with its source archive, and only if every archive has the license
  texts.
- CI fails if `build.rs` names an FFmpeg release whose source cannot be downloaded, or has another digest.
- A version goes to npm only after its source was published and downloaded again without credentials.

## Older versions

The versions 1.0.0 to 1.5.0, and the FFmpeg releases up to `ffmpeg-n9.0.2-brotli111`, were published without source archives.
The packages up to 1.4.2 and the archives of these FFmpeg releases also have no license texts. This page does not change that.
What is known of their source:

- Their tags name the source of this project. `Cargo.lock` was not kept, so the versions of the crates are not recorded.
- Versions 1.4.0 and later: `build.rs` at their tags names the FFmpeg release, which is `ffmpeg-n9.0` for 1.4.0 and 1.4.1,
  `ffmpeg-n9.0.2` for 1.4.2, and `ffmpeg-n9.0.2-brotli111` for 1.5.0. The commits of these releases have the build tool, which
  names the tags of the libraries.
- Versions 1.0.0 to 1.3.1 took the newest FFmpeg release at the time of their build, which was `ffmpeg-n8.0.1`. The commit of
  that release does not have the build tool, but the tags of these versions have the one of their time. The archives in
  the release were replaced on 2026-01-23, so those that are in 1.0.0 to 1.2.1 are not there any more.
- The changes in `tools/build-ffmpeg/patches` are not in these releases, except for the CMake policy settings of x265 on Linux
  and macOS.
- x264 was not pinned on Linux and macOS. The library for x86-64 Linux in `ffmpeg-n9.0.2-brotli111` has the code of commit
  `0480cb05fa188d37ae87e8f4fd8f1aea3711f7ee`. The others were not compared.

The release `ffmpeg-n9.0.2-webcodecs1` has no source archive and no license texts either. No version of the package uses it.
It was built from the same sources with the same patches as `ffmpeg-n9.0.2-webcodecs2`, which has both.

## If you redistribute the binaries

The GPL then applies to you as well. For unchanged packages that you offer as a download, that means at least:

- Keep [LICENSES.md](LICENSES.md), [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and the directory `licenses`.
- Give access to both source archives at the same place, or say next to the binaries where they are. You are responsible for
  that for as long as you offer the binaries, also when the source is on a server of others.

Section 6 of the [GPL](licenses/ffmpeg-COPYING.GPLv3.txt) has the rules for other ways, such as a written offer, and for
products that consumers buy.

**An application that forms one work with the addon** has to be under the GPL as a whole when it is distributed, with its own
complete source (section 5). The two archives are not enough for it. Ask a lawyer if you are not sure whether that is the case
for yours.

If you build an addon yourself, or with other libraries, its source and notices are those of your build. `build.rs` also
accepts FFmpeg libraries of the system.