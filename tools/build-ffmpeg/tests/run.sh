#!/bin/sh
# Builds wrapper_options.c with a static FFmpeg, and runs it on this machine.
#
# Usage: run.sh <directory with the built FFmpeg> [encoder...]
# CC and CXX have to be the compilers that FFmpeg was built with.
set -eu

prefix=$(cd "$1" && pwd)
shift
tests=$(cd "$(dirname "$0")" && pwd)
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT

export PKG_CONFIG_LIBDIR="$prefix/lib/pkgconfig:$prefix/share/pkgconfig"
cflags=$(pkg-config --cflags libavcodec libavutil)
libs=$(pkg-config --static --libs libavcodec libavutil)

# The commands and the flags are lists of words
# shellcheck disable=SC2086
${CC:-zig cc} -O1 -Wall $cflags -c "$tests/wrapper_options.c" -o "$build/wrapper_options.o"
# Some of the libraries are written in C++
# shellcheck disable=SC2086
${CXX:-zig c++} "$build/wrapper_options.o" $libs -o "$build/wrapper_options"

"$build/wrapper_options" "$@"
