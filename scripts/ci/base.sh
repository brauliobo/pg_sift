#!/usr/bin/env bash
# Compute the git base ref for a CI scope check.
# Usage: scripts/ci/base.sh WORKFLOW [FALLBACK_WORKFLOW...]
#        scripts/ci/base.sh --selftest
#
# Environment:
#   GITHUB_EVENT_NAME  pull_request, push, workflow_dispatch, ...
#   GITHUB_REF_NAME    branch name to query with gh
#   SCOPE              dispatch scope (full, push, diff); defaults to full
#   BASE_JOBS          regex of job names: a finished run counts when all of these jobs passed, whatever the others did
#
# Outputs the base commit SHA, or "all" if no green ancestor run is found. A base has finished: a run that relies on another one relies on tests that passed, never on a run still going, so of two
# runs at the same time none skips a change for the other. HEAD itself is no base: a second run of a commit tests it again.
set -euo pipefail

if [ "$#" -lt 1 ]; then
	echo "usage: $0 WORKFLOW [FALLBACK_WORKFLOW...] | --selftest" >&2
	exit 2
fi

# passed_runs WORKFLOW: the commits of its last green runs, or of the runs whose BASE_JOBS all passed, newest first
passed_runs() {
	local id sha
	if [[ -z ${BASE_JOBS:-} ]]; then
		gh run list --workflow "$1" --branch "${GITHUB_REF_NAME:-}" --status success --limit 20 --json headSha --jq '.[].headSha'
		return
	fi
	while read -r id sha; do
		! gh run view "$id" --json jobs </dev/null | jq -e --arg re "$BASE_JOBS" '[.jobs[] | select(.name | test($re))] | length > 0 and all(.conclusion == "success")' >/dev/null || echo "$sha"
	done < <(gh run list --workflow "$1" --branch "${GITHUB_REF_NAME:-}" --status completed --limit 50 --json databaseId,headSha --jq '.[] | "\(.databaseId) \(.headSha)"')
}

find_base() {
	local wf sha
	case "${GITHUB_EVENT_NAME:-}:${SCOPE:-full}" in
		pull_request:*) git rev-parse HEAD^1; return ;;
		push:*|workflow_dispatch:diff)
			for wf in "$@"; do
				while read -r sha; do
					[[ -n ${BASE_JOBS:-} && $sha == "$(git rev-parse HEAD)" ]] && continue
					git merge-base --is-ancestor "$sha" HEAD 2>/dev/null && { echo "$sha"; return; }
				done < <(passed_runs "$wf")
			done ;;
	esac
	echo all
}

# selftest: made-up histories; runs.json holds the runs, newest first, as gh lists them, and the stub gh answers from it
selftest() {
	local dir self c got bad=0 name head want runs
	local -A id=()
	self=$(cd "$(dirname "$0")" && pwd)/$(basename "$0") dir=$(mktemp -d)
	# shellcheck disable=SC2064  # the directory of now
	trap "rm -rf '$dir'" EXIT
	git init -q "$dir/repo"
	cd "$dir/repo"
	commit() { git -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m "$1"; id[$1]=$(git rev-parse HEAD); }
	for c in a b c d; do commit $c; done
	git checkout -q -b side "${id[b]}"
	commit x
	mkdir "$dir/bin"
	cat >"$dir/bin/gh" <<-'EOF'
		#!/usr/bin/env bash
		if [[ $2 == list ]]; then jq -r '.[] | select(.status == "completed") | "\(.id) \(.sha)"' "$RUNS"
		else jq --argjson id "$3" '.[] | select(.id == $id) | {jobs}' "$RUNS"; fi
	EOF
	chmod +x "$dir/bin/gh"
	# NAME HEAD WANTED-BASE RUN...: a run is COMMIT:LINT:SMOKE:AFFECTED, a job being ok, red, cut (cancelled), off (skipped) or go (running)
	while read -r name head want runs; do
		git checkout -q "${id[$head]}"
		# shellcheck disable=SC2086  # the words of runs are runs
		printf '%s\n' $runs | jq -R 'split(":") as [$c, $lint, $smoke, $affected] | {ok: "success", red: "failure", cut: "cancelled", off: "skipped", go: ""} as $say
			| {c: $c, status: (if [$lint, $smoke, $affected] | any(. == "go") then "in_progress" else "completed" end),
				jobs: [{name: "checks", conclusion: $say[$lint]}, {name: "PostgreSQL 18 smoke", conclusion: $say[$smoke]}, {name: "PostgreSQL 18 affected", conclusion: $say[$affected]}]}' |
			jq -s --argjson ids "$(for c in "${!id[@]}"; do jq -n --arg c "$c" --arg s "${id[$c]}" '{($c): $s}'; done | jq -s add)" 'to_entries | map(.value + {id: (.key + 1), sha: $ids[.value.c]})' >"$dir/runs.json"
		got=$(PATH=$dir/bin:$PATH RUNS=$dir/runs.json GITHUB_EVENT_NAME=push BASE_JOBS='^PostgreSQL 18' bash "$self" w)
		[[ $want == all ]] || want=${id[$want]}
		[[ $got == "$want" ]] || { echo "FAIL: base: $name: got $got, want $want"; bad=1; }
	done <<-'EOF'
		the-parent-passed d c c:ok:ok:ok b:ok:ok:ok
		a-red-lint-does-not-widen d c c:red:ok:ok b:ok:ok:ok
		red-tests-are-tested-again d b c:ok:red:ok b:ok:ok:ok
		one-of-the-two-suites-is-not-enough d b c:ok:ok:red b:ok:ok:ok
		a-run-still-going-is-no-base d b c:ok:go:go b:ok:ok:ok
		two-at-once-both-start-from-the-last-finished c a d:ok:go:go c:ok:go:go b:ok:go:go a:ok:ok:ok
		the-later-of-the-two-does-too d a d:ok:go:go c:ok:go:go b:ok:go:go a:ok:ok:ok
		a-later-push-that-passed-first-is-no-base c a d:ok:ok:ok c:ok:go:go a:ok:ok:ok
		a-cancelled-run-is-no-base d a c:cut:cut:cut b:ok:ok:cut a:ok:ok:ok
		a-run-without-tests-is-no-base d b c:ok:off:off b:ok:ok:ok
		nothing-passed-yet d all c:ok:red:ok b:ok:ok:red
		another-branch-is-no-base d b x:ok:ok:ok b:ok:ok:ok
		a-second-run-tests-its-own-commit d c d:ok:ok:ok c:ok:ok:ok
	EOF
	(( ! bad )) && echo "base selftest: ok"
	return $bad
}

if [[ $1 == --selftest ]]; then selftest; else find_base "$@"; fi
