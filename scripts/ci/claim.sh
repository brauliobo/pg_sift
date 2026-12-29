# shellcheck shell=bash
# How a lane takes a job: tidy after a pass, and the claim of the first job that fits the scratch budget under a lock directory.
# scripts/test/ci-claim.sh runs claim and claim_locked from this file. Sourced by scripts/ci.sh; not a script of its own.
# tidy ID: the data of a job that passed goes at once, so that the scratch directory holds only what runs: its databases in the
# lane's cluster, or its directory after the leak gate scanned it (a finding keeps the directory for the scan of the whole run)
tidy() {
	local key=${1//\//__}
	if [[ ${J_CLUSTER[$1]} == 1 ]]; then
		"$S/pgtest.sh" clean >/dev/null 2>&1
		[[ $1 != fuzz ]] || rm -rf "${SIFT_TMP:?}/fuzz"
	else
		stop_postmasters "$SIFT_TMP/$key" &&
			"$S/mem/leakcheck.sh" scan "$SIFT_TMP/$key" >/dev/null 2>&1 && rm -rf "${SIFT_TMP:?}/$key"
	fi
}

# shed ID: the data of a job that failed goes as well, and what the report and the artifact read stays (logs, diffs, outputs, the files of the leak gate): a run with many failures would
# otherwise fill the scratch directory, and the watchdog (scripts/ci/scratch.sh) stops every server of the run at its cap, which fails the jobs that are left for that and not for their own reason
shed() {
	local key=${1//\//__}
	if [[ ${J_CLUSTER[$1]} == 1 ]]; then
		"$S/pgtest.sh" clean >/dev/null 2>&1
		[[ $1 != fuzz || -n ${KEEP:-} ]] || find "${SIFT_TMP:?}/fuzz/lf" -maxdepth 2 -type f -perm -100 -delete 2>/dev/null || true
		return 0
	fi
	[[ -z ${KEEP:-} && -z ${SIFT_TAP_KEEP:-} ]] || return 0
	stop_postmasters "$SIFT_TMP/$key" || return 1
	find "${SIFT_TMP:?}/$key" -type f ! \( -name '*.log' -o -name '*.diffs' -o -name '*.out' -o -name '*.report' -o -name 'asan.*' -o -name 'ubsan.*' -o -name 'leakcheck.*' \) -delete 2>/dev/null
	find "${SIFT_TMP:?}/$key" -mindepth 1 -type d -empty -delete 2>/dev/null
	return 0
}

# claim: sets CLAIMED to the first job of the queue that nobody has claimed and whose estimate fits the budget with the ones
# running (the first job always fits); returns 1 when the queue is empty, 2 when nothing fits yet. The lock is a directory: macOS has no flock
# A lane that dies holding the lock would hang the others in this loop until the job timeout, so the lock names its owner (pid) and a waiter removes a lock whose owner is
# gone, or that has no owner after 60 s (a lane killed between the mkdir and the write of the pid)
claim() {
	local rc spin=0 owner stale=''
	until mkdir "$BASE/claim.lock" 2>/dev/null; do
		[[ -d $BASE ]] || { echo "ci: $BASE is gone, the lane stops" >&2; exit 1; }
		if (( ++spin % 50 == 0 )); then
			owner=$(cat "$BASE/claim.lock/pid" 2>/dev/null)
			if [[ -n $owner ]]; then kill -0 "$owner" 2>/dev/null || stale=1; else (( spin < 3000 )) || stale=1; fi
			if [[ -n $stale ]]; then
				echo "ci: $LANE removes the claim lock of ${owner:-no owner}, which is gone" >&2
				rm -rf "$BASE/claim.lock"
				stale=
			fi
		fi
		sleep 0.02
	done
	echo "$BASHPID" >"$BASE/claim.lock/pid"
	claim_locked && rc=0 || rc=$?
	rm -rf "$BASE/claim.lock"
	return $rc
}
claim_locked() {
	local id key est used=0 left=0 f v i cursor=0 next_cursor=-1 n=${#J_ID[@]} has_wait=0 dep dep_rc
	declare -p J_WAIT &>/dev/null && has_wait=1
	# a lane removes its file from running/ without the lock, at any moment: a file that is gone (or empty) counts for nothing, and no error may leave this function with the lock held
	for f in "$BASE"/running/*; do
		v=0; { read -r v; } 2>/dev/null <"$f" || v=0
		used=$((used + ${v:-0}))
	done
	[[ ! -f $BASE/claim.cursor ]] || { read -r cursor <"$BASE/claim.cursor" 2>/dev/null || cursor=0; }
	[[ $cursor =~ ^[0-9]+$ ]] || cursor=0
	for (( i = cursor; i < n; i++ )); do
		id=${J_ID[i]}
		key=${id//\//__}
		[[ ! -d $BASE/claims/$key && ! -v J_AFTER[$id] ]] || continue
		if (( has_wait )) && [[ -v J_WAIT[$id] ]]; then
			dep=${J_WAIT[$id]}
			if [[ ! -f $BASE/prep/$dep.done ]]; then
				(( next_cursor >= 0 )) || next_cursor=$i
				left=1
				continue
			fi
			dep_rc=1; { read -r dep_rc; } 2>/dev/null <"$BASE/prep/$dep.done" || dep_rc=1
			[[ $dep_rc == 0 ]] || continue
		fi
		(( next_cursor >= 0 )) || next_cursor=$i
		left=1
		est=${EST_MB[$id]:-$JOB_MB}
		(( used == 0 || used + est <= BUDGET_MB )) || continue
		mkdir "$BASE/claims/$key"
		echo "$est" >"$BASE/running/$key"
		echo "$LANE" >"$BASE/claims/$key/lane"
		echo "$SECONDS" >"$BASE/claims/$key/start"
		echo "$id" >"$BASE/claims/$key/id"
		if (( next_cursor == i )); then echo $((i + 1)) >"$BASE/claim.cursor"
		else echo "$next_cursor" >"$BASE/claim.cursor"; fi
		CLAIMED=$id
		return 0
	done
	(( next_cursor < 0 )) && echo "$n" >"$BASE/claim.cursor" || echo "$next_cursor" >"$BASE/claim.cursor"
	return $(( left ? 2 : 1 ))
}
