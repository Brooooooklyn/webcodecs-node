#!/bin/sh
# Clone a tag or branch, and fail if it is not the expected commit any more.
# Usage: checkout.sh <repository> <tag or branch> <commit> <directory> [options of git clone]
set -eu
repository=$1 reference=$2 commit=$3 directory=$4
shift 4

git clone -c core.autocrlf=false --depth=1 --branch "$reference" "$@" "$repository" "$directory"
actual=$(git -C "$directory" rev-parse HEAD)
if [ "$actual" != "$commit" ]; then
  echo "::error::$reference of $repository is $actual instead of $commit"
  exit 1
fi
