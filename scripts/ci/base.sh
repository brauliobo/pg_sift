#!/usr/bin/env bash
# Compute the git base ref for a CI scope check.
# Usage: scripts/ci/base.sh WORKFLOW [FALLBACK_WORKFLOW...]
#
# Environment:
#   GITHUB_EVENT_NAME  pull_request, push, workflow_dispatch, ...
#   GITHUB_REF_NAME    branch name to query with gh
#   SCOPE              dispatch scope (full, push, diff); defaults to full
#   BASE_JOBS          regex of job names: a finished run counts when all of these jobs passed, whatever the others did
#   BEFORE             with BASE_JOBS, the commit to fall back to when no such run is found: the head before the push
#
# Outputs the base commit SHA, or "all" if no green ancestor run is found.
set -euo pipefail

if [ "$#" -lt 1 ]; then
	echo "usage: $0 WORKFLOW [FALLBACK_WORKFLOW...]" >&2
	exit 2
fi

# passed_runs WORKFLOW: the commits of its last green runs, or of the runs whose BASE_JOBS all passed, newest first
passed_runs() {
	local id sha
	if [[ -z ${BASE_JOBS:-} ]]; then
		gh run list --workflow "$1" --branch "${GITHUB_REF_NAME:-}" --status success --limit 20 --json headSha --jq '.[].headSha'
		return
	fi
	gh run list --workflow "$1" --branch "${GITHUB_REF_NAME:-}" --status completed --limit 20 --json databaseId,headSha --jq '.[] | "\(.databaseId) \(.headSha)"' |
		while read -r id sha; do
			gh run view "$id" --json jobs </dev/null | jq -e --arg re "$BASE_JOBS" '[.jobs[] | select(.name | test($re))] | length > 0 and all(.conclusion == "success")' >/dev/null && echo "$sha"
		done || true
}

base=all
case "${GITHUB_EVENT_NAME:-}:${SCOPE:-full}" in
	pull_request:*)
		base=$(git rev-parse HEAD^1)
		;;
	push:*|workflow_dispatch:diff)
		for wf in "$@"; do
			for sha in $(passed_runs "$wf"); do
				if git merge-base --is-ancestor "$sha" HEAD 2>/dev/null; then
					base=$sha
					break 2
				fi
			done
		done
		if [[ $base == all && -n ${BASE_JOBS:-} && -n ${BEFORE:-} ]] && git merge-base --is-ancestor "$BEFORE" HEAD 2>/dev/null; then base=$BEFORE; fi
		;;
esac

printf '%s\n' "$base"
