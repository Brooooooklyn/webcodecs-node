//! Build script for webcodecs-node
//!
//! Handles:
//! 1. NAPI-RS setup
//! 2. Compiling the C accessor library via `cc`
//! 3. Static linking of FFmpeg libraries
//! 4. Downloading pre-built FFmpeg from GitHub Releases (Linux/Windows/macOS)

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};

/// The Rust FFI constants and C accessors are validated against this FFmpeg
/// release. `FFMPEG_RELEASE_TAG` remains an explicit escape hatch for
/// maintainers testing a deliberate upgrade.
const DEFAULT_FFMPEG_RELEASE_TAG: &str = "ffmpeg-n9.0.2-webcodecs3";
const DEFAULT_FFMPEG_GITHUB_REPO: &str = "Brooooooklyn/webcodecs-node";

/// SHA-256 digests published by GitHub for the pinned ffmpeg-n9.0.2-webcodecs3 assets.
/// A release/tag upgrade must update these values in the same change.
const DEFAULT_FFMPEG_ARCHIVE_SHA256: &[(&str, &str)] = &[
  (
    "ffmpeg-aarch64-apple-darwin.tar.gz",
    "d0611ffb3d174b4ef9679d0a54d0b18cbd9eced07cd81abc18319dfbfb6befb4",
  ),
  (
    "ffmpeg-aarch64-pc-windows-msvc.zip",
    "b5c594cb39ae98bbff3aac696657a77ea334c2f0b372008617d7cfb7c33e83e4",
  ),
  (
    "ffmpeg-aarch64-unknown-linux-gnu.tar.gz",
    "c694b607d1cb8b9cb801fc851e2964541069e5f2febf88aa7b527a65194cb6b5",
  ),
  (
    "ffmpeg-aarch64-unknown-linux-musl.tar.gz",
    "3e4c6cb835e9c9a6af2a8c49a871eab66802b199ad7fe8fb930dda8ee7c79101",
  ),
  (
    "ffmpeg-armv7-unknown-linux-gnueabihf.tar.gz",
    "035a46aec3839736ab7f282888d5916e395b605669ce1edddc08a231b10e2630",
  ),
  (
    "ffmpeg-n9.0.2-webcodecs3-source.tar.gz",
    "91a7a9090137c82880f71f70ca063199f540f086ea9012fae1194ba7dbe1dd74",
  ),
  (
    "ffmpeg-x86_64-apple-darwin.tar.gz",
    "b2abc03b643894a9b1a0d0f6ccf5505b0c14b8e548a9428bff916e3215dfb2c9",
  ),
  (
    "ffmpeg-x86_64-pc-windows-msvc.zip",
    "7c0f084dc64a5133b13a03766db3cc96f8ec1dcdb428906ae10e1ba26abdf96e",
  ),
  (
    "ffmpeg-x86_64-unknown-linux-gnu.tar.gz",
    "e760fa85767dd3e10f15d047ad058a192997bb8d76d45d2ca5c019b16170500b",
  ),
  (
    "ffmpeg-x86_64-unknown-linux-musl.tar.gz",
    "dba0711019a8b9f8c6d651c33c485e4e9e2883456fa5b99bf497c36e47ad317b",
  ),
];

enum FfmpegSource {
  CustomDir,
  Archive,
  System,
}

fn main() {
  // NAPI-RS build setup
  napi_build::setup();

  println!("cargo:rerun-if-env-changed=SKIP_FFMPEG_BUILD");

  // Skip FFmpeg operations when building standalone binaries (e.g., build-ffmpeg)
  // This is needed because the build-ffmpeg binary doesn't need FFmpeg to compile,
  // and FFmpeg might not exist yet (we're building the tool that creates it!)
  if env::var("SKIP_FFMPEG_BUILD").unwrap_or_default() == "1" {
    println!("cargo:warning=Skipping FFmpeg build steps (SKIP_FFMPEG_BUILD=1)");
    return;
  }

  // Get target information
  let target_os = env::var("CARGO_CFG_TARGET_OS").expect("CARGO_CFG_TARGET_OS not set");
  let target_arch = env::var("CARGO_CFG_TARGET_ARCH").expect("CARGO_CFG_TARGET_ARCH not set");
  let target_env = env::var("CARGO_CFG_TARGET_ENV").expect("CARGO_CFG_TARGET_ENV not set");

  // Get FFmpeg directory
  let (ffmpeg_dir, ffmpeg_source) = get_ffmpeg_dir(&target_os, &target_arch, &target_env);

  // Compile C accessor library
  compile_accessors(&ffmpeg_dir, &target_os);

  // Compile Chrome's libjpeg-turbo and the Blink-style JPEG decoder
  compile_libjpeg_turbo(&ffmpeg_dir, &target_os, &target_arch);

  // Link FFmpeg libraries
  link_ffmpeg(&ffmpeg_dir, ffmpeg_source, &target_os, None);

  // Re-run if these files or env vars change
  println!("cargo:rerun-if-changed=build.rs");
  println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
  println!("cargo:rerun-if-env-changed=FFMPEG_GITHUB_REPO");
  println!("cargo:rerun-if-env-changed=FFMPEG_RELEASE_TAG");
  println!("cargo:rerun-if-env-changed=FFMPEG_ARCHIVE_SHA256");
  println!("cargo:rerun-if-env-changed=FFMPEG_SKIP_DOWNLOAD");
}

/// Get FFmpeg installation directory
fn get_ffmpeg_dir(target_os: &str, target_arch: &str, target_env: &str) -> (PathBuf, FfmpegSource) {
  // 1. Check for custom FFMPEG_DIR environment variable (explicit override)
  if let Ok(dir) = env::var("FFMPEG_DIR") {
    return (PathBuf::from(dir), FfmpegSource::CustomDir);
  }

  let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
  let target_triple = get_target_triple(target_os, target_arch, target_env);

  // 2. Try bundled FFmpeg in project directory (e.g., ffmpeg-aarch64-apple-darwin/)
  let bundled_target = manifest_dir.join(format!("ffmpeg-{}", target_triple));
  if bundled_target.join("lib/libavcodec.a").exists()
    || bundled_target.join("lib/avcodec.lib").exists()
  {
    println!(
      "cargo:warning=Using bundled FFmpeg at {}",
      bundled_target.display()
    );
    return (bundled_target, FfmpegSource::Archive);
  }

  // Also check legacy platform naming (e.g., ffmpeg/darwin-arm64/)
  let platform = match (target_os, target_arch) {
    ("macos", "aarch64") => "darwin-arm64",
    ("macos", "x86_64") => "darwin-x64",
    ("linux", "x86_64") => "linux-x64",
    ("linux", "aarch64") => "linux-arm64",
    ("windows", "x86_64") => "win32-x64",
    ("windows", "aarch64") => "win32-arm64",
    _ => "unknown",
  };
  let bundled = manifest_dir.join("ffmpeg").join(platform);
  if bundled.exists() {
    return (bundled, FfmpegSource::Archive);
  }

  // 3. Try downloading from GitHub Releases (preferred over system packages)
  if let Some(downloaded) = download_ffmpeg_from_release(&target_triple) {
    return (downloaded, FfmpegSource::Archive);
  }

  // 4. pkg-config on Unix systems
  #[cfg(unix)]
  {
    if let Ok(output) = Command::new("pkg-config")
      .args(["--variable=prefix", "libavcodec"])
      .output()
      && output.status.success()
    {
      let prefix = String::from_utf8_lossy(&output.stdout);
      let path = PathBuf::from(prefix.trim());
      if path.exists() {
        println!(
          "cargo:warning=Using system FFmpeg from pkg-config: {}",
          path.display()
        );
        return (path, FfmpegSource::System);
      }
    }
  }

  // 5. Try common installation paths (last resort for local development)
  let common_paths = match target_os {
    "macos" => vec![
      "/opt/homebrew", // Apple Silicon Homebrew
      "/usr/local",    // Intel Homebrew / manual install
      "/opt/local",    // MacPorts
    ],
    "linux" => vec!["/usr", "/usr/local", "/opt/ffmpeg"],
    "windows" => vec!["C:\\ffmpeg", "C:\\Program Files\\ffmpeg"],
    _ => vec![],
  };

  for path in common_paths {
    let p = PathBuf::from(path);
    if p.join("include/libavcodec/avcodec.h").exists() {
      println!(
        "cargo:warning=Using system FFmpeg from common path: {}",
        p.display()
      );
      return (p, FfmpegSource::System);
    }
  }

  // 6. FAIL - no fallback to building from source
  let repo =
    env::var("FFMPEG_GITHUB_REPO").unwrap_or_else(|_| DEFAULT_FFMPEG_GITHUB_REPO.to_string());
  panic!(
    "FFmpeg not found for target {}-{}.\n\
     \n\
     Options:\n\
     1. Set FFMPEG_DIR environment variable to point to FFmpeg installation\n\
     2. Place pre-built FFmpeg in ./ffmpeg-{} directory\n\
     3. Do not set FFMPEG_SKIP_DOWNLOAD, if there is a release for this target\n\
     4. Install FFmpeg 9 via package manager (e.g., brew install ffmpeg)\n\
     \n\
     Download from: https://github.com/{}/releases",
    target_os, target_arch, target_triple, repo
  );
}

/// Get target triple string
fn get_target_triple(target_os: &str, target_arch: &str, target_env: &str) -> String {
  match target_os {
    "linux" => match (target_arch, target_env) {
      ("x86_64", "gnu") => "x86_64-unknown-linux-gnu",
      ("x86_64", "musl") => "x86_64-unknown-linux-musl",
      ("aarch64", "gnu") => "aarch64-unknown-linux-gnu",
      ("aarch64", "musl") => "aarch64-unknown-linux-musl",
      // For armv7-unknown-linux-gnueabihf, CARGO_CFG_TARGET_ENV is "gnu" (not "gnueabihf")
      // The "gnueabihf" part is the ABI, not the env
      ("arm", "gnu") => "armv7-unknown-linux-gnueabihf",
      _ => "unknown",
    },
    "windows" => match target_arch {
      "x86_64" => "x86_64-pc-windows-msvc",
      "aarch64" => "aarch64-pc-windows-msvc",
      _ => "unknown",
    },
    "macos" => match target_arch {
      "x86_64" => "x86_64-apple-darwin",
      "aarch64" => "aarch64-apple-darwin",
      _ => "unknown",
    },
    _ => "unknown",
  }
  .to_string()
}

/// The pinned FFmpeg release, or the one that `FFMPEG_RELEASE_TAG` names. `None` if there is none for
/// this target, or if nobody wants it. When it cannot be had for another reason, the build stops: an
/// FFmpeg of the system has other codecs and none of our patches, so it has to be asked for.
fn download_ffmpeg_from_release(target: &str) -> Option<PathBuf> {
  if env::var("FFMPEG_SKIP_DOWNLOAD").unwrap_or_default() == "1" || target == "unknown" {
    return None;
  }

  let is_windows = target.contains("windows");
  let extension = if is_windows { "zip" } else { "tar.gz" };
  let archive_name = format!("ffmpeg-{target}.{extension}");
  let repo =
    env::var("FFMPEG_GITHUB_REPO").unwrap_or_else(|_| DEFAULT_FFMPEG_GITHUB_REPO.to_string());
  let release_tag =
    env::var("FFMPEG_RELEASE_TAG").unwrap_or_else(|_| DEFAULT_FFMPEG_RELEASE_TAG.to_string());
  let expected_sha256 = expected_ffmpeg_archive_sha256(&repo, &release_tag, &archive_name);

  let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
  let ffmpeg_dir = out_dir.join("ffmpeg");
  let release_marker = ffmpeg_dir.join(".release-tag");
  let release_marker_value = format!("{release_tag}\nsha256:{expected_sha256}");
  let library = if is_windows {
    "lib/avcodec.lib"
  } else {
    "lib/libavcodec.a"
  };
  let is_cached = fs::read_to_string(&release_marker)
    .is_ok_and(|cached| cached.trim() == release_marker_value)
    && ffmpeg_dir.join(library).exists();
  if is_cached {
    println!(
      "cargo:warning=Using cached FFmpeg at {}",
      ffmpeg_dir.display()
    );
    return Some(ffmpeg_dir);
  }

  let url = format!("https://github.com/{repo}/releases/download/{release_tag}/{archive_name}");
  println!("cargo:warning=Downloading FFmpeg from {url}");
  let archive_path = out_dir.join(&archive_name);
  let give_up = |reason: String| -> ! {
    let _ = fs::remove_file(&archive_path);
    panic!(
      "No FFmpeg from {url}: {reason}\n\
       \n\
       Try again, or download it and set FFMPEG_DIR to the directory that it unpacks to.\n\
       FFMPEG_SKIP_DOWNLOAD=1 takes the FFmpeg 9 of the system, which may lack codecs and patches."
    )
  };

  // Not `--retry`, which gives up when the connection breaks. Every system that this builds on has curl.
  let mut waits = [2, 4, 8].into_iter();
  loop {
    let curl = Command::new("curl")
      .args(["--location", "--fail", "--show-error", "--silent"])
      .args(["--connect-timeout", "30", "--output"])
      .arg(&archive_path)
      .arg(&url)
      .status();
    match (curl, waits.next()) {
      (Ok(status), _) if status.success() => break,
      (Ok(_), Some(seconds)) => std::thread::sleep(Duration::from_secs(seconds)),
      (Ok(status), None) => give_up(format!("curl ended with {status}")),
      (Err(error), _) => give_up(format!("curl does not run: {error}")),
    }
  }
  match sha256_file(&archive_path) {
    Ok(actual) if actual == expected_sha256 => {}
    Ok(actual) => give_up(format!("its SHA-256 is {actual} and not {expected_sha256}")),
    Err(error) => give_up(format!("it cannot be read: {error}")),
  }

  // What is there is of another release, or not complete.
  let emptied = match fs::remove_dir_all(&ffmpeg_dir) {
    Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
    _ => fs::create_dir_all(&ffmpeg_dir),
  };
  if let Err(error) = emptied {
    give_up(format!("{} is not empty: {error}", ffmpeg_dir.display()));
  }
  let unpacked = if is_windows {
    // PowerShell 7 sets PSModulePath in a way that stops child Windows PowerShell 5.1 from
    // autoloading Microsoft.PowerShell.Archive. Clearing it lets 5.1 rebuild its default path,
    // and passing paths through env vars avoids quoting or wildcard issues in -LiteralPath.
    Command::new("powershell")
      .env_remove("PSModulePath")
      .env("WEBCODECS_ARCHIVE", &archive_path)
      .env("WEBCODECS_DEST", &ffmpeg_dir)
      .args([
        "-NoProfile",
        "-Command",
        "$ErrorActionPreference = 'Stop'; Expand-Archive -LiteralPath $env:WEBCODECS_ARCHIVE -DestinationPath $env:WEBCODECS_DEST -Force",
      ])
      .status()
  } else {
    Command::new("tar")
      .arg("xzf")
      .arg(&archive_path)
      .arg("-C")
      .arg(&ffmpeg_dir)
      .status()
  };
  match unpacked {
    Ok(status) if status.success() => {}
    Ok(status) => give_up(format!("unpacking it ended with {status}")),
    Err(error) => give_up(format!("nothing unpacks it: {error}")),
  }
  if let Err(error) = fs::write(&release_marker, &release_marker_value) {
    give_up(format!("{} is not writable: {error}", ffmpeg_dir.display()));
  }
  let _ = fs::remove_file(&archive_path);
  println!("cargo:warning=FFmpeg extracted to {}", ffmpeg_dir.display());
  Some(ffmpeg_dir)
}

/// The digest of an archive of the pinned release. For any other the digest has to be given.
fn expected_ffmpeg_archive_sha256(repo: &str, release_tag: &str, archive_name: &str) -> String {
  if let Ok(value) = env::var("FFMPEG_ARCHIVE_SHA256") {
    let normalized = value.trim().to_ascii_lowercase();
    if normalized.len() == 64 && normalized.bytes().all(|byte| byte.is_ascii_hexdigit()) {
      return normalized;
    }
    panic!("FFMPEG_ARCHIVE_SHA256 must contain exactly 64 hexadecimal digits");
  }
  let is_pinned = repo == DEFAULT_FFMPEG_GITHUB_REPO && release_tag == DEFAULT_FFMPEG_RELEASE_TAG;
  DEFAULT_FFMPEG_ARCHIVE_SHA256
    .iter()
    .find_map(|(name, digest)| (is_pinned && *name == archive_name).then(|| digest.to_string()))
    .unwrap_or_else(|| {
      panic!(
        "Set FFMPEG_ARCHIVE_SHA256 to the digest of {archive_name} in {repo}, release {release_tag}"
      )
    })
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
  let mut file = fs::File::open(path)?;
  let mut hasher = Sha256::new();
  let mut buffer = [0u8; 64 * 1024];
  loop {
    let count = file.read(&mut buffer)?;
    if count == 0 {
      break;
    }
    hasher.update(&buffer[..count]);
  }
  // `sha2` 0.11 returns a `hybrid-array` `Array`, which no longer implements
  // `LowerHex`, so the digest is rendered byte by byte.
  let digest = hasher.finalize();
  let mut hex = String::with_capacity(digest.len() * 2);
  for byte in digest {
    write!(hex, "{byte:02x}").expect("writing to a String never fails");
  }
  Ok(hex)
}

/// Compile the C accessor library
fn compile_accessors(ffmpeg_dir: &Path, target_os: &str) {
  let include_dir = ffmpeg_dir.join("include");

  let mut build = cc::Build::new();
  build
    .file("src/ffi/accessors.c")
    .file("src/ffi/picture_buffer.c")
    .include(&include_dir)
    .warnings(true)
    .extra_warnings(true);

  if target_os == "macos" {
    build.flag("-Wno-deprecated-declarations");
  }

  // Compile
  build.compile("ffmpeg_accessors");

  println!("cargo:rerun-if-changed=src/ffi/accessors.c");
  println!("cargo:rerun-if-changed=src/ffi/picture_buffer.c");
}

/// Compile the libjpeg-turbo that Chrome ships (vendor/libjpeg-turbo, synced by
/// tools/sync-libjpeg-turbo.mjs) and Blink's JPEG decoder on it (src/ffi/jpeg_blink.c).
/// Like Chromium's BUILD.gn: no arithmetic decoding (jconfig.h), the 8-bit library plus the
/// 12- and 16-bit objects that jdmaster.c links, and on x86_64, aarch64 and arm the SIMD code
/// Chrome runs there (NASM SSE2/AVX2 picked at run time, Neon intrinsics). On corrupt data
/// Chrome's SIMD IDCT gives other bytes than the C one, so those targets never build C only.
fn compile_libjpeg_turbo(ffmpeg_dir: &Path, target_os: &str, target_arch: &str) {
  let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
  let vendor = manifest_dir.join("vendor/libjpeg-turbo");
  let src = vendor.join("src");
  let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap()).join("libjpeg-turbo");
  fs::create_dir_all(&out_dir).expect("libjpeg-turbo build directory");
  let pin =
    fs::read_to_string(vendor.join("CHROMIUM_PIN")).expect("vendor/libjpeg-turbo/CHROMIUM_PIN");
  let sources = |key: &str| -> Vec<&str> {
    pin
      .lines()
      .find_map(|line| line.strip_prefix(key))
      .unwrap_or_else(|| panic!("CHROMIUM_PIN has no {key} line"))
      .split_whitespace()
      .collect()
  };
  let simd = matches!(target_arch, "x86_64" | "aarch64" | "arm")
    .then(|| sources(&format!("simd-{target_arch}: ")));
  let neon = matches!(target_arch, "aarch64" | "arm");

  let mut base = cc::Build::new();
  base.include(&src);
  // jconfigint.h picks the 64-bit Huffman bit buffer from __WORDSIZE, which musl's <stdint.h>
  // does not define. Give 64-bit musl the buffer that Chrome's 64-bit builds use.
  if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("musl")
    && env::var("CARGO_CFG_TARGET_POINTER_WIDTH").as_deref() == Ok("64")
  {
    base.define("__WORDSIZE", Some("64"));
  }
  // Give every libjpeg global our own prefix, so that this copy cannot clash with another
  // libjpeg in the link or in the process (a system one, jpegli, Chromium's own in Electron).
  // Chromium's jpeglibmangler.h lists them as `#define name chromium_name`, all but
  // jpeg_natural_order and the SIMD names (jsimd_*, jconst_*, jpeg_simd_cpu_support) that
  // the SIMD headers declare. A forced-include header holds the list, which as -D flags would
  // make every compile line tens of KB long.
  let mangler = fs::read_to_string(src.join("jpeglibmangler.h")).expect("jpeglibmangler.h");
  let mut names: Vec<String> = mangler
    .lines()
    .filter_map(|line| {
      let mut words = line.strip_prefix("#define ")?.split_whitespace();
      let name = words.next()?;
      (words.next()? == format!("chromium_{name}")).then(|| name.to_string())
    })
    .chain(["jpeg_natural_order".into(), "jpeg_simd_cpu_support".into()])
    .collect();
  for header in ["src/jsimd.h", "src/jsimddct.h", "simd/jsimd.h"] {
    let text = fs::read_to_string(vendor.join(header)).expect("libjpeg-turbo SIMD header");
    names.extend(
      text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| word.starts_with("jsimd_") || word.starts_with("jconst_"))
        .map(str::to_string),
    );
  }
  names.sort();
  names.dedup();
  let prefix = out_dir.join("prefix.h");
  let defines: String = names
    .iter()
    .map(|name| format!("#define {name} webcodecs_{name}\n"))
    .collect();
  fs::write(&prefix, defines).expect("libjpeg-turbo prefix.h");
  if base.get_compiler().is_like_msvc() {
    base.flag(format!("/FI{}", prefix.display()));
  } else {
    base.flag("-include").flag(&prefix);
  }

  base.define("NO_GETENV", None).define("NO_PUTENV", None);

  // Chromium's simd target: the dispatcher (jsimd.c), the Neon kernels and the NASM objects.
  let mut objects = Vec::new();
  if let Some(files) = &simd {
    let mut build = base.clone();
    build.warnings(false).define("WITH_SIMD", None);
    if neon {
      build
        .define("NEON_INTRINSICS", None)
        .include(vendor.join("simd/arm"));
    }
    // Chromium builds 32-bit Arm with Neon (arm_use_neon) and so assumes it, as does this.
    if target_arch == "arm" {
      build.flag("-mfpu=neon");
    }
    for file in files.iter().filter(|file| file.ends_with(".c")) {
      build.file(vendor.join(file));
    }
    objects.extend(build.compile_intermediates());
    if !neon {
      objects.extend(assemble_libjpeg_turbo(&vendor, files, target_os, &out_dir));
    }
  }

  // The decoder first: the linker reads it before the library it calls.
  base
    .clone()
    .file("src/ffi/jpeg_blink.c")
    .include(ffmpeg_dir.join("include"))
    .warnings(true)
    .extra_warnings(true)
    .compile("jpeg_blink");

  // The 12- and 16-bit objects are the same sources with BITS_IN_JSAMPLE=12/16, without SIMD.
  // A wrapper file per source gives each object its own name in the one archive.
  let mut lib = base.clone();
  lib.warnings(false);
  for bits in [12, 16] {
    for name in sources(&format!("bits{bits}: ")) {
      let wrapper = out_dir.join(format!("{name}-{bits}.c"));
      fs::write(
        &wrapper,
        format!("#define BITS_IN_JSAMPLE {bits}\n#include \"{name}.c\"\n"),
      )
      .expect("libjpeg-turbo wrapper");
      lib.file(wrapper);
    }
  }
  objects.extend(lib.compile_intermediates());

  // The 8-bit library, with Chromium's libjpeg_simd_config where there is SIMD.
  let mut lib = base;
  lib.warnings(false);
  if simd.is_some() {
    lib.define("WITH_SIMD", None);
    lib.define(
      if neon {
        "NEON_INTRINSICS"
      } else {
        "USE_CLZ_INTRINSIC"
      },
      None,
    );
  }
  for name in sources("bits8: ") {
    lib.file(src.join(format!("{name}.c")));
  }
  lib.objects(objects).compile("jpeg_turbo");

  println!("cargo:rerun-if-changed=src/ffi/jpeg_blink.c");
  watch_tree(&vendor);
}

fn watch_tree(root: &Path) {
  let mut files = Vec::new();
  let mut stack = vec![root.to_path_buf()];
  while let Some(dir) = stack.pop() {
    let entries = fs::read_dir(&dir)
      .unwrap_or_else(|error| panic!("failed to read {}: {error}", dir.display()));
    for entry in entries {
      let entry = entry.expect("dir entry");
      let path = entry.path();
      if path.is_dir() {
        stack.push(path);
      } else {
        files.push(path);
      }
    }
  }
  files.sort();
  for path in files {
    println!("cargo:rerun-if-changed={}", path.display());
  }
}

/// Assemble libjpeg-turbo's x86_64 SIMD code (the .asm files in `files`) with NASM and the
/// flags of Chromium's nasm_assemble.gni and BUILD.gn. Our prefix goes on every symbol with
/// --gprefix, or on Mach-O through jsimdext.inc's EXTN macro (which adds the underscore).
fn assemble_libjpeg_turbo(
  vendor: &Path,
  files: &[&str],
  target_os: &str,
  out_dir: &Path,
) -> Vec<PathBuf> {
  println!("cargo:rerun-if-env-changed=NASM");
  println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
  let nasm = env::var_os("NASM").unwrap_or_else(|| "nasm".into());
  let mut flags: Vec<String> = match target_os {
    "macos" => {
      let extn = out_dir.join("prefix.inc");
      fs::write(&extn, "%define EXTN(name) _webcodecs_ %+ name\n").expect("prefix.inc");
      // LC_BUILD_VERSION: the minimum macOS of the link (rustc's default if unset), with
      // commas. NASM needs a minor version, which rustc lets MACOSX_DEPLOYMENT_TARGET leave
      // out. NASM before 3.00 ignores this pragma, and ld then warns.
      let macos = env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| "10.12".into());
      let macos = if macos.contains('.') {
        macos.replace('.', ",")
      } else {
        format!("{macos},0")
      };
      vec![
        "-fmacho64".into(),
        "--pragma".into(),
        format!("macho build_version macos,{macos}"),
        "-DMACHO".into(),
        "-P".into(),
        extn.display().to_string(),
      ]
    }
    "windows" => ["-fwin64", "-DMSVC", "-DWIN64", "--gprefix", "webcodecs_"]
      .map(String::from)
      .to_vec(),
    _ => ["-felf64", "-DELF", "--gprefix", "webcodecs_"]
      .map(String::from)
      .to_vec(),
  };
  flags.extend([
    "-D__x86_64__".into(),
    "-DPIC".into(),
    "--reproducible".into(),
    format!("-I{}/", vendor.join("simd/nasm").display()),
    format!("-I{}/", vendor.join("simd/x86_64").display()),
  ]);
  let extension = if target_os == "windows" { "obj" } else { "o" };
  files
    .iter()
    .filter(|file| file.ends_with(".asm"))
    .map(|file| {
      let object = out_dir.join(
        Path::new(file)
          .with_extension(extension)
          .file_name()
          .unwrap(),
      );
      let status = Command::new(&nasm)
        .args(&flags)
        .arg("-o")
        .arg(&object)
        .arg(vendor.join(file))
        .status()
        .unwrap_or_else(|err| {
          panic!(
            "Cannot run NASM ({err}). libjpeg-turbo's x86_64 SIMD code needs it: install nasm \
             or set NASM to its path. Without the SIMD code corrupt JPEGs would decode to \
             other bytes than in Chrome."
          )
        });
      assert!(
        status.success(),
        "NASM failed on {file}. It needs NASM 2.15.05 or newer (older ones lack --reproducible)."
      );
      object
    })
    .collect()
}

/// Link FFmpeg libraries (static only)
fn link_ffmpeg(
  ffmpeg_dir: &Path,
  ffmpeg_source: FfmpegSource,
  target_os: &str,
  extra_lib_dir: Option<&PathBuf>,
) {
  let lib_dir = ffmpeg_dir.join("lib");

  // Always use static linking - panic if static libs not found
  link_static_ffmpeg(&lib_dir, ffmpeg_source, target_os, extra_lib_dir);

  // Platform-specific system libraries
  link_platform_libraries(target_os);
}

/// Link FFmpeg statically using full paths to .a files
fn link_static_ffmpeg(
  lib_dir: &Path,
  ffmpeg_source: FfmpegSource,
  target_os: &str,
  extra_lib_dir: Option<&PathBuf>,
) {
  // Get target architecture for platform-specific library selection
  let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
  let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
  let is_cross_compiling = match (env::var("TARGET"), env::var("HOST")) {
    (Ok(target), Ok(host)) => target != host,
    _ => false,
  };
  let allow_linux_system_paths = target_os == "linux"
    && !is_cross_compiling
    && matches!(
      ffmpeg_source,
      FfmpegSource::System | FfmpegSource::CustomDir
    );

  // Get codec library paths, with lib_dir as highest priority
  let mut codec_lib_paths =
    get_codec_library_paths(target_os, &target_arch, allow_linux_system_paths);
  // Insert lib_dir at the front so downloaded/bundled FFmpeg libs are found first
  codec_lib_paths.insert(0, lib_dir.to_path_buf());
  // Add extra lib dir (e.g., downloaded macOS static libs) if provided
  if let Some(extra_dir) = extra_lib_dir {
    codec_lib_paths.insert(1, extra_dir.join("lib"));
  }

  // FFmpeg core libraries - link using full paths
  let ffmpeg_libs = ["avformat", "avcodec", "avutil", "swscale", "swresample"];

  for lib in &ffmpeg_libs {
    // Try different naming conventions (Unix .a and Windows .lib)
    let possible_names = [
      format!("lib{}.a", lib), // Unix: libavcodec.a
      format!("{}.lib", lib),  // Windows MSVC: avcodec.lib
    ];

    let static_lib = possible_names
      .iter()
      .map(|name| lib_dir.join(name))
      .find(|path| path.exists());

    if let Some(path) = static_lib {
      // Use link-arg to specify full path - this forces static linking
      println!("cargo:rustc-link-arg={}", path.display());
      // Cargo does not notice by itself that another build has replaced the library
      println!("cargo:rerun-if-changed={}", path.display());
    } else {
      panic!(
        "Static library for {} not found at {}. \
         Static linking is required. Please install FFmpeg with static libraries \
         or set FFMPEG_DIR to point to an FFmpeg installation with static libs. \
         Looked for: {:?}",
        lib,
        lib_dir.display(),
        possible_names
      );
    }
  }

  // Codec libraries - order matters for linking
  // Required libraries first, then optional
  //
  // Note: On Windows x64 MSVC, we use rav1e instead of libaom for AV1 encoding
  // because libaom crashes with CVE-2025-8879 related issues on MSVC.
  // See: https://github.com/aspect-build/rules_js/issues/2376
  let is_windows_msvc_x64 =
    target_os == "windows" && target_arch == "x86_64" && target_env == "msvc";

  // Work around duplicate Rust runtime symbols when linking rav1e.lib on Windows MSVC.
  // rav1e is a Rust staticlib that includes rust_eh_personality, which conflicts with
  // our own Rust runtime. /FORCE:MULTIPLE tells MSVC linker to accept duplicate symbols.
  // See: https://github.com/rust-lang/rust/issues/129020
  if is_windows_msvc_x64 {
    println!("cargo:rustc-link-arg=/FORCE:MULTIPLE");
  }

  let codec_libs: Vec<(&str, bool)> = vec![
    // Core video codec libraries (required)
    ("x264", true), // H.264
    ("x265", true), // H.265/HEVC
    ("vpx", true),  // VP8/VP9
    // AV1: Use rav1e on Windows x64 MSVC (libaom crashes), aom elsewhere
    ("aom", !is_windows_msvc_x64), // AV1 (required except on Windows x64 MSVC)
    ("rav1e", is_windows_msvc_x64), // AV1 encoder (required on Windows x64 MSVC)
    // Optional codec libraries
    // AV1 decoder (required on Windows x64 MSVC). Elsewhere FFmpeg decodes with libaom if the
    // archive does not have it.
    ("dav1d", is_windows_msvc_x64),
    ("SvtAv1Enc", false), // SVT-AV1 encoder
    ("xvidcore", false),  // Xvid MPEG-4
    // Image format libraries
    ("webp", false),      // WebP support
    ("webpmux", false),   // WebP muxer
    ("webpdemux", false), // WebP demuxer
    ("sharpyuv", false),  // WebP YUV conversion
    // JPEG XL support - built on all platforms via build-ffmpeg tool
    // Link order matters: jxl depends on hwy, brotli, lcms2. FFmpeg also uses the thread pool of
    // jxl_threads, but gets the one in src/codec/jxl_threads.rs.
    ("jxl", true),          // libjxl core
    ("jxl_cms", false),     // libjxl color management - optional
    ("hwy", true),          // Highway SIMD library
    ("brotlienc", true),    // Brotli encoder
    ("brotlidec", true),    // Brotli decoder
    ("brotlicommon", true), // Brotli common
    ("lcms2", true),        // Little CMS 2
    // Text/subtitle libraries
    ("aribb24", false), // ARIB STD-B24 decoder
    // Other optional libraries
    ("mp3lame", false),   // MP3 encoder
    ("mpghip", false),    // MP3 decoder (required by mp3lame on Windows/vcpkg)
    ("opus", false),      // Opus audio codec
    ("vorbis", false),    // Vorbis audio
    ("vorbisenc", false), // Vorbis encoder
    ("ogg", false),       // Ogg container (required by vorbis)
    ("theora", false),    // Theora video
    ("speex", false),     // Speex audio
    ("soxr", false),      // SoX resampler
    ("snappy", false),    // Snappy compression
    ("zimg", false),      // Z image processing library
    // Compression library (built by build-ffmpeg for Linux, vcpkg for Windows)
    ("zlib", false), // zlib compression (required for PNG decoder)
    ("z", false),    // zlib on some systems uses 'libz.a' naming
  ];

  let mut linked_x265 = false;
  let mut linked_jxl = false;

  // On Linux, we need --whole-archive for codec libraries because FFmpeg uses
  // function pointer tables to reference codecs. Without --whole-archive, the
  // linker won't pull in symbols like VP8GetInfo that aren't directly referenced.
  // This applies to both GNU (glibc) and musl environments.
  let use_whole_archive = target_os == "linux";

  // Collect all codec library paths first (for --whole-archive grouping)
  let mut codec_paths: Vec<PathBuf> = Vec::new();

  for (lib, required) in &codec_libs {
    if let Some(path) = find_static_lib_path(lib, &codec_lib_paths) {
      codec_paths.push(path);
      if *lib == "x265" {
        linked_x265 = true;
      }
      if *lib == "jxl" {
        linked_jxl = true;
      }
    } else if *required {
      panic!(
        "Required static library for '{}' not found. \
         Static linking is required. Searched paths: {:?}",
        lib, codec_lib_paths
      );
    }
    // Optional libraries are silently skipped if not found
  }

  // Link libgcc FIRST for armv7 - must come BEFORE --whole-archive block.
  // libaom uses Highway SIMD library which generates f16 conversion code on ARM NEON.
  // On ARMv7, these conversions require __gnu_f2h_ieee from libgcc.
  // Static linker is order-sensitive: libgcc must appear BEFORE libaom.
  if target_arch == "arm" && target_os == "linux" {
    let cc = env::var("CC").unwrap_or_else(|_| "gcc".to_string());
    if let Ok(output) = Command::new(&cc).arg("-print-libgcc-file-name").output()
      && output.status.success()
    {
      let libgcc_path = String::from_utf8_lossy(&output.stdout);
      let libgcc_path = libgcc_path.trim();
      if !libgcc_path.is_empty() && Path::new(libgcc_path).exists() {
        println!("cargo:rustc-link-arg={}", libgcc_path);
      }
    }
  }

  // Link codec libraries with --whole-archive on Linux
  if use_whole_archive && !codec_paths.is_empty() {
    println!("cargo:rustc-link-arg=-Wl,--whole-archive");
  }

  for path in &codec_paths {
    println!("cargo:rustc-link-arg={}", path.display());
    println!("cargo:rerun-if-changed={}", path.display());
  }

  if use_whole_archive && !codec_paths.is_empty() {
    println!("cargo:rustc-link-arg=-Wl,--no-whole-archive");
  }

  // x265 and libjxl need a C++ runtime. The archives for Linux are built with Zig, so it is libc++,
  // except for armv7, whose archive is built with GCC
  if linked_x265 || linked_jxl {
    match target_os {
      "macos" => println!("cargo:rustc-link-lib=c++"),
      "linux" => {
        if target_arch == "arm" {
          // It has to follow the archives. The linker drops a library that nothing before it
          // needs, and the addon then loads only into a process that brings libstdc++ itself.
          println!("cargo:rustc-link-arg=-lstdc++");
        } else if target_env == "musl" {
          println!("cargo:rustc-link-lib=stdc++");
        } else {
          // Link libc++ and its ABI dependency statically using explicit full paths.
          // We can't use rustc-link-lib because the napi-rs cross-compilation toolchain
          // has its own sysroot and doesn't respect our -L paths.
          // Using rustc-link-arg with full paths bypasses library search entirely.
          //
          // Try multiarch path first (what cross toolchains expect), then installed LLVM dirs
          let multiarch_dir = if target_arch == "x86_64" {
            "/usr/lib/x86_64-linux-gnu"
          } else {
            "/usr/lib/aarch64-linux-gnu"
          };
          let llvm_dirs = find_llvm_dirs();

          let libcpp =
            find_linux_llvm_lib(multiarch_dir, &llvm_dirs, "libc++.a").unwrap_or_else(|| {
              panic!(
                "libc++.a not found in {} or /usr/lib/llvm-*/lib. Install libc++-dev package.",
                multiarch_dir
              );
            });
          let libcppabi =
            find_linux_llvm_lib(multiarch_dir, &llvm_dirs, "libc++abi.a").unwrap_or_else(|| {
              panic!(
                "libc++abi.a not found in {} or /usr/lib/llvm-*/lib. Install libc++abi-dev package.",
                multiarch_dir
              );
            });

          println!("cargo:warning=Using libc++ from: {}", libcpp.display());
          println!("cargo:rustc-link-arg={}", libcpp.display());
          println!("cargo:rustc-link-arg={}", libcppabi.display());

          // On aarch64, LLVM uses outline atomics by default for compatibility with
          // older ARM64 CPUs without LSE (Large System Extensions). This generates
          // calls to helper functions like __aarch64_ldadd4_acq_rel.
          //
          // IMPORTANT: GCC's libatomic does NOT provide these symbols!
          // - GCC libatomic uses: __atomic_fetch_add_4 (C11 atomics API)
          // - LLVM generates: __aarch64_ldadd4_acq_rel (LLVM outline atomics)
          // These are incompatible ABIs. We MUST use LLVM's libclang_rt.builtins.
          if target_arch == "aarch64" {
            let clang_rt_path = find_linux_aarch64_clang_rt(&llvm_dirs).unwrap_or_else(|| {
              panic!(
                "libclang_rt.builtins-aarch64.a not found via clang or under /usr/lib/llvm-*. \
                 Install libclang-rt-dev (or libclang-rt-18-dev) package."
              );
            });
            println!(
              "cargo:warning=Using compiler-rt builtins from: {}",
              clang_rt_path.display()
            );
            println!("cargo:rustc-link-arg={}", clang_rt_path.display());
          }
        }
      }
      "windows" => {
        // MSVC uses msvcrt automatically, but we need to ensure C++ runtime is linked
        // For static linking with MSVC, the runtime is usually already included
      }
      _ => {}
    }
  }
}

/// Scan `/usr/lib/llvm-*` directories and return `(major_version, path)` sorted highest-first.
fn find_llvm_dirs() -> Vec<(u32, PathBuf)> {
  let mut dirs: Vec<(u32, PathBuf)> = fs::read_dir("/usr/lib")
    .into_iter()
    .flatten()
    .flatten()
    .filter_map(|entry| {
      let name = entry.file_name();
      let name = name.to_str()?;
      let version = name.strip_prefix("llvm-")?.parse::<u32>().ok()?;
      let path = entry.path();
      path.is_dir().then_some((version, path))
    })
    .collect();
  dirs.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
  dirs
}

fn find_linux_llvm_lib(
  multiarch_dir: &str,
  llvm_dirs: &[(u32, PathBuf)],
  filename: &str,
) -> Option<PathBuf> {
  let multiarch = Path::new(multiarch_dir).join(filename);
  if multiarch.exists() {
    return Some(multiarch);
  }
  for (_, llvm_dir) in llvm_dirs {
    let candidate = llvm_dir.join("lib").join(filename);
    if candidate.exists() {
      return Some(candidate);
    }
  }
  let fallback = Path::new("/usr/lib/llvm-18/lib").join(filename);
  fallback.exists().then_some(fallback)
}

fn find_linux_aarch64_clang_rt(llvm_dirs: &[(u32, PathBuf)]) -> Option<PathBuf> {
  if let Ok(output) = Command::new("clang")
    .arg("--print-file-name=libclang_rt.builtins-aarch64.a")
    .output()
    && output.status.success()
  {
    let candidate = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    if candidate.is_absolute() && candidate.exists() {
      return Some(candidate);
    }
  }

  if let Ok(output) = Command::new("clang").arg("--print-resource-dir").output()
    && output.status.success()
  {
    let resource_dir = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    if resource_dir.is_absolute() {
      for rel in [
        "lib/linux/libclang_rt.builtins-aarch64.a",
        "lib/aarch64-unknown-linux-gnu/libclang_rt.builtins.a",
      ] {
        let candidate = resource_dir.join(rel);
        if candidate.exists() {
          return Some(candidate);
        }
      }
    }
  }

  for (major, llvm_dir) in llvm_dirs {
    let clang_base = llvm_dir.join("lib/clang");
    let direct = clang_base
      .join(major.to_string())
      .join("lib/linux/libclang_rt.builtins-aarch64.a");
    if direct.exists() {
      return Some(direct);
    }

    let mut subdirs: Vec<PathBuf> = fs::read_dir(&clang_base)
      .into_iter()
      .flatten()
      .flatten()
      .map(|entry| entry.path())
      .filter(|path| path.is_dir())
      .collect();
    subdirs.sort();
    subdirs.reverse();
    for subdir in subdirs {
      for rel in [
        "lib/linux/libclang_rt.builtins-aarch64.a",
        "lib/aarch64-unknown-linux-gnu/libclang_rt.builtins.a",
      ] {
        let candidate = subdir.join(rel);
        if candidate.exists() {
          return Some(candidate);
        }
      }
    }
  }

  let fallback =
    PathBuf::from("/usr/lib/llvm-18/lib/clang/18/lib/linux/libclang_rt.builtins-aarch64.a");
  fallback.exists().then_some(fallback)
}

/// Get codec library search paths
fn get_codec_library_paths(
  target_os: &str,
  target_arch: &str,
  allow_linux_system_paths: bool,
) -> Vec<PathBuf> {
  let mut paths = Vec::new();

  // Add paths from LIBRARY_PATH environment variable (Unix) or LIB (Windows)
  let (lib_path_var, separator) = if target_os == "windows" {
    ("LIB", ';')
  } else {
    ("LIBRARY_PATH", ':')
  };

  if let Ok(lib_path) = env::var(lib_path_var) {
    for path in lib_path.split(separator).filter(|p| !p.is_empty()) {
      paths.push(PathBuf::from(path));
    }
  }

  // On Linux, codec libraries are linked with `-Wl,--whole-archive`. When using a
  // self-contained archive or cross-compiling, do not search host `/usr/lib*` directories,
  // which could pull in unrelated or wrong-architecture host static libraries.
  if target_os == "linux" && !allow_linux_system_paths {
    return paths;
  }

  // Add common paths based on OS
  match target_os {
    "macos" => {
      paths.push(PathBuf::from("/opt/homebrew/lib"));
      paths.push(PathBuf::from("/usr/local/lib"));
      paths.push(PathBuf::from("/opt/local/lib"));
    }
    "linux" => {
      paths.push(PathBuf::from("/usr/lib"));
      paths.push(PathBuf::from("/usr/local/lib"));
      match target_arch {
        "x86_64" => paths.push(PathBuf::from("/usr/lib/x86_64-linux-gnu")),
        "aarch64" => paths.push(PathBuf::from("/usr/lib/aarch64-linux-gnu")),
        _ => {}
      }
    }
    "windows" => {
      // Common Windows FFmpeg install locations
      paths.push(PathBuf::from("C:\\ffmpeg\\lib"));
      paths.push(PathBuf::from("C:\\Program Files\\ffmpeg\\lib"));
    }
    _ => {}
  }

  paths.push(PathBuf::from("ffmpeg-build/lib"));

  if let Ok(brew_prefix) = env::var("HOMEBREW_PREFIX") {
    paths.push(PathBuf::from(brew_prefix).join("lib"));
  }

  // Add FFmpeg lib dir if set
  if let Ok(ffmpeg_dir) = env::var("FFMPEG_DIR") {
    paths.push(PathBuf::from(ffmpeg_dir).join("lib"));
  }

  paths
}

/// Find static library path if it exists (handles both Unix .a and Windows .lib formats)
fn find_static_lib_path(name: &str, paths: &[PathBuf]) -> Option<PathBuf> {
  // Try different naming conventions
  let possible_names = vec![
    format!("lib{}.a", name),          // Unix: libfoo.a
    format!("{}.lib", name),           // Windows MSVC: foo.lib
    format!("{}.a", name),             // Some libs: foo.a
    format!("lib{}.lib", name),        // Windows: libfoo.lib
    format!("{}-static.lib", name),    // vcpkg static: foo-static.lib
    format!("lib{}-static.lib", name), // vcpkg static: libfoo-static.lib
  ];

  for path in paths {
    for static_name in &possible_names {
      let full_path = path.join(static_name);
      if full_path.exists() {
        return Some(full_path);
      }
    }
  }
  None
}

/// Link platform-specific system libraries
fn link_platform_libraries(target_os: &str) {
  match target_os {
    "macos" => {
      // macOS frameworks for hardware acceleration
      let frameworks = [
        "VideoToolbox",
        "CoreMedia",
        "CoreVideo",
        "CoreFoundation",
        "Security",
        "AudioToolbox",
        "CoreServices",
      ];

      for framework in &frameworks {
        println!("cargo:rustc-link-lib=framework={}", framework);
      }

      // System libraries
      println!("cargo:rustc-link-lib=z");
      println!("cargo:rustc-link-lib=bz2");
      println!("cargo:rustc-link-lib=iconv");
      println!("cargo:rustc-link-lib=lzma");

      // Force-link the compiler runtime function for __builtin_available.
      // When LTO is enabled, this symbol can be incorrectly marked as unused
      // and not linked, causing crashes in FFmpeg's VideoToolbox code that
      // uses __builtin_available(macOS 12.0, ...) for API version checks.
      // We link libclang_rt.osx.a which contains ___isPlatformVersionAtLeast.
      let mut clang_rt_found = false;

      // Prefer clang's own resource dir, which works for both Xcode.app and Command Line Tools.
      if let Ok(output) = Command::new("xcrun")
        .args(["clang", "--print-resource-dir"])
        .output()
        && output.status.success()
      {
        let resource_dir = String::from_utf8_lossy(&output.stdout);
        let resource_dir = resource_dir.trim();
        if !resource_dir.is_empty() {
          let clang_rt_path = Path::new(resource_dir).join("lib/darwin/libclang_rt.osx.a");
          if clang_rt_path.exists() {
            println!("cargo:rustc-link-arg={}", clang_rt_path.display());
            clang_rt_found = true;
          }
        }
      }

      if !clang_rt_found {
        // Fallback: find the clang runtime library path via xcode-select
        let developer_dir = Command::new("xcode-select")
          .args(["-p"])
          .output()
          .ok()
          .filter(|o| o.status.success())
          .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
          .unwrap_or_else(|| "/Applications/Xcode.app/Contents/Developer".to_string());

        // Get the clang version from the toolchain
        if let Ok(clang_output) = Command::new("xcrun").args(["clang", "--version"]).output()
          && clang_output.status.success()
        {
          let version_str = String::from_utf8_lossy(&clang_output.stdout);
          // Extract version number (e.g., "clang version 17.0.0" -> "17")
          if let Some(ver_line) = version_str.lines().next()
            && let Some(ver_start) = ver_line.find("version ")
          {
            let ver_part = &ver_line[ver_start + 8..];
            if let Some(major_end) = ver_part.find('.') {
              let major_version = &ver_part[..major_end];
              let clang_rt_path = format!(
                "{}/Toolchains/XcodeDefault.xctoolchain/usr/lib/clang/{}/lib/darwin/libclang_rt.osx.a",
                developer_dir, major_version
              );
              if Path::new(&clang_rt_path).exists() {
                println!("cargo:rustc-link-arg={}", clang_rt_path);
                clang_rt_found = true;
              }
            }
          }
        }

        // Fallback: try to find any version in the clang lib directory
        if !clang_rt_found {
          for clang_lib_base in [
            format!(
              "{}/Toolchains/XcodeDefault.xctoolchain/usr/lib/clang",
              developer_dir
            ),
            format!("{}/usr/lib/clang", developer_dir),
          ] {
            if let Ok(entries) = fs::read_dir(&clang_lib_base) {
              for entry in entries.flatten() {
                let path = entry.path().join("lib/darwin/libclang_rt.osx.a");
                if path.exists() {
                  println!("cargo:rustc-link-arg={}", path.display());
                  clang_rt_found = true;
                  break;
                }
              }
            }
            if clang_rt_found {
              break;
            }
          }
        }
      }

      if !clang_rt_found {
        println!(
          "cargo:warning=Could not find libclang_rt.osx.a - VideoToolbox __builtin_available checks may fail at runtime"
        );
      }
    }

    "linux" => {
      // Basic system libraries
      // Note: zlib is linked via codec_libs (built by build-ffmpeg)
      println!("cargo:rustc-link-lib=m");
      println!("cargo:rustc-link-lib=pthread");
      println!("cargo:rustc-link-lib=dl");
    }

    "windows" => {
      // Windows system libraries required by FFmpeg and rav1e
      // Based on rust-ffmpeg-sys requirements + rav1e dependencies
      let libs = [
        "bcrypt",   // Cryptography
        "ole32",    // COM/OLE
        "oleaut32", // OLE Automation
        "user32",   // Windows API
        "gdi32",    // Graphics Device Interface
        "vfw32",    // Video for Windows
        "strmiids", // DirectShow GUIDs
        "shlwapi",  // Shell Lightweight API
        "shell32",  // Shell API
        "ws2_32",   // Windows Sockets
        "secur32",  // Security API
        "advapi32", // Advanced Windows API
        "mfplat",   // Media Foundation Platform
        "mfuuid",   // Media Foundation GUIDs
        "userenv",  // User environment (required by rav1e)
        "ntdll",    // NT runtime (required by rav1e)
      ];

      for lib in &libs {
        println!("cargo:rustc-link-lib={}", lib);
      }
    }

    _ => {
      println!("cargo:warning=Unknown target OS: {}", target_os);
    }
  }
}
