#!/bin/bash
# Miri on pixel-simd: finds undefined behaviour, such as reads outside of a slice by a SIMD load. It
# is slow, so the tests run in processes of their own, as many as there are CPUs.
# Needs a nightly Rust with the components miri and rust-src.
set -euo pipefail
cd "$(dirname "$0")/.."

export CARGO_TARGET_DIR=target/miri MIRIFLAGS="-Zmiri-strict-provenance"
if [ "$(uname -m)" = x86_64 ]; then
  # Miri only has the instructions that the compiler may use
  export RUSTFLAGS="-Ctarget-feature=+ssse3,+avx2"
fi
miri=(cargo +nightly miri test --quiet -p pixel-simd --lib --)
# "tests::name: test"
tests=$("${miri[@]}" --list --format terse | sed -n 's/: test$//p')
ignored=$("${miri[@]}" --list --format terse --ignored | sed -n 's/: test$//p')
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
  xargs -P "$(nproc)" -I{} bash -c 'run_one {}'
