# Source of @napi-rs/webcodecs {{version}}

The source of the native addons `@napi-rs/webcodecs-*` {{version}}. As a whole
they are under the GNU General Public License, version 3 or later;
`webcodecs-node/LICENSES.md` says more.

| Path              | Content                                                                               |
| ----------------- | ------------------------------------------------------------------------------------- |
| `webcodecs-node/` | This project at commit `{{commit}}`, with `Cargo.lock`                                |
| `crates/`         | The source of every crate in `Cargo.lock`                                             |
| `binaries.json`   | The digest of each addon, and the commits of the Rust compiler and the FFmpeg release |

FFmpeg and the codec libraries that the addons contain are in an archive of their own:

- {{ffmpegUrl}}
- SHA-256 `{{ffmpegSha256}}`

## Build

`webcodecs-node/.github/workflows/CI.yml` has every command that built the addons. For the platform that you are on:

```bash
cat crates.toml >> webcodecs-node/.cargo/config.toml   # Takes the crates from here instead of crates.io
cd webcodecs-node
pnpm install
pnpm build
```

This downloads the static libraries of the FFmpeg release. To build them yourself, follow the README of the FFmpeg source
archive, and set `FFMPEG_DIR` to the result before `pnpm build`.

Compilers, their runtime libraries, Node.js, pnpm and the development tools in `package.json` are not in here.