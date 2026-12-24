#!/bin/sh
# Nothing is released unless the whole suite passed on that very commit (ADR 20261220-91, amendment "the test gate").
# Waits for the `rust` workflow's run of a commit on master, and exits 0 only when it succeeded. Failed, cancelled,
# missing and still running when the time is up all mean no.
#
#   scripts/require-suite.sh <sha> [minutes to wait, default 40]
#
# Needs `gh`, signed in or with GH_TOKEN set (in CI: permission actions: read). Only a run on master counts, from the push
# or started by hand: a pull request's run has the same head commit but tests its merge with master. The newest run
# decides. If GitHub started none for the push, start it by hand while the commit is still master's newest:
#
#   gh workflow run rust.yml --ref master
set -eu
sha="$(git rev-parse --verify "$1^{commit}")"
minutes="${2:-40}"
repo="${GITHUB_REPOSITORY:-toini/traktor-google-drive}"
deadline=$(($(date +%s) + minutes * 60))
last=""

while :; do
    # A failed request counts as not known yet: ask again until the time is up.
    run="$(gh api "repos/$repo/actions/workflows/rust.yml/runs?head_sha=$sha&branch=master&per_page=100" \
        --jq '[.workflow_runs[] | select((.event == "push" or .event == "workflow_dispatch") and .head_branch == "master")]
            | max_by(.run_number) // empty | "\(.status) \(.conclusion // "none") \(.html_url)"')" || run="unknown"
    case "$run" in
        "completed success "*) echo "The suite passed on $sha: ${run##* }"; exit 0 ;;
        "completed "*) echo "Not released: the suite did not pass on $sha: $run" >&2; exit 1 ;;
    esac
    state="${run:-no run of the suite on master for $sha yet}"
    [ "$state" = "$last" ] || echo "Waiting: $state"
    last="$state"
    if [ "$(date +%s)" -ge "$deadline" ]; then
        echo "Not released: no result for $sha within $minutes minutes ($state)" >&2
        exit 1
    fi
    sleep 20
done
