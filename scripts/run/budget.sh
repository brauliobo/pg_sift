#!/usr/bin/env bash
# Bounded runs: every entry point of the tests and benchmarks has a row in scripts/run/budgets.tsv (wall seconds, peak tmpfs MB) and runs under it.
#
#   scripts/run/budget.sh run NAME CMD...   CMD under the budget of NAME; a run over its wall or tmpfs budget is stopped and reported as a BUDGET FAILURE
#                                       (exit 124 wall, 125 tmpfs) with the slowest steps of $BUDGET_STEPS. Without SIFT_TMP the run gets a scratch
#                                       directory of its own on tmpfs, removed on exit; on failure only its logs and repro files (at most 20 MB) are kept in
#                                       $BUDGET_KEEP/NAME.<time> (default /dev/shm/sift-budget-fail, or under $TMPDIR where there is no /dev/shm). A scratch directory the caller made is the caller's to remove.
#   scripts/run/budget.sh prune [DIR]       bounds the kept failures of DIR (default $BUDGET_KEEP): the newest BUDGET_KEEP_MAX (25), none older than BUDGET_KEEP_TTL_MIN (60) minutes,
#                                       at most BUDGET_KEEP_MB (128) MB in all, the oldest removed first; every kept failure runs it
#   scripts/run/budget.sh tap FILE          for prove --exec: the TAP file under tap:<name>, else tap:default
#   scripts/run/budget.sh step NAME CMD...  CMD, its wall seconds appended to $BUDGET_STEPS (the slowest steps of a budget failure)
#   scripts/run/budget.sh limits NAME       "SECONDS MB" of NAME
#   scripts/run/budget.sh list              the table
#   scripts/run/budget.sh --selftest        the retention of the kept failures
# BUDGET_RESULTS=FILE appends "label rc wall_s limit_s peak_mb limit_mb" per run (the label is BUDGET_LABEL, else the name). The budget is the owner's: raise a row only with the measurement that justifies it.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
command -v timeout >/dev/null || { echo 'needs timeout (macOS: brew install coreutils, then put gtimeout on PATH as timeout)' >&2; exit 1; }
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
TABLE=${BUDGET_TABLE:-$HERE/budgets.tsv}
source "$HERE/../ci/procs.sh"
OWN=
cleanup() { [[ -z $OWN ]] || { stop_postmasters "$OWN" && rm -rf "$OWN"; }; }
trap cleanup EXIT

limits() {
	awk -F'\t' -v n="$1" '$1 !~ /^#/ && $1 == n { print $2, $3; found = 1; exit } END { exit !found }' "$TABLE" \
		|| { echo "budget: no row for '$1' in $TABLE: every entry point needs one (scripts/check/budgets.sh)" >&2; return 2; }
}

shm_dir() { [[ -d /dev/shm && -w /dev/shm ]] && echo /dev/shm || echo "${TMPDIR:-/tmp}"; }

peak_mb() { du -sm "$1" 2>/dev/null | cut -f1; }

keep_failure() { # SCRATCH NAME: logs and small repro files only
	local dst=$BUDGET_KEEP/$2.$(date +%H%M%S) f LC_ALL=C
	mkdir -p -- "$dst"
	( cd -- "$1" && find . -type f -size -2M \
		\( -name '*.log' -o -name '*.diffs' -o -name 'FAIL-*' -o -name summary.txt -o -name '*.out' \) -print0 ) |
	while IFS= read -r -d '' f; do
		if (( $("$HERE/../build/dir-kb.sh" "$dst") < 20480 )); then
			mkdir -p -- "$dst/${f%/*}" && cp -- "$1/$f" "$dst/$f"
		fi
	done
	echo "budget: failure files in $dst"
	prune "$BUDGET_KEEP"
}

prune() ( # DIR: the kept failures, newest first, are dropped past the count, the age or the size
	local n=0 total=0 kb d LC_ALL=C
	[[ -d $1 ]] || return 0
	cd -- "$1" || return
	find . -mindepth 1 -maxdepth 1 \( -mmin +"${BUDGET_KEEP_TTL_MIN:-60}" -exec rm -rf -- {} + -o -print0 \) |
	python3 -I -c '
import os, sys

paths = []
for path in sys.stdin.buffer.read().split(b"\0")[:-1]:
    try:
        paths.append((-os.lstat(path).st_mtime_ns, path))
    except FileNotFoundError:
        continue
for _, path in sorted(paths):
    sys.stdout.buffer.write(path + b"\0")
' |
	while IFS= read -r -d '' d; do
		kb=$("$HERE/../build/dir-kb.sh" "$d")
		if (( ++n > ${BUDGET_KEEP_MAX:-25} || total + kb > ${BUDGET_KEEP_MB:-128} * 1024 )); then
			rm -rf -- "$d"
		else
			total=$((total + kb))
		fi
	done
)

selftest() {
	local t name=$'name\nwith-newline' kept BUDGET_KEEP
	t=$(mktemp -d); trap "rm -rf '$t'" EXIT
	mkdir -p "$t"/{old,a,b,c,big}
	touch -d '-2 hours' "$t/old"; touch -d '-3 min' "$t/a"; touch -d '-2 min' "$t/b"; touch -d '-1 min' "$t/c"
	BUDGET_KEEP_MAX=2 prune "$t"
	[[ $(ls "$t" | sort | tr '\n' ' ') == 'big c ' ]] || { echo "budget selftest: count/age retention kept: $(ls "$t")"; return 1; }
	dd if=/dev/null of="$t/big/f" bs=1024 seek=3072 2>/dev/null
	mv "$t/big" "$t/$name"; touch -d '-5 min' "$t/$name"
	mkdir "$t/d"; head -c 1048576 /dev/zero >"$t/d/f"
	BUDGET_KEEP_MB=2 prune "$t"
	[[ $(ls "$t" | sort | tr '\n' ' ') == 'c d ' ]] || { echo "budget selftest: the size cap kept: $(ls "$t")"; return 1; }
	prune "$t/none" || { echo "budget selftest: a missing directory fails"; return 1; }
	mkdir "$t/logs"
	printf x >"$t/logs/$name.log"
	BUDGET_KEEP=$t/fail
	keep_failure "$t/logs" selftest >/dev/null || return
	kept=("$t/fail/"*/)
	cmp "$t/logs/$name.log" "${kept[0]}$name.log" || { echo "budget selftest: a log with a newline in its name was lost"; return 1; }
	echo "budget selftest: ok"
}

run() {
	local name=$1 secs mb scratch pid rc= start=$SECONDS peak=0 now why= who st tick
	shift
	read -r secs mb < <(limits "$name") || return 2
	secs=${BUDGET_SECS:-$secs}
	if [[ -n ${BUDGET_ACTIVE:-} ]]; then # inside a run: the wall budget of this entry point only; the scratch and the results are the outer run's
		timeout -k 30 "$secs" "$@"; rc=$?
		(( rc != 124 )) || echo "BUDGET FAILURE: $name: wall budget of $secs s exceeded" >&2
		return "$rc"
	fi
	export BUDGET_ACTIVE=$name
	local shm; shm=$(shm_dir)
	BUDGET_KEEP=${BUDGET_KEEP:-$shm/sift-budget-fail}
	if [[ -z ${SIFT_TMP:-} ]]; then
		scratch=$(mktemp -d "$shm/sift-budget-${name//[^A-Za-z0-9_.-]/_}.XXXXXX") && OWN=$scratch
		export SIFT_TMP=$scratch
	fi
	scratch=${BUDGET_SCRATCH:-$SIFT_TMP}
	mkdir -p "$scratch"
	export BUDGET_STEPS=${BUDGET_STEPS:-$SIFT_TMP/steps.tsv}
	timeout -k 30 "$secs" "$@" & pid=$!
	trap 'kill -TERM "$pid" 2>/dev/null' INT TERM
	while [[ -z $rc ]]; do
		now=$(peak_mb "$scratch"); (( now > peak )) && peak=$now
		(( now > mb )) && { why=tmpfs; kill -TERM "$pid" 2>/dev/null; wait "$pid"; rc=$?; break; }
		sleep 5 & tick=$!
		who=; wait -n -p who "$pid" "$tick"; st=$?
		[[ $who == "$pid" ]] && rc=$st
		kill "$tick" 2>/dev/null
	done
	trap - INT TERM
	now=$(peak_mb "$scratch"); (( now > peak )) && peak=$now
	[[ $why == tmpfs ]] && rc=125
	if (( rc == 124 || rc == 137 )) && (( SECONDS - start >= secs )); then why=wall; rc=124; fi
	if [[ -n $why ]]; then
		echo "BUDGET FAILURE: $name: $why budget exceeded (wall $((SECONDS - start)) s of $secs s, peak $peak MB of $mb MB)" >&2
		echo "slowest steps:" >&2
		{ sort -rn "$BUDGET_STEPS" 2>/dev/null | head -5 | sed 's/^/  /'; } >&2
	fi
	(( rc == 0 )) || stop_postmasters "$scratch"
	(( rc == 0 )) || keep_failure "$scratch" "${name//[^A-Za-z0-9_.-]/_}"
	[[ -z ${BUDGET_RESULTS:-} ]] || printf '%s\t%s\t%s\t%s\t%s\t%s\n' "${BUDGET_LABEL:-$name}" "$rc" "$((SECONDS - start))" "$secs" "$peak" "$mb" >>"$BUDGET_RESULTS"
	echo "budget $name: rc=$rc wall=$((SECONDS - start))/${secs} s, tmpfs peak=${peak}/${mb} MB" >&2
	return "$rc"
}

tap() {
	local name=${1##*test/t/}
	name=${name%.*}
	limits "tap:$name" >/dev/null 2>&1 || name=default
	BUDGET_SCRATCH=${SIFT_TMP:?}/tap "$0" run "tap:$name" bash "$@"
}

step() {
	local name=$1 s=$SECONDS rc
	shift
	"$@"; rc=$?
	[[ -z ${BUDGET_STEPS:-} ]] || printf '%s\t%s\n' "$((SECONDS - s))" "$name" >>"$BUDGET_STEPS"
	return $rc
}

case ${1:-} in
	run) shift; run "$@" ;;
	tap) shift; tap "$@" ;;
	step) shift; step "$@" ;;
	limits) limits "${2:?}" ;;
	list) grep -v '^#' "$TABLE" ;;
	prune) prune "${2:-${BUDGET_KEEP:-$(shm_dir)/sift-budget-fail}}" ;;
	--selftest) selftest ;;
	*) sed -n '2,16p' "$0"; exit 2 ;;
esac
