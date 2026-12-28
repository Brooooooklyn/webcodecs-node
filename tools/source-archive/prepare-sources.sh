#!/bin/sh
# Makes a git repository of each directory in source/, which is what tools/build-ffmpeg builds from.
#
# The archive has the files of each upstream commit and the commit itself. The repository gets the
# same commit again, and so the same ID, but only if no file differs from upstream.
#
# It needs a system with file modes and symbolic links, such as Linux, macOS or WSL.
set -eu
cd "$(dirname "$0")"

while read -r directory commit ref; do
  info="$PWD/commits/$directory"
  cd "source/$directory"
  # HEAD is there only after the check, so a repository that was interrupted is made again
  if [ -d .git ] && git --git-dir=.git rev-parse --verify --quiet HEAD > /dev/null; then
    echo "source/$directory has a repository already. Delete its .git to check the files again"
  else
    rm -rf .git
    git init --quiet --object-format=sha1
    # Files as they are, whatever .gitattributes and the settings of the user say
    git config core.autocrlf false
    echo '* -text -filter -ident -working-tree-encoding' > .git/info/attributes
    git add --all --force .
    # Submodules are not used and not in the archive, but they are a part of the commit
    git update-index --add --index-info < "$info/submodules"
    made=$(git hash-object -t commit -w "$info/commit")
    tree=$(git write-tree)
    if [ "$made" != "$commit" ] || [ "$tree" != "$(sed -n '1s/^tree //p' "$info/commit")" ]; then
      echo "source/$directory is not commit $commit" >&2
      exit 1
    fi
    echo "$commit" > .git/shallow
    if [ "$ref" != - ]; then git update-ref "refs/tags/$ref" "$commit"; fi
    git update-ref --no-deref HEAD "$commit"
    echo "source/$directory is $commit"
  fi
  cd ../..
done < commits/list
