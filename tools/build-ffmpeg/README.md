# build-ffmpeg

Builds the static FFmpeg that the native addon links, with all codec libraries.

```bash
cargo run --release -p build-ffmpeg -- --target x86_64-unknown-linux-gnu --output ./ffmpeg-x86_64-unknown-linux-gnu
```

The addon uses the result if `FFMPEG_DIR` points to it. The tool needs git, make, CMake, autotools, NASM, Meson, Ninja and
pkg-config, and Zig unless `--use-system-cc` is given. With Zig, Meson has to be 1.6 or later, which Ubuntu 24.04 does not
have: `pipx install meson`. `--help` lists all options.

The workflow [`ffmpeg-build.yml`](../../.github/workflows/ffmpeg-build.yml) runs the tool for Linux and macOS. For Windows
it builds FFmpeg with MSVC and takes the codecs from vcpkg. The ports in [`tools/vcpkg-overlays`](../vcpkg-overlays) replace
those of vcpkg: a newer Brotli, and a dav1d that MSVC 14.52 (Visual Studio 2026) compiles.

## Sources

[`sources.json`](sources.json) pins every source by its commit or digest: for this tool, the Windows jobs, and the source
archive. The build fails if a tag has moved. A unit test compares the workflow with the file, and
[`checkout.sh`](checkout.sh) checks the commits there. `--ffmpeg-version` builds another tag of FFmpeg, for a test.

To update a library, change `ref` and `commit`, and for Windows the vcpkg commit or a port in `tools/vcpkg-overlays`, with
the names and digests below `windows`. Also update [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md) and `licenses`:
compare the license files, and the notices in the headers of new files.

The binaries contain GPL code, so each release needs its source at the same place.
[`tools/source-archive/ffmpeg.mjs`](../source-archive/ffmpeg.mjs) collects it, and the workflow runs it for every release.
To build from such an archive without the servers of upstream, follow its README.

## Optimized libraries

A build ends with a check that all libraries are optimized and have no debug assertions, because a build system that does
not get told so by default builds slow ones without a word. `--check <directory>` runs it for an archive of any target, as
the Windows jobs do. It reads the code with `llvm-objdump`, or what `OBJDUMP` says:

- Without optimization, 38 % and more of the instructions of a library use the stack. With it, 2 to 21 % do.
- A function that reports a failed assertion is only there without `NDEBUG`. libx264, libavcodec and libavformat have
  a few assertions that are always on.

`--reuse-deps` starts with the same check. It refuses the archives of the releases up to `ffmpeg-n9.0.2-brotli111`, whose
libjxl, libogg, libvorbis and zlib are not optimized. Remove the libraries that it names from `lib`, and it builds them again.

## Patches

[`patches/ffmpeg`](patches/ffmpeg) and [`patches/x265`](patches/x265) have the changes to FFmpeg and x265. The tool and the
Windows jobs apply them in the order of their names, and fail if one of them does not apply. Many add private options to the
encoder wrappers of FFmpeg, which change nothing by default:

| Option            | Encoders                                                     | Effect                                                                                                                                |
| ----------------- | ------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------- |
| `frame_qp`        | `libx264`, `libx265`, `libvpx`, `libvpx-vp9`, `libaom-av1`   | Encodes a frame at the quantizer `AVFrame.quality / FF_QP2LAMBDA - 1`. A quality of 0 is no request.                                  |
| `live_config`     | `libvpx`, `libvpx-vp9`, `libaom-av1`                         | Applies a new `bit_rate`, `rc_max_rate`, `rc_min_rate` or `rc_buffer_size` to the next frame, without a key frame.                    |
| `encoder_flush`   | `libvpx`, `libvpx-vp9`, `libaom-av1`                         | `avcodec_flush_buffers()` makes a drained encoder accept frames again, without a key frame.                                           |
| `temporal_layers` | `libx264`, `libvpx`, `libvpx-vp9`, `libaom-av1` (`realtime`) | 1 to 3 layers without delay. The packets have the entry `temporal_id` in `AV_PKT_DATA_STRINGS_METADATA`. Upper layers can be dropped. |
| `signal`          | `libopus`                                                    | What the input is: `auto` (default), `voice` or `music`. Opus chooses its mode with it.                                               |
| `prediction`      | `libopus`                                                    | 0 encodes the next frames without prediction from earlier ones, so that a decoder can start there. Can change between frames.         |

- `libx264` applies new rates without an option, but only if it was opened with an `rc_max_rate` that is not above the
  `bit_rate`, and an `rc_buffer_size`. Otherwise it silently keeps the first `bit_rate`. It never applies a new `framerate`.
- `libx265` has no `live_config`, because `x265_encoder_reconfig()` accepts a new bitrate, but does not follow it.
- `libx264` and `libx265` cannot continue after a drain. They have to be opened again.
- VP8, VP9 and AV1 have 64 quantizers. A requested q index is rounded up to the next one of these.

To detect an option at run time, look it up with `av_opt_find()` in the private class of the encoder: an archive without
the patches does not have it.

Other changes to FFmpeg:

- `libaom-av1` accepts `cpu-used` up to 11 and decodes 8-bit streams with its 8-bit code, and `librav1e` encodes a key frame
  if `AVFrame.pict_type` requests it.
- Broken input ends with an error, where a decoder waited for ever or a small file cost gigabytes or minutes: HEVC pictures
  that refer to themselves, truncated JPEG XL files or ones with a huge Exif box, MP4 files with broken track IDs, edit
  lists or indexes, and Matroska files with huge laces, with cues out of order, with elements that are longer than the
  file or hold others in the wrong place, or with long lists that are read again and again.
- The Matroska demuxer skips tags and chapters. Nobody asks for them here, and a file of 1 KB could take hours with them.
  It reads what the SeekHead names only once. A wrong ID there made all tracks appear twice.
- The HEVC decoder ignores bits in a PPS that only mean something in the profiles for screen content. Conformance stream
  `PS_A_VIDYO_3` has such bits, and no picture of it was decoded.
- The MP4 demuxer does not read the images of HEIF and AVIF files, which the addon does itself. It finds only the movie of
  an animated AVIF.
- The MP4 demuxer keeps the timestamps of fragments that have negative composition offsets. The MP4 muxer returns an error
  for timestamps that it cannot write instead of ending the process.
- Metadata that cannot be parsed does not cost the HEVC or AV1 picture next to it, nor the rest of a cluster in a Matroska or
  WebM file. HDR10+ metadata with zeros after it, which some phones write, is read.
- The metadata of AV1 pictures is parsed in a buffer with padding, because the parsers read past its end.
- The Matroska muxer writes `MaxBlockAdditionID` into the header of a live file with alpha.
- The libvpx encoders do not read past the chroma that belongs to the alpha of a picture with one row and an odd width.

Changes to x265:

- It builds with CMake 4 and with the clang of Apple.
- The field `m_bframeDelayTime` is initialized.
- Pictures that are one CTU wide get their right border. Without it they were predicted from memory that nothing had written,
  and got worse with every picture.
- The encoder does not open when the system refuses it a thread. It waited for ever, and FFmpeg held a lock meanwhile that most
  other encoders and the decoders of Opus and JPEG XL need as well. An encoder that does not open frees what it has, and
  keeps the stats and analysis files of an earlier encode.

The release `ffmpeg-n9.0.2-webcodecs2` has the patches for FFmpeg up to `0020` and those for x265 up to `0003`. The later ones
wait for the next release.

### Change a patch

[`edit-patches.sh`](edit-patches.sh) turns them into commits on top of the upstream revision and back. It also serves to move
them to a newer version.

```bash
git clone -c core.autocrlf=false --depth 1 -b n9.0.2 https://github.com/FFmpeg/FFmpeg.git ../FFmpeg
tools/build-ffmpeg/edit-patches.sh import ffmpeg ../FFmpeg
# change and amend the commits there
tools/build-ffmpeg/edit-patches.sh export ffmpeg ../FFmpeg n9.0.2
```

For x265, clone the branch `Release_4.1` of <https://bitbucket.org/multicoreware/x265_git.git>, and export from
`origin/Release_4.1`.

Describe in the message of a commit what it does and why. It becomes the header of the patch, with the date of the commit:
the licenses of FFmpeg and x265 ask for a notice of each change and its date.

The tool does not touch a checkout that has other changes than the current patches. Remove `ffmpeg-src/FFmpeg` or
`ffmpeg-src/x265_git` after a change of the patches. `--reuse-deps` builds FFmpeg again on top of an archive that already has
the codecs. Remove `lib/libx265.a` there to build x265 again as well:

```bash
tar xzf ffmpeg-x86_64-unknown-linux-gnu.tar.gz # from the release, or built before
cargo run --release -p build-ffmpeg -- --target x86_64-unknown-linux-gnu --output ./ffmpeg-x86_64-unknown-linux-gnu --reuse-deps
```

[`tests/run.sh`](tests/run.sh) checks the changes with the real libraries. `wrapper_options.c` reads the quantizers from the
bitstream, measures the rates, and decodes streams whose upper layers are dropped. `robustness.c` has the broken files, the
odd timestamps, the reads past the end of a buffer and the lack of threads. The workflow runs both for x86_64 Linux. To run
them with Zig:

```bash
CC="zig cc -target x86_64-linux-gnu" CXX="zig c++ -target x86_64-linux-gnu" \
  tools/build-ffmpeg/tests/run.sh ./ffmpeg-x86_64-unknown-linux-gnu
```

## Release a new FFmpeg build

`build.rs` downloads the archives of one release, and only accepts the digests that it knows. The addon keeps using the old
archives until both are changed:

1. Run the workflow _Build FFmpeg Static_ on the branch with the changes, with a new `release_tag` like
   `ffmpeg-<version of FFmpeg>-<name>`. Without a tag, it only builds. Never use the tag of an existing release: released
   versions of the addon refer to its archives and digests.
2. List the digests of the nine archives and the source archive:

   ```bash
   gh release view "$TAG" --json assets --jq '.assets[] | "\(.name) \(.digest)"'
   ```

3. In `build.rs`, set `DEFAULT_FFMPEG_RELEASE_TAG` to the new tag, and replace the ten digests in
   `DEFAULT_FFMPEG_ARCHIVE_SHA256`.
4. Change what is only true for the archives before: the name of the release above and in [CLAUDE.md](../../CLAUDE.md), and with
   the patch `x265/0004` the sentence in the [README](../../README.md) of the package about threads that cannot start.
5. Commit this as one change. CI then builds and tests the addon with the new archives on all targets, and fails if the source
   archive is not the one that `build.rs` names.

To test a release before that, set `FFMPEG_RELEASE_TAG`, and `FFMPEG_ARCHIVE_SHA256` to the digest of the archive for the
target.