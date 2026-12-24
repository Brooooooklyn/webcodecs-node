#!/bin/bash
# Miri on pixel-simd: finds undefined behaviour, such as reads outside of a slice by a SIMD load. It
# is slow, so the tests run in processes of their own, as many as there are CPUs.
# Needs a nightly Rust with the components miri and rust-src. Miri runs the x86 code on every machine.
set -euo pipefail
cd "$(dirname "$0")/.."

export CARGO_TARGET_DIR=target/miri MIRIFLAGS="-Zmiri-strict-provenance"
export CARGO_BUILD_TARGET=x86_64-unknown-linux-gnu
# Miri only has the instructions that the compiler may use
export RUSTFLAGS="-Ctarget-feature=+ssse3,+avx2"
miri=(cargo +nightly miri test --quiet -p pixel-simd --lib --)
# "tests::name: test"
tests=$("${miri[@]}" --list --format terse | sed -n 's/: test$//p')
ignored=$("${miri[@]}" --list --format terse --ignored | sed -n 's/: test$//p')
if [ -z "$tests" ]; then
  echo "Found no tests" >&2
  exit 1
fi
run_one() {
  local start=$SECONDS output
  if output=$(cargo +nightly miri test --quiet -p pixel-simd --lib -- --exact "$1" 2>&1); then
    echo "ok: $1 ($((SECONDS - start)) s)"
  else
    echo "FAILED: $1 ($((SECONDS - start)) s)"
    echo "$output"
    return 1
  fi
}
export -f run_one
comm -23 <(sort <<< "$tests") <(sort <<< "$ignored") |
  xargs -P "$(getconf _NPROCESSORS_ONLN)" -I{} bash -c 'run_one {}'
