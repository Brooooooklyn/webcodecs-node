# Source of the FFmpeg archives {{tag}}

The complete source of the static libraries in
https://github.com/Brooooooklyn/webcodecs-node/releases/tag/{{tag}}, which
the native addons of `@napi-rs/webcodecs` contain. As a whole they are under the
GNU General Public License, version 3 or later.

| Path                   | Content                                                                                                 |
| ---------------------- | ------------------------------------------------------------------------------------------------------- |
| `webcodecs-node/`      | This project at commit `{{commit}}`: the build tool, our patches for FFmpeg and x265, and the workflow  |
| `notices/`             | The licenses and notices of everything in the libraries. `THIRD_PARTY_NOTICES.md` is the list           |
| `source/`              | The upstream sources, unmodified. `sources.json` names repository, commit and targets                   |
| `commits/`             | The upstream commits of the directories in `source/`, see below for the exceptions                      |
| `windows/downloads/`   | The source archives that vcpkg takes for Windows, unmodified                                            |
| `windows/vcpkg/`       | The vcpkg ports with their patches. Ports in `webcodecs-node/tools/vcpkg-overlays` replace some of them |
| `source/rav1e-crates/` | The crates that rav1e, the AV1 encoder for Windows x64, is built from                                   |

`webcodecs-node/.github/workflows/ffmpeg-build.yml` has every command that built the archives, and the versions of the
tools. Compilers, their runtime libraries, CMake, Meson, NASM and similar tools are not in here.

## Check that the sources are the ones of upstream

```bash
./prepare-sources.sh
```

It makes a git repository of each directory in `source/` that `commits/list` names, with the same commit ID as upstream.
That is only possible if no file is different. The build needs these repositories. The script needs a system with file modes
and symbolic links: Linux, macOS, or WSL on Windows. The other directories are checked in another way:

- `source/lame-3.100` is the source archive of Debian, and `windows/downloads/lame-3.100.tar.gz` has the same files. Their
  digests are in `sources.json`.
- `source/AMF` has only the headers that are used, from the commit in `sources.json`.
- `source/rav1e-crates`: Cargo compares the crates with `source/rav1e/Cargo.lock` when it builds them.

## Build for Linux and macOS

After that, only Cargo needs a network, for the crates of the build tool itself:

```bash
cd webcodecs-node
cargo run --release -p build-ffmpeg -- --source-dir ../source --output ../ffmpeg --target x86_64-unknown-linux-gnu
```

`webcodecs-node/tools/build-ffmpeg/README.md` lists the tools that it needs. It applies the patches itself.

## Build for Windows

Follow the jobs `build-ffmpeg-windows-x64` and `build-ffmpeg-windows-arm64` of the workflow in the directory
`webcodecs-node`, but take the sources from this archive:

| Where the job gets                      | Take                                                                            |
| --------------------------------------- | ------------------------------------------------------------------------------- |
| `ffmpeg-src`                            | `source/FFmpeg`, as `webcodecs-node/ffmpeg-src`                                 |
| `x265_git`                              | `source/x265_git`, as `webcodecs-node/x265_git`, a git repository as made above |
| `nv-codec-headers` and `AMF` (x64)      | `source/nv-codec-headers` and `source/AMF`                                      |
| `gas-preprocessor.pl` (arm64)           | `windows/gas-preprocessor.pl`                                                   |
| the other libraries, which vcpkg builds | `windows/downloads/`, copied into the directory `downloads` of vcpkg            |

Get vcpkg itself at the commit in `sources.json`. It uses the files in `downloads` and compares their digests with those in
its ports, except for `aom-<commit>.tar.gz`: that one is `git archive` of the commit in `source/aom`.

For x64, `rav1e.lib` comes from https://github.com/xiph/rav1e/releases/tag/v0.8.1. To build it from this archive, with
[cargo-c](https://github.com/lu-zero/cargo-c):

```bash
cd source/rav1e
mkdir -p .cargo
cat ../rav1e-crates.toml >> .cargo/config.toml
cargo cinstall --release --library-type=staticlib --prefix=/ --destdir=../../webcodecs-node/rav1e-dist
```

The job expects `rav1e-dist/lib/rav1e.lib` and `rav1e-dist/include/rav1e/rav1e.h`.