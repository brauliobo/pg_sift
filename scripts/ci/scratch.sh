# shellcheck shell=bash
# The scratch directory of a run: paths and ports, the watchdog on its size, the heartbeat, the cleanup on exit, and step().
# scripts/test/ci-claim.sh runs watchdog from this file. Sourced by scripts/ci.sh; not a script of its own.
# Default local Linux CI runs to tmpfs (/dev/shm when writable with >= 4 GiB free) so PostgreSQL clusters never write WAL/PGDATA to disk even if TMPDIR points to disk.
# a Unix-domain socket path holds 103 bytes on macOS, where $TMPDIR is a long per-user directory: the clusters' sockets would not fit under it
if [[ $(uname -s) == Darwin ]]; then
	TMPBASE=/tmp
elif [[ -z ${CI:-} && -d /dev/shm && -w /dev/shm ]] \
	&& (( $(df -Pk /dev/shm 2>/dev/null | awk 'NR == 2 { print int($4 / 1024) }') >= 4096 )); then
	TMPBASE=/dev/shm
else
	TMPBASE=${TMPDIR:-/tmp}
fi
# macOS: initdb rejects LC_MESSAGES=C (below) next to an unset LANG, which a shell without a terminal (ssh, cron) has
[[ $(uname -s) != Darwin ]] || export LANG=${LANG:-en_US.UTF-8}
# scratch_dir DIR: DIR without its trailing slashes; the run removes it first, so a root or empty one is refused
scratch_dir() { [[ $1 =~ ^(.*[^/])/*$ ]] || { echo "ci: SIFT_CI_TMP='$1' is not a directory below the root" >&2; return 2; }; echo "${BASH_REMATCH[1]}"; }
BASE=$(scratch_dir "${SIFT_CI_TMP:-$TMPBASE/sift-ci-$$}") || exit 2
LOG=$BASE/logs
SUMMARY_DIR=$TMPBASE/sift-ci-summary   # one line per job of the last run of each tier and shard: what passed, failed or skipped, and why, once the logs of the passing jobs are gone
BASE_PORT=${SIFT_PORT:-56130}
# one initdb per run: every cluster starts as a copy (the shell tests and lane clusters, with 1 MB WAL segments; the
# PostgreSQL::Test::Cluster nodes, which are all WAL tests)
# SIFT_PREBUILT_ROOT (scripts/ci/build.sh): the staged root of the testing library; only the build step of the run (scripts/ci/run.sh) may see it, the jobs that build a flavor of their own must not
PREBUILT=${SIFT_PREBUILT_ROOT:-}
unset SIFT_PREBUILT_ROOT
export SIFT_ROOT=${PREBUILT:-$BASE/root} SIFT_INITDB_TEMPLATE=$BASE/initdb-shell INITDB_TEMPLATE=$BASE/initdb-perl PG_TEST_PORT_DIR=$BASE/ports
reap_stale "$TMPBASE"
[[ -n ${CI:-} ]] || "$S/bench/pressure.sh" --wait || echo "ci: the box is still under pressure after the wait, starting anyway" >&2   # a shared box: the lanes would stall the others
rm -rf "$BASE" && mkdir -p "$LOG" "$LOG/peak" "$BASE/claims" "$BASE/running" "$PG_TEST_PORT_DIR"
proc_id "$MAIN" >"$BASE/run.pid"   # scripts/ci.sh stop DIR ends this run by this pid, never by a name
# scale_scratch_budget DIR: on a local multi-lane run with default CI_MAX_MB/CI_BUDGET_MB, raise MAX_MB and BUDGET_MB with LANES up to 70% of free space on the scratch filesystem so
# 8..16 local lanes do not starve on the 1800 MB hosted-runner default (hosted CI and explicit CI_MAX_MB/CI_BUDGET_MB overrides stay untouched)
scale_scratch_budget() {
	[[ -z ${CI:-} && -z ${CI_MAX_MB:-} && -z ${CI_BUDGET_MB:-} ]] || return 0
	(( LANES > 4 )) || return 0
	local avail want_max cap_max
	avail=$(df -Pk "$1" 2>/dev/null | awk 'NR == 2 { print int($4 / 1024) }')
	[[ $avail =~ ^[0-9]+$ && $avail -gt 0 ]] || return 0
	want_max=$(( LANES * 1000 + 1272 ))
	cap_max=$(( avail * 70 / 100 ))
	(( want_max <= cap_max )) || want_max=$cap_max
	if (( want_max > MAX_MB )); then
		MAX_MB=$want_max
		BUDGET_MB=$(( MAX_MB - 1272 ))
	fi
}
scale_scratch_budget "$BASE"
t0=$SECONDS

dir_mb() { python3 -I "$S/ci/scratch-size.py" "$1"; }
# job_peaks: the size of the scratch of each running job (its lane directory, with the lane's cluster, when it uses it; else its own directory) into logs/peak/ID: step() records it and
# compares it with the estimate the scheduler trusts
job_peaks() {
	local f key id dir mb
	for f in "$BASE"/running/*; do
		key=${f##*/}
		[[ -f $BASE/claims/$key/lane ]] || continue
		id=$(cat "$BASE/claims/$key/id" 2>/dev/null || printf '%s' "$key")
		dir=$BASE/$(<"$BASE/claims/$key/lane")
		[[ ${J_CLUSTER[$id]:-0} == 1 ]] || dir=$dir/$key
		mb=$(dir_mb "$dir")
		(( mb > $(cat "$LOG/peak/$key" 2>/dev/null || echo 0) )) && echo "$mb" >"$LOG/peak/$key"
	done
}
watchdog() { # stops every postmaster under $BASE once the scratch directory passes the cap
	local peak=0 mb
	while sleep 5 && kill -0 "$MAIN" 2>/dev/null; do   # the lanes and these loops end with the run, also when it was killed without a trap
		job_peaks
		mb=$(dir_mb "$BASE")
		(( mb > peak )) && { peak=$mb; echo "$peak" >"$LOG/peak_mb"; }
		if (( mb > MAX_MB )); then
			echo "disk cap exceeded: $mb MB > $MAX_MB MB (CI_MAX_MB)" >"$LOG/cap_exceeded"
			find "$BASE" -name postmaster.pid -exec head -1 {} \; | xargs -r kill -QUIT 2>/dev/null
			return
		fi
	done
}
watchdog &
WATCHDOG=$!
# a job that runs long (difftest-col takes two to three hours in the full tier) is silent in the live log until it ends: every 5 minutes the jobs past
# 10 minutes are listed with the last line of their own log, so that a long run is told from a hang by whether that line moves
heartbeat() {
	local f key id s
	while sleep 300 && kill -0 "$MAIN" 2>/dev/null; do
		for f in "$BASE"/running/*; do
			[[ -e $f ]] || continue
			key=${f##*/}
			[[ -f $BASE/claims/$key/start ]] || continue
			id=$(cat "$BASE/claims/$key/id" 2>/dev/null || printf '%s' "$key")
			s=$(<"$BASE/claims/$key/start")
			(( SECONDS - ${s:-$SECONDS} >= 600 )) && printf 'ci: running %s %s s (%s): %s\n' "$id" "$((SECONDS - ${s:-$SECONDS}))" "$(<"$BASE/claims/$key/lane")" "$(tail -n 1 "$LOG/$key.log" 2>/dev/null | cut -c1-160)"
		done
	done
}
heartbeat &
HEARTBEAT=$!
# SIFT_CI_STATS=1: the footprint of the run by component, lane and memory (scripts/ci/stats.sh), printed after the summary
[[ -z ${SIFT_CI_STATS:-} ]] || { "$S/ci/stats.sh" "$BASE" >"$LOG/stats.txt" 2>&1 & STATS=$!; }
# leaves nothing running: the lanes, their jobs and every postmaster under $BASE are stopped. The scratch directory goes when everything passed or the run was interrupted in
# a directory of its own; a failure keeps it for the logs (and `kept` tells reap_stale), as does an explicit SIFT_CI_TMP that a cancelled job uploads
cleanup() {
	trap '' INT TERM
	kill "$WATCHDOG" "$HEARTBEAT" ${STATS:-} 2>/dev/null
	local pids scratch=$BASE; pids=$(descendants $$)
	[[ -z ${CI:-} ]] || scratch=${BASE##*/}
	[[ -z $pids ]] || kill $pids 2>/dev/null
	stop_postmasters "$BASE" || { echo "ci: shutdown failed, scratch kept: $scratch" >&2; return 1; }
	[[ ! -s $LOG/jobs.tsv ]] || { mkdir -p "$SUMMARY_DIR" && cp "$LOG/jobs.tsv" "$SUMMARY_DIR/$MODE-${SHARD}of${NSHARDS:-1}.tsv"; }
	if [[ -z ${KEEP:-} ]] && { [[ ${failed:-1} == 0 ]] || [[ -n ${interrupted:-} && -z ${SIFT_CI_TMP:-} ]]; }; then rm -rf "$BASE"; else touch "$BASE/kept" 2>/dev/null; echo "scratch kept: $scratch"; fi
}
trap cleanup EXIT
trap 'interrupted=1; exit 130' INT
trap 'interrupted=1; exit 143' TERM

# processor_ticks: "BUSY ALL", the ticks the processors of the machine have worked and passed since it started; processors_busy FROM TO: the share that worked between two of them
processor_ticks() { awk '/^cpu / { for (i = 2; i <= 9; i++) all += $i; print all - $5 - $6, all }' /proc/stat 2>/dev/null || echo 0 0; }
processors_busy() { awk -v f="$1" -v t="$2" 'BEGIN { split(f, a); split(t, b); d = b[2] - a[2]; print (d > 0 ? int((b[1] - a[1]) * 100 / d) : "?") "%" }'; }
# sql_times ID LOG: the milliseconds of every regression test of the job on one line, the source of the times the batches are packed by (scripts/ci/times.py --regress)
sql_times() { awk -v id="$1" '{ ok = $1 == "not" ? 2 : 1 } $ok == "ok" && $(ok + 5) == "ms" { t = t " " $(ok + 3) "=" $(ok + 4) } END { if (t) print "ci: sql-ms " id t }' "$2"; }
# lane_cpu ID: the CPU seconds the lane cluster's postmaster has spent on the backends and workers it reaped (a job on the lane cluster
# runs its queries there; the other jobs start clusters of their own, which scripts/bench/cpu-time.py counts)
lane_cpu() {
	[[ ${J_CLUSTER[$1]:-0} == 1 && -f $SIFT_TMP/data/postmaster.pid ]] || { echo 0; return; }
	awk '{ print ($16 + $17) / 100 }' "/proc/$(head -1 "$SIFT_TMP/data/postmaster.pid")/stat" 2>/dev/null || echo 0
}
# step ID SUITE CMD...: runs one job or stage with its output in logs/ID.log; appends "id suite status seconds skips lane start end cpu_seconds peak_mb"
# to the results and the line of the job to the retained summary (jobs.tsv), and returns its status. A skip that gives no reason fails the job
step() {
	local id=$1 key=${1//\//__} suite=$2 t=$SECONDS status=PASS skips c0 c1 rc=0 peak
	shift 2
	[[ -e $LOG/cap_exceeded ]] && return
	c0=$(lane_cpu "$id")
	${JOB_TIMEOUT[@]+"${JOB_TIMEOUT[@]}"} "$S/bench/cpu-time.py" "$LOG/$key.cpu" "$@" >"$LOG/$key.log" 2>&1 || { rc=$?; status=FAIL; }
	if (( rc == 124 || rc == 137 )); then
		{ echo "ci: $id stopped after $((SECONDS - t)) s (CI_JOB_TIMEOUT), the end of its log:"; tail -n 40 "$LOG/$key.log"; } | tee -a "$LOG/$key.log"
	fi
	c1=$(lane_cpu "$id")
	skips=$(job_skips "$LOG/$key.log" | grep -c .)
	[[ $status == FAIL ]] || ! job_skips "$LOG/$key.log" | grep -xF "$NO_REASON" >/dev/null || { status=FAIL; echo "ci: $id skips without a reason: say why (SKIP: reason)" | tee -a "$LOG/$key.log"; }
	peak=$(cat "$LOG/peak/$key" 2>/dev/null || echo 0)
	echo "ci: $status $id $((SECONDS - t)) s ($LANE)"
	printf '%s %s %s %s %s %s %s %s %s %s\n' "$id" "$suite" "$status" $((SECONDS - t)) "$skips" "$LANE" "$t" "$SECONDS" \
		"$(awk -v a="$(cat "$LOG/$key.cpu" 2>/dev/null || echo 0)" -v c0="$c0" -v c1="$c1" 'BEGIN { printf "%.1f", a + c1 - c0 }')" "$peak" >>"$LOG/results"
	job_row "$id" "$status" $((SECONDS - t)) "$peak" "$LOG/$key.log" >>"$LOG/jobs.tsv"
	# a job that outgrew the estimate the scheduler trusts is named in the summary: the budget holds only while EST_MB is true
	(( peak > ${EST_MB[$id]:-$JOB_MB} * 5 / 4 + 100 )) && echo "$id $peak ${EST_MB[$id]:-$JOB_MB}" >>"$LOG/estimates"
	[[ $id != installcheck-* || $status != PASS || -z ${SIFT_CI_PASSED:-} ]] || awk '$1 == "ok" && $6 == "ms" { print $4 }' "$LOG/$key.log" >>"$SIFT_CI_PASSED"
	[[ $id != @(installcheck|asan-leaks)-* ]] || sql_times "$id" "$LOG/$key.log"
	# emit slow inner timings before passing logs are removed, so batches and fast-gate runs never hide a slow test or step in hosted logs
	if [[ $id == installcheck-* ]]; then
		awk -v id="$id" -v min="${CI_SLOW_SQL_MS:-5000}" \
			'$1 == "ok" && $6 == "ms" && $5 + 0 >= min { printf "ci: slow-sql %s %.1fs (%s)\n", $4, $5 / 1000, id }
			 $1 == "not" && $2 == "ok" && $7 == "ms" && $6 + 0 >= min { printf "ci: slow-sql %s %.1fs (%s)\n", $5, $6 / 1000, id }' \
			"$LOG/$key.log" 2>/dev/null || true
	elif [[ $id == fast-gate* || $id == compat-f1-fast-gate ]]; then
		awk -v id="$id" -v min="${CI_SLOW_STEP_SECS:-10}" \
			'$1 != "step" && $2 ~ /^[0-9]+$/ && ($3 == "ok" || $3 == "FAIL") && $4 ~ /^[0-9]+$/ && $4 + 0 >= min { printf "ci: slow-step %s/%s %ss\n", id, $1, $4 }' \
			"$LOG/$key.log" 2>/dev/null || true
	fi
	# the log of a run that is cut (a timeout, a hang) names the jobs that had finished: the results are in the logs artifact of a failed run only
	printf 'ci: %-44s %s %5ss lane %s\n' "$id" "$status" $((SECONDS - t)) "$LANE"
	[[ $status == PASS ]]
}
