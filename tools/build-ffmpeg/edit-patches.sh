#!/bin/sh
# Turns the patches into commits, and the commits back into patches.
#
# Usage: edit-patches.sh import <ffmpeg|x265> <checkout>
#        edit-patches.sh export <ffmpeg|x265> <checkout> <revision>
#
# The revision is the one without patches, as in src/main.rs.
set -eu

command=$1
patches=$(cd "$(dirname "$0")/patches/$2" && pwd)
checkout=$3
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
  revision=$4
  git rev-parse --quiet --verify "$revision^{commit}" >/dev/null
  rm -f "${patches:?}"/*.patch
  git format-patch -q -o "$patches" --no-numbered --no-signature --zero-commit --no-renames \
    --abbrev=7 --filename-max-length=100 "$revision"
  for patch in "$patches"/*.patch; do
    # Only the header can match before the first empty line
    sed -i.orig -e '1,/^$/{' -e '/^From /d' -e '/^From: /d' -e 's/^Subject: \[PATCH\] /Subject: /' -e '}' "$patch"
    rm "$patch.orig"
  done
  ;;
*)
  sed -n '4,7s/^# //p' "$0" >&2
  exit 2
  ;;
esac
