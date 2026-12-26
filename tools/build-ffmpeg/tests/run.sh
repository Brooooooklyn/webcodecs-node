#!/bin/sh
# Builds the tests with a static FFmpeg, and runs them on this machine.
#
# Usage: run.sh <directory with the built FFmpeg> [encoder...]
#
# With encoders, only the tests of their options run. CC and CXX have to be the
# compilers that FFmpeg was built with.
set -eu

prefix=$(cd "$1" && pwd)
shift
tests=$(cd "$(dirname "$0")" && pwd)
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT

export PKG_CONFIG_LIBDIR="$prefix/lib/pkgconfig:$prefix/share/pkgconfig"
cflags=$(pkg-config --cflags libavformat libavcodec libavutil)
libs=$(pkg-config --static --libs libavformat libavcodec libavutil)

run() {
  name=$1
  shift
  # The commands and the flags are lists of words
  # shellcheck disable=SC2086
  ${CC:-zig cc} -O1 -Wall $cflags -c "$tests/$name.c" -o "$build/$name.o"
  # Some of the libraries are written in C++
  # shellcheck disable=SC2086
  ${CXX:-zig c++} "$build/$name.o" $libs -o "$build/$name"
  "$build/$name" "$@"
}

if [ $# = 0 ]; then
  run robustness
fi
run wrapper_options "$@"
