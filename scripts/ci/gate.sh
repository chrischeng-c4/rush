#!/usr/bin/env bash
# The decision of the required check "gate" (.github/workflows/ci.yml, docs/ci.md).
# Exit 0 lets the pull request merge.
#
# RESULTS is toJSON(needs). EVENT_NAME and REF are those of the run. DRAFT is
# github.event.pull_request.draft.
set -euo pipefail

fail() {
  echo "gate: $1"
  exit 1
}

jq -r 'to_entries[] | "\(.key): \(.value.result)"' <<< "$RESULTS" || fail "no results"

# GitHub counts a skipped check as passed, so the gate of a draft has to run and fail.
if [ "$EVENT_NAME" = pull_request ] && [ "$DRAFT" != false ]; then
  fail "a draft is not tested on macOS. Mark the pull request ready for review."
fi

# A skipped macOS job passes only for content that the plan job found tested.
reuse=false
if [ "$EVENT_NAME" = push ] && [ "$REF" = refs/heads/main ]; then
  reuse=true
fi

# The last two conditions also count a job that is added to needs and not named here.
jq -e --argjson reuse "$reuse" '
  .lint.result == "success"
  and ."test-linux-build".result == "success"
  and (.plan.result == "success" or .plan.result == "skipped")
  and (."test-macos".result == "success"
       or ($reuse
           and ."test-macos".result == "skipped"
           and .plan.result == "success"
           and .plan.outputs.skip == "true"))
  and all(.[]; .result == "success" or .result == "skipped")
  and all(del(.lint, .plan, ."test-macos", ."test-linux-build")[]; .result == "success")
' <<< "$RESULTS" > /dev/null || fail "a stage did not pass"
