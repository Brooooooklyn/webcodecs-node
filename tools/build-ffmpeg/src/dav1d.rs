//! Builds dav1d, the AV1 decoder. It is the only dependency that uses Meson.

use std::fs;
use std::io;
use std::process::Command;

use crate::BuildContext;

const DAV1D_REPO: &str = "https://code.videolan.org/videolan/dav1d.git";
const DAV1D_BRANCH: &str = "1.5.1";

impl BuildContext {
  pub fn build_dav1d(&self) -> io::Result<()> {
    self.info("Building dav1d...");

    let source = self.source_dir.join("dav1d");
    self.git_clone_at_revision(DAV1D_REPO, DAV1D_BRANCH, &source)?;

    // Meson does not take over changed options into an existing directory
    let build_dir = source.join("_build");
    if build_dir.exists() {
      fs::remove_dir_all(&build_dir)?;
    }
    let machine_file = source.join("_machine.ini");
    fs::write(&machine_file, self.meson_machine_file())?;

    let mut cmd = Command::new("meson");
    cmd
      .arg("setup")
      .arg(if self.target.is_some() {
        "--cross-file"
      } else {
        "--native-file"
      })
      .arg(&machine_file)
      .arg(format!("--prefix={}", self.prefix.display()))
      .args([
        // The default can be lib64, or a directory for the architecture
        "--libdir=lib",
        "--buildtype=release",
        "--default-library=static",
        "-Denable_tools=false",
        "-Denable_tests=false",
      ])
      .arg(&build_dir)
      .arg(&source);
    self.run_command_visible(&mut cmd)?;

    let mut cmd = Command::new("meson");
    cmd
      .args(["compile", "-j", &self.jobs.to_string(), "-C"])
      .arg(&build_dir);
    self.run_command_visible(&mut cmd)?;

    let mut cmd = Command::new("meson");
    cmd.args(["install", "-C"]).arg(&build_dir);
    self.run_command_visible(&mut cmd)?;

    self.info("dav1d built successfully");
    Ok(())
  }

  /// The tools, the flags and, for a cross build, the target.
  ///
  /// Meson ignores CC and CFLAGS for the target of a cross build.
  fn meson_machine_file(&self) -> String {
    let mut c_args = std::env::var("CFLAGS").unwrap_or_default();
    if let Some(version) = self.macos_deployment_target() {
      c_args.push_str(&format!(" -mmacosx-version-min={version}"));
    }

    let mut content = format!(
      "[binaries]\nc = {}\nar = {}\nstrip = {}\n\n[built-in options]\nc_args = {}\n",
      meson_array(&self.get_cc()),
      meson_array(&self.get_ar()),
      meson_array(&self.get_strip()),
      meson_array(&c_args),
    );

    if let Some(cross) = self.cross_config() {
      content.push_str(&format!(
        "\n[host_machine]\nsystem = '{}'\ncpu_family = '{}'\ncpu = '{}'\nendian = 'little'\n",
        cross.ffmpeg_os(),
        cross.ffmpeg_arch(),
        cross.arch,
      ));
    }
    content
  }
}

/// The words of a command line as an array of Meson
fn meson_array(command_line: &str) -> String {
  let words: Vec<String> = command_line
    .split_whitespace()
    .map(|word| format!("'{}'", word.replace('\\', "\\\\").replace('\'', "\\'")))
    .collect();
  format!("[{}]", words.join(", "))
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::path::PathBuf;

  fn context(target: Option<&str>) -> BuildContext {
    let mut context = BuildContext::new(
      PathBuf::from("/output"),
      PathBuf::from("/source"),
      target.map(str::to_string),
      1,
      false,
      false,
      false,
    );
    // Do not depend on the tools of the machine that runs the tests
    context.use_zig = true;
    context.zig_wrapper_dir = Some(PathBuf::from("/source/zig-wrappers"));
    context
  }

  #[test]
  fn machine_file_describes_the_target() {
    for (target, system, family, cpu) in [
      ("x86_64-unknown-linux-gnu", "linux", "x86_64", "x86_64"),
      ("aarch64-unknown-linux-musl", "linux", "aarch64", "aarch64"),
      ("armv7-unknown-linux-gnueabihf", "linux", "arm", "armv7"),
      ("x86_64-unknown-freebsd", "freebsd", "x86_64", "x86_64"),
      ("aarch64-apple-darwin", "darwin", "aarch64", "aarch64"),
    ] {
      let file = context(Some(target)).meson_machine_file();
      let expected =
        format!("[host_machine]\nsystem = '{system}'\ncpu_family = '{family}'\ncpu = '{cpu}'\n");
      assert!(file.contains(&expected), "{target}: {file}");
      assert!(file.contains("ar = ['zig', 'ar']\n"), "{target}: {file}");
      assert_eq!(
        file.contains("-mmacosx-version-min="),
        target.contains("darwin"),
        "{target}: {file}"
      );
    }
  }

  #[test]
  fn native_build_has_no_target() {
    assert!(!context(None).meson_machine_file().contains("host_machine"));
  }

  #[test]
  fn splits_command_lines_into_words() {
    assert_eq!(
      meson_array("/usr/bin/clang -arch  x86_64"),
      "['/usr/bin/clang', '-arch', 'x86_64']"
    );
    assert_eq!(meson_array(""), "[]");
    assert_eq!(meson_array(r"C:\it's"), r"['C:\\it\'s']");
  }
}
