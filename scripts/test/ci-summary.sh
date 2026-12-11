#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
summary=$repo/scripts/ci/summary.sh
t=$(mktemp -d "${SIFT_TMP:-${TMPDIR:-$repo}}/ci-summary.XXXXXX")
trap 'rm -rf "$t"' EXIT
mkdir -p "$t"/{logs,lane1,lane2}
printf '%s\n' \
	'build build PASS 0 0 main 0 0' 'simd-level simd-level PASS 0 0 main 0 0' \
	'installcheck-example installcheck FAIL 1 0 lane1 0 1' 'isolation-1 isolation FAIL 1 0 lane2 0 1' \
	'leakcheck leakcheck PASS 0 0 main 1 1' >"$t/logs/results"
workspace=/path/to/project
for pair in lane1:installcheck-example lane2:isolation-1; do
	lane=${pair%:*}
	f=$t/$lane/regression.diffs
	printf '%s\n' "diff -U3 $workspace/test/expected/example.out $lane/results/example.out" \
		"--- $workspace/test/expected/example.out" "+++ $lane/results/example.out" \
		'@@ -1 +1,106 @@' "-$workspace/test/data.csv" '+test/data.csv' >"$f"
	for ((i = 0; i < 105; i++)); do
		printf '+'; printf 'é%.0s' {1..400}; printf '\n'
	done >>"$f"
	printf 'not ok 1 - example\n# The differences can be viewed in the file "%s".\n' "$f" >"$t/logs/${pair#*:}.log"
done
cat "$t/logs/isolation-1.log" >>"$t/logs/installcheck-example.log"
printf '%s\n' 'not ok 2 - progress' '# log of node n:' '# a server line' '# what the check read (out):' '# tuples_done=1, expected 2 to 3' '# a second line' >>"$t/logs/installcheck-example.log"

run_summary() (
	set +e
	unset GITHUB_ACTIONS GITHUB_STEP_SUMMARY
	BASE=$t LOG=$t/logs REPO=$workspace LANES=2 t0=$SECONDS
	SUITES=(installcheck isolation) HARNESS=() J_ID=(installcheck-example isolation-1)
	declare -A J_SUITE=([installcheck-example]=installcheck [isolation-1]=isolation)
	summary_report() { :; }
	source "$summary"
)

for locale in C en_US.UTF-8; do
	if CI=1 LC_ALL=$locale DIFF_LINES=250 run_summary >"$t/out"; then
		echo 'FAIL: the summary reported success for failed jobs'
		exit 1
	fi
	sed -n '/^    == lane1\/regression\.diffs$/,/^jobs by state/{ /^jobs by state/d; p; }' "$t/out" >"$t/diffs"
	[[ $(wc -l <"$t/diffs") -eq 200 ]] || { echo 'FAIL: cap the displayed diff lines across all failed jobs'; exit 1; }
	LC_ALL=C awk 'length > 400 { exit 1 }' "$t/diffs" || { echo 'FAIL: cap the displayed diff line in bytes'; exit 1; }
	python3 -I -c 'import sys; sys.stdin.buffer.read().decode()' <"$t/diffs" || { echo 'FAIL: truncate diff lines at a UTF-8 character boundary'; exit 1; }
	grep -Fxq "    -$workspace/test/data.csv" "$t/diffs" && grep -Fxq '    +test/data.csv' "$t/diffs" ||
		{ echo 'FAIL: preserve the absolute and relative path values in a diff hunk'; exit 1; }
	grep -Fxq "    --- $workspace/test/expected/example.out" "$t/diffs"
	grep -Fxq '    +++ lane2/results/example.out' "$t/diffs"
	if grep -Fq "$t/" "$t/out"; then
		echo 'FAIL: render diagnostic paths relative to the run directory'
		exit 1
	fi
	grep -Eq ' logs \./logs$' "$t/out"
done
if CI= run_summary >"$t/out"; then
	echo 'FAIL: the summary reported success for failed jobs'
	exit 1
fi
grep -Fq " logs $t/logs" "$t/out"
grep -Fq '# tuples_done=1, expected 2 to 3' "$t/out" && ! grep -Eq '# (a server line|a second line)' "$t/out" ||
	{ echo 'FAIL: show the first line of what a failed check read, and no line of the node logs'; exit 1; }
# a shard with no job (scripts/ci/shards.sh keeps one): every array of the run is empty, which bash before 4.4 reads as unset under set -u
mkdir -p "$t/empty/logs"
printf '%s\n' 'build build PASS 0 0 main 0 0' 'simd-level simd-level PASS 0 0 main 0 0' 'leakcheck leakcheck PASS 0 0 main 1 1' >"$t/empty/logs/results"
empty_shard() (
	set +e
	unset GITHUB_ACTIONS GITHUB_STEP_SUMMARY
	BASE=$t/empty LOG=$t/empty/logs REPO=$workspace LANES=1 t0=$SECONDS
	SUITES=() HARNESS=() J_ID=()
	declare -A J_SUITE=()
	summary_report() { :; }
	source "$summary"
)
empty_shard >"$t/out" 2>&1 || { echo 'FAIL: the summary of a shard with no job fails'; cat "$t/out"; exit 1; }
