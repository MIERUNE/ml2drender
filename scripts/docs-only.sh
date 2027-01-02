#!/bin/sh
# Print whether the checked-out merge commit of a pull request or the merge queue changes nothing but Markdown files:
# docs-only=true or docs-only=false. Pass the base commit for the merge queue, whose group can have several commits.
# Without it, this compares with the first parent, which for a pull request is its base branch.
set -eu
base=${1:-HEAD^1}
if ! git rev-parse --quiet --verify "$base^{commit}" >/dev/null; then
  git fetch --quiet --depth=1 origin "$base"
fi
# Without renames, so that a file renamed to Markdown counts under its old name too.
files=$(git diff --no-renames --name-only "$base" HEAD)
if [ -n "$files" ] && ! printf '%s\n' "$files" | grep -qv '\.md$'; then
  echo docs-only=true
else
  echo docs-only=false
fi
