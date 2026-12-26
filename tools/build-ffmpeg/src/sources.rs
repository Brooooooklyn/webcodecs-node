//! The sources of upstream. `sources.json` pins them, also for the Windows jobs and the source archive
//! of a release.

use std::sync::LazyLock;

use serde_json::Value;

static SOURCES: LazyLock<Value> = LazyLock::new(|| {
  serde_json::from_str(include_str!("../sources.json")).expect("sources.json is not JSON")
});

fn string(value: &'static Value, key: &str) -> &'static str {
  value[key]
    .as_str()
    .unwrap_or_else(|| panic!("sources.json has no {key} in {value}"))
}

/// A git repository of upstream.
pub struct GitSource {
  pub repository: &'static str,
  /// Tag or branch. x264 has no tags.
  pub reference: Option<&'static str>,
  pub commit: &'static str,
}

impl GitSource {
  /// `directory` is the name of the checkout.
  pub fn of(directory: &str) -> Self {
    let source = SOURCES["git"]
      .as_array()
      .and_then(|sources| {
        sources
          .iter()
          .find(|source| source["directory"] == directory)
      })
      .unwrap_or_else(|| panic!("sources.json has no {directory}"));
    Self {
      repository: string(source, "repository"),
      reference: source["ref"].as_str(),
      commit: string(source, "commit"),
    }
  }

  /// `1.2.3` of `v1.2.3`, `Release_1.2.3` or the like.
  pub fn version(&self) -> &'static str {
    self
      .reference
      .unwrap_or(self.commit)
      .trim_start_matches(|c: char| !c.is_ascii_digit())
  }
}

/// URL and SHA-256 digest of the LAME archive.
pub fn lame() -> (&'static str, &'static str) {
  let lame = &SOURCES["lame"];
  (string(lame, "url"), string(lame, "sha256"))
}

#[cfg(test)]
mod tests {
  use std::fs;
  use std::path::Path;

  use super::*;

  #[test]
  fn reads_versions() {
    assert_eq!(GitSource::of("FFmpeg").version(), "9.0.2");
    assert_eq!(GitSource::of("x265_git").version(), "4.1");
    assert_eq!(GitSource::of("lcms2").version(), "2.16");
    assert_eq!(GitSource::of("highway").version(), "1.3.0");
    assert_eq!(GitSource::of("x264").reference, None);
  }

  /// The Windows jobs name what they get themselves, and the source archive takes it from here.
  #[test]
  fn workflow_uses_the_same_sources() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let workflow = fs::read_to_string(root.join(".github/workflows/ffmpeg-build.yml")).unwrap();
    let count = |text: &str| workflow.matches(text).count();

    // Both Windows jobs, and that for x64 only
    for (directory, jobs) in [
      ("FFmpeg", 2),
      ("x265_git", 2),
      ("nv-codec-headers", 1),
      ("AMF", 1),
    ] {
      let source = GitSource::of(directory);
      let clone = format!(
        "tools/build-ffmpeg/checkout.sh {} {} {}",
        source.repository,
        source.reference.unwrap(),
        source.commit
      );
      assert_eq!(count(&clone), jobs, "{clone}");
    }
    assert_eq!(count("git clone"), 0, "checkout.sh checks the commit");

    let windows = &SOURCES["windows"];
    let vcpkg = string(&windows["vcpkg"], "commit");
    assert_eq!(count(&format!("vcpkgGitCommitId: '{vcpkg}'")), 2);
    for file in ["gasPreprocessor", "rav1ePrebuilt"] {
      assert_eq!(count(string(&windows[file], "url")), 1, "{file}");
      assert_eq!(count(string(&windows[file], "sha256")), 1, "{file}");
    }
  }
}
