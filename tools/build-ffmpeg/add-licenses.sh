#!/bin/sh
# Put the licenses and notices of the libraries into the directory that becomes an archive.
# Usage: add-licenses.sh <directory>
set -eu
output=$(cd "$1" && pwd)
cd "$(dirname "$0")/../.."
cp -R LICENSE LICENSES.md THIRD_PARTY_NOTICES.md SOURCE_DISTRIBUTION.md licenses "$output"
