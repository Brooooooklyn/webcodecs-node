#!/bin/bash
# AddressSanitizer on Linux x64: finds reads and writes of freed memory and outside of blocks, and
# blocks that are freed twice.
#
#   tools/asan.sh unit [...]   the Rust unit tests, which also must not leak
#   tools/asan.sh build        the addon. Replaces webcodecs.linux-x64-gnu.node
#   tools/asan.sh test [...]   ava with that addon
#
# Our Rust and C code is instrumented. FFmpeg is not, but it allocates with the functions that ASan
# watches, and what is freed gets filled, so that nobody finds valid data there.
# Needs a nightly Rust and clang with its runtime: libclang-rt-18-dev for clang 18.
set -euo pipefail
cd "$(dirname "$0")/.."

target=x86_64-unknown-linux-gnu
logs=target/asan/reports
export ASAN_OPTIONS="halt_on_error=1:exitcode=99:detect_stack_use_after_return=1"
ASAN_OPTIONS+=":max_free_fill_size=268435456:free_fill_byte=205"
ASAN_SYMBOLIZER_PATH=$(clang -print-prog-name=llvm-symbolizer)
export ASAN_SYMBOLIZER_PATH

build() {
  local flags="-fsanitize=address -fno-omit-frame-pointer -g1"
  CC=clang CXX=clang++ CFLAGS=$flags CXXFLAGS=$flags \
    RUSTFLAGS="-Zsanitizer=address -Cforce-frame-pointers=yes" \
    CARGO_TARGET_DIR=target/asan \
    CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
    CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_DEBUG=1 \
    CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true \
    cargo +nightly "$@"
}

command=${1:-}
shift || true
case "$command" in
  unit)
    build test --release --target $target --lib -- "$@"
    ;;
  build)
    build build --release --target $target --lib
    cp target/asan/$target/release/libwebcodecs_node.so webcodecs.linux-x64-gnu.node
    ;;
  test)
    # Many tests run programs of their own, whose reports nobody would see. ava and Node.js do not
    # free everything at the end, so only leaks.spec.ts looks for leaks, in programs of ours.
    rm -rf $logs
    mkdir -p $logs
    ASAN_OPTIONS+=":detect_leaks=0:log_path=$PWD/$logs/asan:log_exe_name=1"
    status=0
    LD_PRELOAD=$(clang -print-file-name=libclang_rt.asan-x86_64.so) \
      node node_modules/ava/entrypoints/cli.js "$@" || status=$?
    if [ -n "$(ls -A $logs)" ]; then
      cat $logs/*
      echo "AddressSanitizer found $(ls $logs | wc -l) errors, see above"
      exit 1
    fi
    exit $status
    ;;
  *)
    grep '^#  ' "$0"
    exit 2
    ;;
esac
