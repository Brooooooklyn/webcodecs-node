//! Checks that all libraries are release builds.
//!
//! Some build systems do not optimize unless they are told to, or keep their
//! assertions, which abort the process. Nothing but the machine code shows it.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

/// Largest share of the instructions that may use the stack. Code without
/// optimization keeps every variable there. That makes 38 to 52 % in the
/// libraries of all targets, and 2 to 21 % with optimization.
const MAX_STACK_SHARE: f64 = 0.30;

/// What a failed assert() calls in glibc, musl, macOS and the CRT of Windows
const ASSERTION_HANDLERS: [&str; 4] = ["__assert_fail", "___assert_rtn", "_wassert", "_assert"];

/// They have no switch for the few assertions that they use. FFmpeg's own ones
/// are not affected by it.
const WITH_ASSERTIONS: [&str; 3] = ["x264", "avcodec", "avformat"];

/// Fail if one of the libraries of an FFmpeg installation is no release build
pub fn check(prefix: &Path) -> io::Result<()> {
  let directory = prefix.join("lib");
  let mut libraries = fs::read_dir(&directory)
    .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", directory.display())))?
    .map(|entry| entry.map(|entry| entry.path()))
    .collect::<io::Result<Vec<_>>>()?;
  libraries.retain(|path| {
    path
      .extension()
      .is_some_and(|extension| extension == "a" || extension == "lib")
  });
  libraries.sort();
  if libraries.is_empty() {
    return Err(io::Error::other(format!(
      "There are no libraries in {}",
      directory.display()
    )));
  }

  let objdump = find_objdump()?;
  let mut problems = Vec::new();
  println!("Instructions that use the stack:");
  for library in &libraries {
    let name = library_name(library);
    let code = Code::of(&objdump, library)?;
    println!("  {name:<20} {:4.1} %", code.stack_share() * 100.0);
    if code.instructions == 0 {
      problems.push(format!("{name} has no code that objdump can read"));
    } else if code.stack_share() > MAX_STACK_SHARE {
      problems.push(format!("{name} was built without optimization"));
    }
    if !WITH_ASSERTIONS.contains(&name.as_str()) && has_assertions(&objdump, library)? {
      problems.push(format!("{name} was built without NDEBUG"));
    }
  }
  if problems.is_empty() {
    return Ok(());
  }
  Err(io::Error::other(format!(
    "Not a release build: {}",
    problems.join(", ")
  )))
}

/// `z` for `libz.a`, `zlib` for `zlib.lib`
fn library_name(path: &Path) -> String {
  let stem = path.file_stem().unwrap_or_default().to_string_lossy();
  stem.strip_prefix("lib").unwrap_or(&stem).to_string()
}

/// The one of LLVM reads the code of all targets
fn find_objdump() -> io::Result<OsString> {
  let candidates = env::var_os("OBJDUMP")
    .into_iter()
    .chain(["llvm-objdump".into(), "objdump".into()]);
  for candidate in candidates {
    let found = Command::new(&candidate)
      .arg("--version")
      .stdout(Stdio::null())
      .stderr(Stdio::null())
      .status();
    if found.is_ok_and(|status| status.success()) {
      return Ok(candidate);
    }
  }
  Err(io::Error::new(
    io::ErrorKind::NotFound,
    "llvm-objdump not found, which checks that the libraries are release builds; \
     set OBJDUMP to its path",
  ))
}

/// Fail early if the check at the end would not work
pub fn check_prerequisites() -> io::Result<()> {
  find_objdump().map(|_| ())
}

#[derive(Default)]
struct Code {
  instructions: usize,
  with_stack: usize,
}

impl Code {
  fn of(objdump: &OsString, library: &Path) -> io::Result<Self> {
    let mut code = Self::default();
    read_lines(objdump, &["-d", "--no-show-raw-insn"], library, |line| {
      code.add(line)
    })?;
    Ok(code)
  }

  fn add(&mut self, line: &str) {
    // "      1a:       movq    %rdi, -8(%rbp)"
    let Some((address, instruction)) = line.split_once(':') else {
      return;
    };
    let address = address.trim_start();
    if !line.starts_with(' ')
      || instruction.trim().is_empty()
      || !address.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
      return;
    }
    self.instructions += 1;
    let uses_stack = [
      "(%rsp", "(%rbp", // x86-64
      "[sp", "[x29", // arm64
      "[r7", "[r11", "[fp", // armv7
    ]
    .iter()
    .any(|operand| instruction.contains(operand));
    self.with_stack += usize::from(uses_stack);
  }

  fn stack_share(&self) -> f64 {
    self.with_stack as f64 / self.instructions.max(1) as f64
  }
}

fn has_assertions(objdump: &OsString, library: &Path) -> io::Result<bool> {
  let mut found = false;
  read_lines(objdump, &["-t"], library, |line| {
    let symbol = line.split_whitespace().last().unwrap_or_default();
    found |= ASSERTION_HANDLERS.contains(&symbol);
  })?;
  Ok(found)
}

fn read_lines(
  objdump: &OsString,
  args: &[&str],
  library: &Path,
  mut read: impl FnMut(&str),
) -> io::Result<()> {
  let mut child = Command::new(objdump)
    .args(args)
    .arg(library)
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .spawn()?;
  let mut output = BufReader::new(child.stdout.take().expect("stdout is piped"));
  let mut line = Vec::new();
  while output.read_until(b'\n', &mut line)? > 0 {
    read(&String::from_utf8_lossy(&line));
    line.clear();
  }
  // It fails for an archive with a member that is not an object file
  child.wait()?;
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::tests::temporary_directory;

  #[test]
  fn counts_the_instructions_that_use_the_stack() {
    let mut code = Code::default();
    for line in [
      "adler32.c.o:\tfile format elf64-x86-64",
      "Disassembly of section .text.adler32:",
      "0000000000000000 <adler32>:",
      "",
      "       0:      \tpushq\t%rbp",
      "       1:      \tmovq\t%rsp, %rbp",
      "       4:      \tmovq\t%rdi, -0x8(%rbp)",
      "       8:      \tmovq\t0x10(%rsp), %rax",
      "       c:      \tstr\tx0, [sp, #0x8]",
      "      10:      \tldur\tw8, [x29, #-0x14]",
      "      14:      \tldr\tr0, [r7, #0x4]",
      "      18:      \tldr\tx0, [x1]",
    ] {
      code.add(line);
    }
    assert_eq!((code.with_stack, code.instructions), (5, 8));
  }

  /// A static library like the ones of a build system
  fn library(directory: &Path, flags: &[&str]) {
    let source = directory.join("code.c");
    fs::write(
      &source,
      "#include <assert.h>\n\
       int sum(const int *values, int count) {\n\
         int result = 0;\n\
         assert(values);\n\
         for (int i = 0; i < count; i++)\n\
           result += values[i] * i;\n\
         return result;\n\
       }\n",
    )
    .unwrap();
    let object = directory.join("code.o");
    let status = Command::new("cc")
      .args(flags)
      .args(["-U_FORTIFY_SOURCE", "-c", "-o"])
      .args([&object, &source])
      .status()
      .unwrap();
    assert!(status.success());
    let lib = directory.join("lib");
    fs::create_dir_all(&lib).unwrap();
    let _ = fs::remove_file(lib.join("libcode.a"));
    let status = Command::new("ar")
      .arg("rcs")
      .args([&lib.join("libcode.a"), &object])
      .status()
      .unwrap();
    assert!(status.success());
  }

  #[test]
  fn refuses_what_is_not_a_release_build() {
    let root = temporary_directory("release-build");
    assert!(check(&root).is_err(), "no libraries");

    library(&root, &["-O2", "-DNDEBUG"]);
    check(&root).unwrap();

    library(&root, &["-O0", "-DNDEBUG"]);
    let error = check(&root).unwrap_err().to_string();
    assert!(
      error.ends_with("code was built without optimization"),
      "{error}"
    );

    library(&root, &["-O2"]);
    let error = check(&root).unwrap_err().to_string();
    assert!(error.ends_with("code was built without NDEBUG"), "{error}");

    fs::remove_dir_all(root).unwrap();
  }
}
