#!/usr/bin/env bash
# The `scope` job of .github/workflows/ci-fast.yml: whether the push needs the PostgreSQL jobs, their regression tests, and in the summary of the run the commits it answers for.
#
#   BEFORE            the head before the push: a push whose own changes reach no PostgreSQL job runs none. Such a run is no base (scripts/ci/base.sh), so the next one covers what it left out
#   AFFECTED_SECONDS  the budget of the regression tests (scripts/ci.sh affected --regress)
# Writes postgresql= and tests= to GITHUB_OUTPUT and the text to GITHUB_STEP_SUMMARY.
set -euo pipefail
cd "$(dirname "$0")/../.."

needs_postgresql() {
	git merge-base --is-ancestor "${BEFORE:-none}" HEAD 2>/dev/null || return 0
	[[ -z $(git diff --name-only "$BEFORE" HEAD -- .github/workflows/ci-fast.yml) ]] || return 0
	[[ $(scripts/ci.sh affected --github "$BEFORE") == *$'\npg=true'* ]]
}

if ! needs_postgresql; then
	echo postgresql=false >>"$GITHUB_OUTPUT"
	echo "The changes of this push reach no PostgreSQL test: checks only. The next run with tests covers its commits." | tee -a "$GITHUB_STEP_SUMMARY"
	exit 0
fi
base=$(scripts/ci/base.sh ci-fast.yml)
left=$(mktemp) pushed=
trap 'rm -f "$left"' EXIT
! git merge-base --is-ancestor "${BEFORE:-none}" HEAD 2>/dev/null || pushed=$BEFORE
tests=$(PUSHED=$pushed REGRESS_LEFT=$left scripts/ci.sh affected --regress "$AFFECTED_SECONDS" "$base" | paste -sd' ' -)
printf '%s\n' postgresql=true "tests=$tests" >>"$GITHUB_OUTPUT"
if [[ $base == all ]]; then echo "No finished run before this commit has passed its PostgreSQL tests: every regression test is a candidate."
else
	echo "Covers the $(git rev-list --count "$base..HEAD") commits since ${base:0:10}, the last whose PostgreSQL tests passed:"
	echo
	git log --format='- %h %s' "$base..HEAD"
fi | tee -a "$GITHUB_STEP_SUMMARY"
printf '\n%s affected regression tests besides the smoke: the ones this push changed, then the cheapest within %s seconds. %s more are left to the full run (ci.yml).\n' "$(wc -w <<<"$tests")" "$AFFECTED_SECONDS" "$(wc -l <"$left")" | tee -a "$GITHUB_STEP_SUMMARY"
