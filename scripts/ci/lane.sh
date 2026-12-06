# shellcheck shell=bash
# A lane: run_job runs one job with its log, lane() takes jobs from the queue until it is empty and owns the cluster of the lane.
# Sourced by scripts/ci.sh; not a script of its own.
# job_par ID: the regression batches and TAP files the job runs at once (SIFT_REGRESS_JOBS, SIFT_TAP_JOBS of scripts/pgtest.sh): its share of the cores and of the scratch budget,
# BATCH_MB for each, among the lanes (a job after the pool runs alone). A shard of 4 lanes on 4 cores gives each job one; a run of one job (SIFT_CI_JOBS=assert) gives it the runner
job_par() {
	local lanes=$LANES n m
	[[ ! -v J_AFTER[$1] ]] || lanes=1
	n=$(( CORES / lanes )) m=$(( BUDGET_MB / lanes / BATCH_MB ))
	(( m >= n )) || n=$m
	JOB_PAR=$(( n > 1 ? n : 1 ))
}

# run_job ID: the job with its output in logs/ID.log (a job without the lane's cluster gets a directory of its own)
run_job() {
	job_par "$1"
	SIFT_REGRESS_JOBS=${SIFT_REGRESS_JOBS:-$JOB_PAR} SIFT_TAP_JOBS=${SIFT_TAP_JOBS:-$JOB_PAR} step "$1" "${J_SUITE[$1]}" bash -c '[[ $1 == 1 ]] || { SIFT_TMP=$SIFT_TMP/${2//\//__}; mkdir -p "$SIFT_TMP"; export SIFT_TMP; }; eval "$3"' \
		_ "${J_CLUSTER[$1]}" "$1" "${J_CMD[$1]}"
}

# lane N: takes the jobs the budget admits, in queue order; its cluster starts with the first job that needs one
lane() {
	local id started='' rc
	LANE=lane$1
	export SIFT_TMP=$BASE/$LANE SIFT_PORT=$((BASE_PORT + 10 * ($1 - 1)))
	mkdir -p "$SIFT_TMP"
	while kill -0 "$MAIN" 2>/dev/null && [[ ! -e $LOG/cap_exceeded ]]; do   # a run over its cap has stopped its servers: the jobs left would only fail
		claim && rc=0 || rc=$?
		case $rc in 1) break ;; 2) sleep 0.5; continue ;; esac
		id=$CLAIMED
		if [[ ${J_CLUSTER[$id]} == 1 && -z $started ]]; then started=1; "$S/pgtest.sh" start >"$LOG/$LANE.start.log" 2>&1; fi
		# a job that crashed the cluster leaves it in recovery, and the next job would fail on that, not on its own: wait, and drop what the failed one left
		if run_job "$id"; then tidy "$id"; else shed "$id"; fi
		rm -f "$BASE/running/${id//\//__}"
	done
	[[ -z $started ]] || "$S/pgtest.sh" stop
}
