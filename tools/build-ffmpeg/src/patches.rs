//! Applies the changes that this project makes to FFmpeg and x265.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The patches, in the order in which they apply
pub fn list(directory: &Path) -> io::Result<Vec<PathBuf>> {
  let mut patches = fs::read_dir(directory)
    .map_err(|error| {
      io::Error::new(
        error.kind(),
        format!(
          "Cannot read the patches in {}: {error}",
          directory.display()
        ),
      )
    })?
    .map(|entry| entry.map(|entry| entry.path()))
    .collect::<io::Result<Vec<_>>>()?;
  patches.retain(|path| {
    path
      .extension()
      .is_some_and(|extension| extension == "patch")
  });
  patches.sort();

  // An unpatched library would build without an error, and miss features later
  if patches.is_empty() {
    return Err(io::Error::other(format!(
      "There are no patches in {}",
      directory.display()
    )));
  }
  Ok(patches)
}

/// Apply the patches to a git checkout. Returns false if it already has them.
///
/// Nothing is changed unless all patches apply. A checkout with any other
/// change is refused, because it is not clear what would be built from it.
pub fn apply(checkout: &Path, directory: &Path) -> io::Result<bool> {
  let patches = list(directory)?;
  let unpatched = Index::read_head(checkout, "webcodecs-unpatched")?;
  let patched = Index::read_head(checkout, "webcodecs-patched")?;
  for patch in &patches {
    patched.apply(patch)?;
  }

  if patched.matches_files()? {
    return Ok(false);
  }
  if !unpatched.matches_files()? {
    return Err(io::Error::other(format!(
      "Source checkout {} has other changes than the patches; remove it and rerun",
      checkout.display()
    )));
  }

  let mut apply = git(checkout);
  apply.arg("apply").args(&patches);
  run(&mut apply)?;
  Ok(true)
}

/// An index of its own, to know what the patched files look like before any of
/// them is changed
struct Index<'a> {
  checkout: &'a Path,
  file: PathBuf,
}

impl<'a> Index<'a> {
  fn read_head(checkout: &'a Path, name: &str) -> io::Result<Self> {
    let output = run(git(checkout).args(["rev-parse", "--absolute-git-dir"]))?;
    let git_directory = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let index = Self {
      checkout,
      file: PathBuf::from(git_directory).join(name),
    };
    run(index.git().args(["read-tree", "HEAD"]))?;
    Ok(index)
  }

  fn git(&self) -> Command {
    let mut command = git(self.checkout);
    command.env("GIT_INDEX_FILE", &self.file);
    command
  }

  fn apply(&self, patch: &Path) -> io::Result<()> {
    run(self.git().args(["apply", "--cached"]).arg(patch))
      .map(|_| ())
      .map_err(|error| {
        io::Error::other(format!(
          "{} does not apply to {}: {error}",
          patch.display(),
          self.checkout.display()
        ))
      })
  }

  fn matches_files(&self) -> io::Result<bool> {
    // Fails if there is a difference, which is not an error here
    let _ = self
      .git()
      .args(["update-index", "-q", "--refresh"])
      .output()?;
    let output = self.git().args(["diff-files", "--quiet"]).output()?;
    match output.status.code() {
      Some(0) => Ok(true),
      Some(1) => Ok(false),
      _ => Err(failure(&output)),
    }
  }
}

impl Drop for Index<'_> {
  fn drop(&mut self) {
    let _ = fs::remove_file(&self.file);
  }
}

fn git(checkout: &Path) -> Command {
  let mut command = Command::new("git");
  command.arg("-C").arg(checkout);
  command
}

fn run(command: &mut Command) -> io::Result<Output> {
  let output = command.output()?;
  if output.status.success() {
    Ok(output)
  } else {
    Err(failure(&output))
  }
}

fn failure(output: &Output) -> io::Error {
  let message = String::from_utf8_lossy(&output.stderr);
  io::Error::other(format!("{} ({})", message.trim(), output.status))
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::tests::{run_git, temporary_directory};

  const BASE: &str = "one\ntwo\nthree\nfour\nfive\n";

  /// A checkout with one file, and an empty directory for patches
  fn setup(name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = temporary_directory(name);
    let checkout = root.join("checkout");
    let patches = root.join("patches");
    fs::create_dir_all(&checkout).unwrap();
    fs::create_dir_all(&patches).unwrap();
    run_git(&checkout, &["init", "--quiet"]);
    run_git(&checkout, &["config", "user.name", "Test User"]);
    run_git(&checkout, &["config", "user.email", "test@example.com"]);
    run_git(&checkout, &["config", "commit.gpgSign", "false"]);
    run_git(&checkout, &["config", "core.autocrlf", "false"]);
    fs::write(checkout.join("file.c"), BASE).unwrap();
    run_git(&checkout, &["add", "file.c"]);
    run_git(&checkout, &["commit", "--quiet", "-m", "Base"]);
    (root, checkout, patches)
  }

  /// The patch that replaces one line of the file
  fn replace(old: &str, new: &str, line: usize, count: usize) -> String {
    format!(
      "A description\n---\ndiff --git a/file.c b/file.c\n--- a/file.c\n+++ b/file.c\n\
       @@ -{line},{count} +{line},{count} @@\n{}",
      ["one", "two", "three", "four", "five"]
        .iter()
        .skip(line - 1)
        .take(count)
        .map(|text| if *text == old {
          format!("-{old}\n+{new}\n")
        } else {
          format!(" {text}\n")
        })
        .collect::<String>()
    )
  }

  fn read(checkout: &Path) -> String {
    fs::read_to_string(checkout.join("file.c")).unwrap()
  }

  #[test]
  fn applies_the_patches_in_order_and_only_once() {
    let (root, checkout, patches) = setup("patch-order");
    // The second one only applies to the result of the first one
    fs::write(patches.join("0001-a.patch"), replace("two", "2", 1, 5)).unwrap();
    fs::write(
      patches.join("0002-b.patch"),
      replace("two", "zwei", 1, 5).replace("-two", "-2"),
    )
    .unwrap();
    fs::write(patches.join("README"), "not a patch").unwrap();
    fs::write(checkout.join("file.o"), "build output").unwrap();

    assert!(apply(&checkout, &patches).unwrap());
    assert_eq!(read(&checkout), BASE.replace("two", "zwei"));
    assert!(!apply(&checkout, &patches).unwrap());
    assert_eq!(read(&checkout), BASE.replace("two", "zwei"));

    fs::remove_dir_all(root).unwrap();
  }

  #[test]
  fn changes_nothing_if_one_patch_does_not_apply() {
    let (root, checkout, patches) = setup("patch-conflict");
    fs::write(patches.join("0001-good.patch"), replace("two", "2", 1, 5)).unwrap();
    fs::write(patches.join("0002-bad.patch"), replace("two", "zwei", 1, 5)).unwrap();

    let error = apply(&checkout, &patches).unwrap_err().to_string();
    assert!(error.contains("0002-bad.patch does not apply"), "{error}");
    assert_eq!(read(&checkout), BASE);

    fs::remove_dir_all(root).unwrap();
  }

  #[test]
  fn refuses_a_checkout_with_other_changes() {
    let (root, checkout, patches) = setup("patch-dirty");
    fs::write(patches.join("0001-a.patch"), replace("two", "2", 1, 5)).unwrap();

    // Before the patches are applied, and after an older version of them was
    for content in [BASE.replace("five", "5"), BASE.replace("two", "II")] {
      fs::write(checkout.join("file.c"), &content).unwrap();
      let error = apply(&checkout, &patches).unwrap_err().to_string();
      assert!(error.contains("remove it and rerun"), "{error}");
      assert_eq!(read(&checkout), content);
    }

    fs::remove_dir_all(root).unwrap();
  }

  #[test]
  fn refuses_to_build_without_patches() {
    let (root, checkout, patches) = setup("patch-missing");
    assert!(apply(&checkout, &patches).is_err());
    assert!(apply(&checkout, &root.join("nowhere")).is_err());
    fs::remove_dir_all(root).unwrap();
  }

  #[test]
  fn every_patch_says_what_it_does_and_why() {
    let ffmpeg = list(&crate::patches_directory("ffmpeg")).unwrap();
    let x265 = list(&crate::patches_directory("x265")).unwrap();
    for patch in ffmpeg.iter().chain(&x265) {
      let content = fs::read_to_string(patch).unwrap();
      let name = patch.display();
      assert!(!content.contains('\r'), "{name} has CRLF line endings");
      let (header, _) = content.split_once("\n---\n").unwrap();
      let (subject, description) = header.split_once("\n\n").unwrap();
      let title = subject.split_once("\nSubject: ").unwrap().1;
      assert!(title.contains(": "), "{name}: {title}");
      assert!(subject.starts_with("Date: "), "{name}: {subject}");
      assert!(!description.trim().is_empty(), "{name} has no description");
    }
  }
}
