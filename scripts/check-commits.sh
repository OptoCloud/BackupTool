#!/usr/bin/env bash
# Fails if a commit in BASE..HEAD has no Conventional Commit prefix
# (feat:, fix(scope):, chore!:, ...). Merge commits are allowed.
# Used by CI; also handy before pushing: scripts/check-commits.sh origin/develop HEAD
set -euo pipefail

base="${1:-}"
head="${2:-HEAD}"
# A new branch or a force-push has no usable base: nothing to compare against.
if [[ -z "$base" || "$base" =~ ^0+$ ]] || ! git cat-file -e "$base^{commit}" 2>/dev/null; then
  echo "no base commit to compare against; skipping"
  exit 0
fi

types='feat|fix|perf|refactor|docs|test|build|ci|chore|style|revert'
pattern="^(${types})(\([a-z0-9._/-]+\))?!?: [^ ].*"

bad=0
while IFS= read -r line; do
  sha="${line%% *}"
  subject="${line#* }"
  if [[ ! "$subject" =~ $pattern ]]; then
    echo "::error::${sha:0:7} \"$subject\" needs a prefix such as feat:, fix:, perf:, docs:, refactor:, test:, ci:, build: or chore: (see RELEASING.md)"
    bad=1
  fi
done < <(git log --no-merges --format='%H %s' "$base..$head")

if (( bad )); then
  exit 1
fi
echo "all commit messages have a Conventional Commit prefix"
