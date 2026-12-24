#!/usr/bin/env bash
# Can a push to main skip the macOS tests? (.github/workflows/ci.yml, docs/ci.md)
#
# It can only when the tree on main is the tree that the macOS job of the merged
# pull request checked out, and that job passed. Writes skip=true or skip=false
# to GITHUB_OUTPUT. Every doubt, also a failed request, gives skip=false.
#
# EVENT_NAME, REF, SHA, BEFORE (the head of main before the push) and REPO come
# from the workflow. gh reads GH_TOKEN.
set -uo pipefail

answer() {
  echo "$2"
  echo "skip=$1" >> "$GITHUB_OUTPUT"
  exit 0
}

run() {
  answer false "run the macOS tests: $1"
}

is_id() {
  [[ $1 =~ ^[0-9a-f]{40}$ && $1 != 0000000000000000000000000000000000000000 ]]
}

[ "$EVENT_NAME" = push ] && [ "$REF" = refs/heads/main ] || run "not a push to main"
is_id "$SHA" && is_id "$BEFORE" || run "no commit ids"

# The merged pull request of this commit, from a branch of this repository. A
# fork can change the workflow of its own run, and so what that run recorded.
pulls=$(gh api "repos/$REPO/commits/$SHA/pulls") || run "cannot list the pull requests"
pull=$(jq -er --arg sha "$SHA" --arg repo "$REPO" '
  [.[] | select(.merge_commit_sha == $sha
                and .merged_at != null
                and .base.ref == "main"
                and .base.repo.full_name == $repo
                and .head.repo.full_name == $repo)]
  | select(length == 1) | .[0] | "\(.number) \(.head.sha)"
' <<< "$pulls") || run "no merged pull request of this repository for $SHA"
read -r number head <<< "$pull"
is_id "$head" || run "no head commit"

# A new cache key has to be filled by a run on main.
compare=$(gh api "repos/$REPO/compare/$BEFORE...$SHA") || run "cannot compare with $BEFORE"
jq -e '
  .files
  | type == "array" and length < 300
    and all(.[];
      (.filename | type == "string")
      and ([.filename, .previous_filename]
           | all(. != "Cargo.lock" and . != "Cargo.toml"
                 and . != "rust-toolchain.toml" and . != ".github/workflows/ci.yml")))
' <<< "$compare" > /dev/null || run "a file of a cache key changed, or the file list is not complete"

# The newest "test: macOS" of that head, of GitHub Actions (app 15368).
checks=$(gh api "repos/$REPO/commits/$head/check-runs?check_name=test%3A%20macOS&filter=all&per_page=100") ||
  run "cannot list the check runs of $head"
check=$(jq -er '
  select((.total_count | type) == "number" and .total_count <= 100)
  | [.check_runs[] | select(.app.id == 15368 and .name == "test: macOS")]
  | select(length > 0)
  | max_by(.id)
  | select(.status == "completed" and .conclusion == "success")
  | .id | select(type == "number")
' <<< "$checks") || run "the last macOS tests of #$number did not pass"

# The tree that this job checked out: for a pull request, the head merged into the
# base of that time.
annotations=$(gh api "repos/$REPO/check-runs/$check/annotations?per_page=100") ||
  run "cannot read the annotations of check run $check"
tested=$(jq -er '
  [.[] | select(.title == "tested-tree") | .message] | unique
  | select(length == 1) | .[0]
' <<< "$annotations") || run "check run $check does not record one tested tree"

commit=$(gh api "repos/$REPO/git/commits/$SHA") || run "cannot read the commit $SHA"
tree=$(jq -er '.tree.sha | strings' <<< "$commit") || run "no tree for $SHA"
is_id "$tree" && [ "$tested" = "$tree" ] || run "#$number was tested with another tree"

answer true "skip the macOS tests: #$number passed them with the tree $tree (check run $check)"
