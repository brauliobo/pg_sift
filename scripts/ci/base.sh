#!/usr/bin/env bash
# Compute the git base ref for a CI scope check.
# Usage: scripts/ci/base.sh WORKFLOW [FALLBACK_WORKFLOW...]
#
# Environment:
#   GITHUB_EVENT_NAME  pull_request, push, workflow_dispatch, ...
#   GITHUB_REF_NAME    branch name to query with gh
#   SCOPE              dispatch scope (full, push, diff); defaults to full
#
# Outputs the base commit SHA, or "all" if no green ancestor run is found.
set -euo pipefail

if [ "$#" -lt 1 ]; then
	echo "usage: $0 WORKFLOW [FALLBACK_WORKFLOW...]" >&2
	exit 2
fi

base=all
case "${GITHUB_EVENT_NAME:-}:${SCOPE:-full}" in
	pull_request:*)
		base=$(git rev-parse HEAD^1)
		;;
	push:*|workflow_dispatch:diff)
		for wf in "$@"; do
			for sha in $(gh run list --workflow "$wf" --branch "${GITHUB_REF_NAME:-}" --status success --limit 20 --json headSha --jq '.[].headSha'); do
				if git merge-base --is-ancestor "$sha" HEAD 2>/dev/null; then
					base=$sha
					break 2
				fi
			done
		done
		;;
esac

printf '%s\n' "$base"
