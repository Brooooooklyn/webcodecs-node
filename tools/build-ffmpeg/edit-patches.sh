#!/bin/sh
# Turns the patches into commits, and the commits back into patches.
#
# Usage: edit-patches.sh import|export <FFmpeg checkout>
set -eu

command=$1
checkout=$2
patches=$(cd "$(dirname "$0")/patches" && pwd)
cd "$checkout"

case $command in
import)
  for patch in "$patches"/*.patch; do
    # git am asks for a sender, which the files do not have
    { printf 'From nobody Mon Sep 17 00:00:00 2001\nFrom: webcodecs-node <webcodecs-node@localhost>\n'; cat "$patch"; } |
      git am
  done
  ;;
export)
  version=$(git describe --tags --abbrev=0 --match 'n*')
  rm -f "${patches:?}"/*.patch
  git format-patch -q -o "$patches" --no-numbered --no-signature --zero-commit --no-renames \
    --abbrev=7 --filename-max-length=100 "$version"
  for patch in "$patches"/*.patch; do
    # Only the header can match before the first empty line
    sed -i.orig -e '1,/^$/{' -e '/^From /d' -e '/^From: /d' -e 's/^Subject: \[PATCH\] /Subject: /' -e '}' "$patch"
    rm "$patch.orig"
  done
  ;;
*)
  echo "Usage: $0 import|export <FFmpeg checkout>" >&2
  exit 2
  ;;
esac
