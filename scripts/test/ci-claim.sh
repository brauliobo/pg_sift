#!/usr/bin/env bash
# The claim of scripts/ci.sh (scripts/ci/claim.sh: claim, claim_locked) survives what other lanes do to its files: a lane removes its entry of running/ without the lock, and a lane that dies
# holding claim.lock must not hang the others. Seconds, no server.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
bad=0
fail() { echo "FAIL: $*"; bad=1; }
export TMP=$(mktemp -d); trap 'rm -rf "$TMP"' EXIT   # the lanes a watcher kills leave their scratch directory behind: 636 of them were in /tmp
# one claim in a fresh $BASE, in a subshell that a watcher kills after $2 seconds (default 10; no timeout(1) on macOS): $1 prepares it, the output is "rc CLAIMED lock=state"
claim_once() {
	local out pid watcher
	out=$(mktemp "$TMP/out.XXXXXX")
	"$BASH" -c '
		set -uo pipefail
		eval "$(sed -n "/^claim() {/,\$p" "$1/scripts/ci/claim.sh")"
		BASE=$(mktemp -d "$TMP/base.XXXXXX"); mkdir -p "$BASE/claims" "$BASE/running"; LANE=lane1
		J_ID=(a b); declare -A EST_MB=() J_AFTER=(); BUDGET_MB=100 JOB_MB=70
		eval "$2"
		claim && rc=0 || rc=$?
		echo "$rc ${CLAIMED:-} lock=$([[ -d $BASE/claim.lock ]] && echo held || echo free)"
		rm -rf "$BASE"' _ "$REPO" "$1" >"$out" 2>&1 &
	pid=$!
	( exec >/dev/null 2>&1; sleep "${2:-10}"; kill "$pid" ) &
	watcher=$!
	wait "$pid" 2>/dev/null
	kill "$watcher" 2>/dev/null; wait "$watcher" 2>/dev/null
	cat "$out"; rm -f "$out"
}
# the watchdog ends with the run that started it, also when that run was killed without a trap (a loop that outlived its parent once kept a tree of processes alive)
out=$("$BASH" -c '
	eval "$(sed -n "/^watchdog() {/,/^}/p" "$1/scripts/ci/scratch.sh")"
	BASE=$(mktemp -d "$TMP/base.XXXXXX") LOG=$BASE MAX_MB=999999999
	( exit 0 ) & MAIN=$!; wait "$MAIN"
	watchdog & w=$!
	for _ in {1..50}; do kill -0 "$w" 2>/dev/null || { echo ended; break; }; sleep 0.2; done
	kill "$w" 2>/dev/null; wait "$w" 2>/dev/null; rm -rf "$BASE"' _ "$REPO" 2>&1)
[[ $out == ended ]] || fail "the watchdog of a dead run keeps running: $out"
# A filesystem can update the reported block count while the test measures it.
python3 -I - "$REPO" "$TMP" <<'PY' || exit
from pathlib import Path
import runpy
import sys

tree_bytes = runpy.run_path(str(Path(sys.argv[1]) / "scripts/ci/scratch-size.py"))["tree_bytes"]
sparse = Path(sys.argv[2]) / "sparse"
with sparse.open("wb") as f:
    f.truncate(4 * 1024**2)
if tree_bytes(sparse, set()) >= 1024**2:
    sys.exit("sparse holes charged to the cap")

for name, offset, data in (("sparse", 4 * 1024**2, b"x"), ("compressible", 0, b"x" * 1024**2)):
    path = Path(sys.argv[2]) / name
    with path.open("wb") as f:
        f.seek(offset)
        f.write(data)
    before = path.stat().st_blocks * 512
    charged = tree_bytes(path, set())
    after = path.stat().st_blocks * 512
    if charged not in (before, after):
        sys.exit(f"{name}: charged {charged} bytes, allocation {before} to {after} bytes")
PY

# The watchdog stops an over-cap run even before a running job has a scratch directory.
out=$("$BASH" -c '
	set -uo pipefail
	eval "$(sed -n "/^job_peaks() {/,/^}/p;/^watchdog() {/,/^}/p" "$1/scripts/ci/scratch.sh")"
	BASE=$(mktemp -d "$TMP/base.XXXXXX") MAX_MB=2; LOG=$BASE/logs
	mkdir -p "$LOG/peak" "$BASE/running" "$BASE/claims/x" "$BASE/lane1"
	echo lane1 >"$BASE/claims/x/lane"; echo 70 >"$BASE/running/x"; declare -A J_CLUSTER=([x]=0)
	dir_mb() { if [[ $1 == "$BASE" ]]; then echo 3; else echo 0; fi; }
	sleep 20 & MAIN=$!
	watchdog & w=$!
	for _ in {1..50}; do [[ -e $LOG/cap_exceeded ]] && { echo "capped $(cat "$LOG/peak_mb")"; break; }; sleep 0.2; done
	kill "$w" "$MAIN" 2>/dev/null; wait "$w" "$MAIN" 2>/dev/null; rm -rf "$BASE"' _ "$REPO" 2>&1)
[[ $out == 'capped 3' ]] || fail "the watchdog does not stop a run over its cap while a job has no directory yet: $out"
# a job that failed sheds its data and keeps its logs: a run of many failures would reach the cap, and the watchdog stops every server of the run at it
out=$("$BASH" -c '
	set -uo pipefail
	source "$1/scripts/ci/procs.sh"
	source "$1/scripts/ci/claim.sh"
	SIFT_TMP=$(mktemp -d "$TMP/lane.XXXXXX"); declare -A J_CLUSTER=([x]=0)
	mkdir -p "$SIFT_TMP/x/node/data/base" "$SIFT_TMP/x/node/tap/log" "$SIFT_TMP/x/regress/t"
	head -c 100000 /dev/zero >"$SIFT_TMP/x/node/data/base/rel"; echo l >"$SIFT_TMP/x/node/postgres.log"; echo l >"$SIFT_TMP/x/node/tap/log/a.log"; echo d >"$SIFT_TMP/x/regress/t/regression.diffs"
	shed x
	echo "$(find "$SIFT_TMP/x" -type f | sed "s|$SIFT_TMP/x/||" | sort | tr "\n" " ")"
	mkdir -p "$SIFT_TMP/x/again"; echo d >"$SIFT_TMP/x/again/data"; KEEP=1 shed x; [[ -f $SIFT_TMP/x/again/data ]] && echo kept' _ "$REPO" 2>&1)
[[ $out == 'node/postgres.log node/tap/log/a.log regress/t/regression.diffs 
kept' ]] || fail "a failed job does not shed its data and keep its logs: $out"
# the summary of a run that hit its cap names the cause and the jobs that never started, and a suite whose log was never made does not read its own file
out=$(LC_ALL=C "$BASH" -c '
	set -uo pipefail
	REPO=$1 S=$1/scripts
	source "$S/ci/skips.sh"
	BASE=$(mktemp -d "$TMP/base.XXXXXX") LOG=$BASE/logs t0=$SECONDS LANES=1 HARNESS=() SUITES=(isa-baseline installcheck)
	mkdir -p "$LOG"
	J_ID=(isa-baseline installcheck-a installcheck-b); declare -A J_SUITE=([isa-baseline]=isa-baseline [installcheck-a]=installcheck [installcheck-b]=installcheck)
	echo "installcheck-a installcheck PASS 3 0 lane1 1 4 0.5 0" >"$LOG/results"; echo ok >"$LOG/installcheck-a.log"; : >"$LOG/jobs.tsv"
	echo "disk cap exceeded: 3098 MB > 3072 MB (CI_MAX_MB)" >"$LOG/cap_exceeded"
	source "$S/ci/summary.sh"' _ "$REPO" 2>&1)
[[ $out == *'disk cap exceeded: 3098 MB'*'not run: isa-baseline'*'not run: installcheck-b'* && $out != *'input file is output file'* && $out != *'No such file'* ]] ||
	fail "the summary of a run over its cap does not name the cause and the jobs that did not start: $out"
# a script that sources ci.sh is the $0 of its calls: every `"$0" --plan` started that script again, and so on without end (a profiling harness did, with 41,665 processes
# below one `bash /tmp/tmp.X quick`; bounded to 600 tasks the old ci.sh was still running after 12 s). ci.sh refuses to run outside a checkout, and stops at depth 8 inside one
if command -v timeout >/dev/null; then
	printf '#!/usr/bin/env bash\n. "%s/scripts/ci.sh" affected --list all\n' "$REPO" >"$TMP/harness.sh"
	out=$(timeout -k 2 30 bash "$TMP/harness.sh" 2>&1); rc=$?
	(( rc != 0 && rc != 124 )) && [[ $out == *'from the scripts/ of a checkout'* ]] || fail "a script that sources ci.sh from outside a checkout is not stopped at once (exit $rc): ${out:0:200}"
fi
# a running/ entry that cannot be read (removed between the glob and the read, here a dangling link) or is empty counts for nothing
out=$(claim_once 'ln -s "$BASE/gone" "$BASE/running/x"; : >"$BASE/running/y"')
[[ $out == '0 a lock=free' ]] || fail "a vanished entry of running/ stops the claim: $out"
out=$(claim_once 'echo 20 >"$BASE/running/x"')
[[ $out == '0 a lock=free' ]] || fail "a job that fits next to a running one is refused: $out"
out=$(claim_once 'echo 70 >"$BASE/running/x"')
[[ $out == '2  lock=free' ]] || fail "the claim does not count a running job: $out"
# the lock of a lane that died: its pid is gone, the claim removes the lock and goes on
out=$(claim_once 'mkdir "$BASE/claim.lock"; ( exit 0 ) & wait $!; echo $! >"$BASE/claim.lock/pid"')
[[ $out == *'removes the claim lock'*'0 a lock=free' ]] || fail "the lock of a dead lane is not removed: $out"
# a job id with slashes (e.g. installcheck-bm25/parallel/pushdown) maps to a flat claim/running key so mkdir never fails and re-queues forever
out=$(claim_once 'J_ID=(installcheck-bm25/parallel/pushdown)')
[[ $out == '0 installcheck-bm25/parallel/pushdown lock=free' ]] || fail "a slashed job id cannot be claimed: $out"
# the lock of a live lane is respected: the claim waits (here until the time limit)
out=$(claim_once 'mkdir "$BASE/claim.lock"; echo $$ >"$BASE/claim.lock/pid"; sleep 3 & echo $! >"$BASE/claim.lock/pid"' 2)
[[ -z $out ]] || fail "the lock of a live lane was taken: $out"
# claim.cursor advances past claimed jobs without skipping an unclaimed job that did not fit earlier
out=$("$BASH" -c '
	set -uo pipefail
	eval "$(sed -n "/^claim() {/, \$p" "$1/scripts/ci/claim.sh")"
	BASE=$(mktemp -d "$TMP/base.XXXXXX"); mkdir -p "$BASE/claims" "$BASE/running"; LANE=lane1
	J_ID=(big small tiny); declare -A EST_MB=([big]=90 [small]=40 [tiny]=40) J_AFTER=(); BUDGET_MB=100 JOB_MB=40
	echo 50 >"$BASE/running/other"
	claim && a=$CLAIMED || a=fail
	c1=$(cat "$BASE/claim.cursor")
	rm -f "$BASE/running/other" "$BASE/running/$a"
	claim && b=$CLAIMED || b=fail
	c2=$(cat "$BASE/claim.cursor")
	rm -f "$BASE/running/$b"
	claim && c=$CLAIMED || c=fail
	c3=$(cat "$BASE/claim.cursor")
	claim && d=$CLAIMED || d=$?
	echo "$a/$c1 $b/$c2 $c/$c3 $d/$(cat "$BASE/claim.cursor")"
	rm -rf "$BASE"' _ "$REPO" 2>&1)
[[ $out == 'small/0 big/1 tiny/3 1/3' ]] || fail "claim.cursor skipped or mis-advanced: $out"
# J_WAIT defers jobs whose background prep has not finished while backfilling ready jobs, then admits them once prep/<dep>.done records 0 (and skips on non-zero)
out=$("$BASH" -c '
	set -uo pipefail
	eval "$(sed -n "/^claim() {/, \$p" "$1/scripts/ci/claim.sh")"
	BASE=$(mktemp -d "$TMP/base.XXXXXX"); mkdir -p "$BASE/claims" "$BASE/running" "$BASE/prep"; LANE=lane1
	J_ID=(wait_ok ready wait_bad); declare -A EST_MB=() J_AFTER=() J_WAIT=([wait_ok]=dep1 [wait_bad]=dep2); BUDGET_MB=1000 JOB_MB=40
	claim && a=$CLAIMED || a=$?
	claim && b=$CLAIMED || b=$?
	echo 0 >"$BASE/prep/dep1.done"
	echo 1 >"$BASE/prep/dep2.done"
	claim && c=$CLAIMED || c=$?
	claim && d=$CLAIMED || d=$?
	echo "$a $b $c $d"
	rm -rf "$BASE"' _ "$REPO" 2>&1)
[[ $out == 'ready 2 wait_ok 1' ]] || fail "J_WAIT did not defer/admit/skip as expected: $out"
# scale_scratch_budget scales local multi-lane runs up to 70% of free space, leaves hosted CI and explicit overrides untouched
out=$("$BASH" -c '
	set -uo pipefail
	eval "$(sed -n "/^scale_scratch_budget() {/,/^}/p" "$1/scripts/ci/scratch.sh")"
	df() { printf "Filesystem 1024-blocks Used Available Capacity Mounted\ntmpfs 30000000 10000000 %s 33%% /tmp\n" "$FAKE_KB"; }
	for c in "12 - - - 20971520" "16 - - - 20971520" "4 - - - 20971520" "12 1 - - 20971520" "12 - 5120 - 20971520" "12 - - 3600 20971520" "12 - - - 4194304"; do
		read -r LANES ci cm cb FAKE_KB <<<"$c"
		unset CI CI_MAX_MB CI_BUDGET_MB
		[[ $ci == - ]] || CI=$ci; [[ $cm == - ]] || CI_MAX_MB=$cm; [[ $cb == - ]] || CI_BUDGET_MB=$cb
		MAX_MB=${CI_MAX_MB:-3072}; BUDGET_MB=${CI_BUDGET_MB:-$(( MAX_MB > 3072 ? MAX_MB - 1272 : 1800 ))}
		scale_scratch_budget /tmp
		printf "%s/%s " "$BUDGET_MB" "$MAX_MB"
	done' _ "$REPO" 2>&1)
[[ $out == '12000/13272 13064/14336 1800/3072 1800/3072 3848/5120 3600/3072 1800/3072 ' ]] || fail "scale_scratch_budget gave '$out'"
exit $bad
