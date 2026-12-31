# shellcheck shell=bash
# SIFT_CI_SHARD=K/N: cuts the queue into the slice of this runner, prints the plan for --plan, and refuses a run with no job. Sourced by scripts/ci.sh; not a script of its own.
# The jobs are cut by weight (weights.sh: the seconds of a lane each took in a hosted run): the heaviest job goes to the shard with the least load so far, which balances the shards to
# within a few percent (--selftest checks it, and that the shards are the plan exactly once). Shard 1 runs the checks of the harness. The jobs that run after the
# pool count against their shard before the pool is assigned, times the lanes of a hosted runner (AFTER_LANES: they run alone, every
# second of theirs idles the other lanes). A shard queues its jobs heaviest first (heaviest_first): a lane that
# takes a 6 minute job last ends the shard 6 minutes after the others.
# These jobs share the testing build for the previous major, including its cold build.
shares_upgrade_build() { [[ $1 == @(tap-shell-compat/pg_upgrade/basic|tap-shell-col/f2/pg_upgrade) ]]; }
COMPAT_SHARD_JOBS='^tap-(shell-)?compat/'
# The CPU-bound jobs (fast gates, differential tests, hardened build, fuzzers, release library runs, load and memory slope tests) run 1.5 to 2 times their weight when several share the 4 cores of a
# runner: in a hosted run the shard with four of them took 3568 lane seconds where its weights said 4600 and the shard with none 2082. They are spread first, to the shard with the fewest of them
# (the lightest load breaks a tie), and the rest is cut by weight around them.
HEAVY_JOBS='^(fast-gate-assert-|fast-gate-release|compat-f1-fast-gate|difftest|hardened|fuzz|release-library-regress|tap-shell-col/f2/stream_budget$|tap-shell-core/load_|tap-shell-mem/slope-)'
# Jobs that assert pg_sift is not in shared_preload_libraries stay on odd (1-based) shards
# (0-based k % 2 == 0), because CI enables SIFT_PG_PRELOAD=1 on even PG18 x86 shards.
NO_PRELOAD_JOBS='^(installcheck-batch-nopreload|plan-gate-table$|tap-shell-col/build/exact_memory$|tap-shell-core/install_notice$|tap-shell-core/sb_mask_small$|tap-shell-agg/first_statement$|tap-shell-mem/budget$|tap-shell-table/copy_first_statement$)'
# shard_loads N: SHARD_OF[job] (0-based shard) and LOAD[k], placing exclusive jobs before balancing the pool
declare -A SHARD_OF
shard_loads() {
	local pool=$1 line id k i placement
	SHARD_OF=() LOAD=()
	for (( k = 0; k < pool; k++ )); do LOAD[k]=0; done
	for id in ${J_ID[@]+"${J_ID[@]}"}; do
		[[ -v J_AFTER[$id] ]] || continue
		placement=${J_AFTER[$id]} k=$(( pool - 1 ))
		for p in $placement; do [[ $p != */"$pool" ]] || { k=$(( ${p%/*} - 1 )); break; }; done
		weight_of "$id"; SHARD_OF[$id]=$k LOAD[k]=$(( LOAD[k] + WEIGHT * AFTER_LANES ))
	done
	for id in ${J_ID[@]+"${J_ID[@]}"}; do
		[[ ! -v SHARD_OF[$id] ]] && shares_upgrade_build "$id" || continue
		weight_of "$id"; SHARD_OF[$id]=0 LOAD[0]=$(( LOAD[0] + WEIGHT ))
	done
	if (( pool >= 4 )); then
		while read -r line; do
			id=${line#* }; k=0
			[[ $id =~ $NO_PRELOAD_JOBS ]] || { (( LOAD[1] < LOAD[0] )) && k=1; }
			SHARD_OF[$id]=$k LOAD[k]=$(( LOAD[k] + ${line% *} ))
		done < <(for id in ${J_ID[@]+"${J_ID[@]}"}; do
			[[ -v SHARD_OF[$id] ]] && continue
			needs_git_history "$id" || needs_toolchain "$id" || continue
			weight_of "$id"; echo "$WEIGHT $id"
		done | sort -s -k1,1nr)
	fi
	spread_jobs "$COMPAT_SHARD_JOBS"
	spread_jobs "$HEAVY_JOBS"
	while read -r line; do
		id=${line#* }; k=0
		for (( i = 2; i < pool; i += 2 )); do (( LOAD[i] < LOAD[k] )) && k=$i; done
		SHARD_OF[$id]=$k LOAD[k]=$(( LOAD[k] + ${line% *} ))
	done < <(for id in ${J_ID[@]+"${J_ID[@]}"}; do [[ -v SHARD_OF[$id] || ! $id =~ $NO_PRELOAD_JOBS ]] || { weight_of "$id"; echo "$WEIGHT $id"; }; done | sort -s -k1,1nr)

	while read -r line; do
		id=${line#* }; k=0
		for (( i = 1; i < pool; i++ )); do (( LOAD[i] < LOAD[k] )) && k=$i; done
		SHARD_OF[$id]=$k LOAD[k]=$(( LOAD[k] + ${line% *} ))
	done < <(for id in ${J_ID[@]+"${J_ID[@]}"}; do [[ -v SHARD_OF[$id] ]] || { weight_of "$id"; echo "$WEIGHT $id"; }; done | sort -s -k1,1nr)
}
spread_jobs() {
	local re=$1 line id k i
	local -a NHEAVY=()
	for (( k = 0; k < pool; k++ )); do NHEAVY[k]=0; done
	for id in "${!SHARD_OF[@]}"; do
		[[ $id =~ $re && ! -v J_AFTER[$id] ]] || continue
		k=${SHARD_OF[$id]}
		NHEAVY[k]=$(( NHEAVY[k] + 1 ))
	done

	while read -r line; do
		id=${line#* }; k=0
		for (( i = 1; i < pool; i++ )); do (( NHEAVY[i] < NHEAVY[k] || (NHEAVY[i] == NHEAVY[k] && LOAD[i] < LOAD[k]) )) && k=$i; done
		SHARD_OF[$id]=$k LOAD[k]=$(( LOAD[k] + ${line% *} )) NHEAVY[k]=$(( NHEAVY[k] + 1 ))
	done < <(for id in ${J_ID[@]+"${J_ID[@]}"}; do [[ -v SHARD_OF[$id] || ! $id =~ $re ]] || { weight_of "$id"; echo "$WEIGHT $id"; }; done | sort -s -k1,1nr)
}
# heaviest_first: J_ID by weight, ties in queue order
heaviest_first() {
	local id
	mapfile -t J_ID < <(for id in ${J_ID[@]+"${J_ID[@]}"}; do weight_of "$id"; echo "$WEIGHT $id"; done | sort -s -k1,1nr | cut -d' ' -f2)
}
heaviest_first
# --plan with SIFT_CI_SHARD=all/N: the plans of the N shards in one run, each line prefixed with the number of its shard (--selftest asks for them all)
if [[ -n $PLAN && ${SIFT_CI_SHARD:-} =~ ^all/([0-9]+)$ ]]; then
	NSHARDS=${BASH_REMATCH[1]}
	shard_loads "$NSHARDS"
	for id in ${J_ID[@]+"${J_ID[@]}"}; do
		where=pool; [[ -v J_AFTER[$id] ]] && where=after
		k=$(( SHARD_OF[$id] + 1 ))
		echo "$k $id ${J_SUITE[$id]} $where ${J_CMD[$id]}"
	done
	exit 0
fi
SHARD=1
if [[ ${SIFT_CI_SHARD:-} =~ ^([0-9]+)/([0-9]+)$ ]]; then
	SHARD=${BASH_REMATCH[1]} NSHARDS=${BASH_REMATCH[2]} KEEP_IDS=() SUITES=()
	(( NSHARDS > 1 )) && shard_loads "$NSHARDS"
	for id in ${J_ID[@]+"${J_ID[@]}"}; do
		(( NSHARDS == 1 || SHARD_OF[$id] == SHARD - 1 )) || continue
		KEEP_IDS+=("$id")
		[[ " ${SUITES[*]-} " == *" ${J_SUITE[$id]} "* ]] || SUITES+=("${J_SUITE[$id]}")
	done
	J_ID=(${KEEP_IDS[@]+"${KEEP_IDS[@]}"})
fi
# --needs: emit all GITHUB_OUTPUT lines for ci-pg-test.yml in a single plan evaluation (replaces 4 separate scripts/ci.sh invocations)
if [[ $PLAN == needs ]]; then
	tc=no hist=no prev='' prev_testing='' slices=() hist_jobs=()
	for id in ${J_ID[@]+"${J_ID[@]}"}; do
		[[ $tc == yes ]] || ! needs_toolchain "$id" || tc=yes
		if needs_git_history "$id"; then
			hist=yes
			hist_jobs+=("$id")
		fi
		if (( PG_MAJOR > 17 )) && [[ $id =~ ^tap-shell-(compat/pg_upgrade/[^[:space:]]+|col/f2/pg_upgrade|col/track/revouch)$ ]]; then
			prev=$((PG_MAJOR - 1))
		fi
		if [[ $id == tap-shell-compat/pg_upgrade/basic || $id == tap-shell-col/f2/pg_upgrade ]]; then
			prev_testing=yes
		fi
		if [[ $id =~ ^tap-shell-compat/old_lib_refusal-[0-9]+$ && ${J_CMD[$id]} =~ SIFT_OLD_LIB_SLICE=([0-9]+/[0-9]+) ]]; then
			slices+=("${BASH_REMATCH[1]}")
		fi
	done
	echo "toolchain=$tc"
	echo "history=$hist"
	[[ -z $prev ]] || echo "previous=$prev"
	[[ -z $prev_testing ]] || echo "previous-testing=$prev_testing"
	echo "old-lib=${slices[*]-}"
	echo "history-jobs=$(printf '%s\n' ${hist_jobs[@]+"${hist_jobs[@]}"} | LC_ALL=C sort | "$REPO/scripts/build/sha256.sh" | cut -c1-12)"
	exit 0
fi
# --toolchain: yes when a job of this shard compiles (the workflow installs the compiler and the headers only then), else no; --history: yes when a job of this shard reads a release tag
# (the workflow fetches the history of the tags only then), else no
if [[ $PLAN == toolchain || $PLAN == history ]]; then
	for id in ${J_ID[@]+"${J_ID[@]}"}; do needs_${PLAN/history/git_history} "$id" && { echo yes; exit 0; }; done
	echo no
	exit 0
fi
# --old-libs: the older libraries the jobs of this shard name for build_old (needs.sh, old_lib_refs), one a line, for the workflow to build before the tests
if [[ $PLAN == old-libs ]]; then
	for id in ${J_ID[@]+"${J_ID[@]}"}; do needs_git_history "$id" && old_lib_refs "$id"; done | LC_ALL=C sort -u
	exit 0
fi
if [[ -n $PLAN ]]; then
	for id in ${J_ID[@]+"${J_ID[@]}"}; do where=pool; [[ -v J_AFTER[$id] ]] && where=after; echo "$id ${J_SUITE[$id]} $where ${J_CMD[$id]}"; done   # no $(...) here: a fork for each of 400 jobs
	exit 0
fi
# a run that selects no job would build, run the harness and exit 0 with no test run (a shard may be empty and still builds)
(( ${#J_ID[@]} || ${NSHARDS:-1} > 1 )) || { echo "ci: no test job selected (SIFT_CI_JOBS='${SIFT_CI_JOBS:-}' SIFT_CI_AFFECTED='${SIFT_CI_AFFECTED:-}')" >&2; exit 1; }
