# shellcheck shell=bash
# The job queue: job(), the helpers that queue a family of jobs, the scratch estimate of each job (EST_MB) and the regression batches.
# A job keeps its first place in the queue; SIFT_CI_JOBS and SIFT_CI_AFFECTED filter them as they are queued. Sourced by scripts/ci.sh; not a script of its own.
# ---------- the jobs ----------
# job ID SUITE CLUSTER CMD...: queued in the order of the calls, so the longest come first (a job queued twice keeps its first
# place). CLUSTER=1 uses the cluster of the lane (the job names its own databases); the others get a directory of their own and
# the port block of the lane.
# J_AFTER jobs run outside the pool on the last shard, or on the specified K/N shard when the run has N shards.
declare -A J_SUITE J_CLUSTER J_CMD J_AFTER
J_ID=() SUITES=()
skipped() { [[ -n ${SIFT_CI_SKIP:-} && $1 =~ $SIFT_CI_SKIP ]] || { [[ $FORMAT == 1 ]] && format1_skips "$1"; }; }
# harness_checks: the checks shard 1 runs beside the lanes, less those SIFT_CI_SKIP names (SIFT_CI_NO_HARNESS: the workflow's `lint` job runs them)
harness_checks() { (( SHARD > 1 )) || [[ -n ${SIFT_CI_NO_HARNESS:-} ]] || for h in lint span-test; do skipped "$h" || echo "$h"; done; }
# kept ID: whether the filters of the run keep the job (SIFT_CI_JOBS, SIFT_CI_AFFECTED, skipped); a family of batches asks it for the name of the family
kept() {
	[[ -z ${SIFT_CI_JOBS:-} || $1 =~ $SIFT_CI_JOBS ]] || return 1
	[[ $1 == installcheck-batch* || $1 =~ ${SIFT_CI_AFFECTED:-.} ]] || return 1   # affected: the batches are cut from the tests that match (installcheck_batches)
	! skipped "$1"
}
job() { ! kept "$1" || queue "$@"; }
# queue ID SUITE CLUSTER CMD...: the job, past the filters (a job keeps its first place in the queue)
queue() {
	local id=$1
	[[ ! -v J_SUITE[$id] ]] || return 0
	J_ID+=("$id")
	J_SUITE[$id]=$2 J_CLUSTER[$id]=$3
	[[ " ${SUITES[*]-} " == *" $2 "* ]] || SUITES+=("$2")
	shift 3
	printf -v "J_CMD[$id]" '%q ' "$@"
}
# flavor_job ID SUITE CMD...: a job that installs a library flavor of its own (scripts/pgtest.sh install: hardened, release). On PostgreSQL
# 18 the install is staged under the job's root and it runs in the pool. Before 18 it overwrites the server's own library, which the
# workers of the lanes load, and the lanes would test the wrong flavor or fail to load it: it runs after the pool (--selftest checks the plan)
flavor_job() {
	job "$1" "$2" 0 "${@:3}"
	(( PG_MAJOR >= 18 )) || [[ ! -v J_SUITE[$1] ]] || J_AFTER[$1]=last
}
named() { local n; for n in "$@"; do echo "$n"; done; }
# rest DIR SUFFIX NAME...: the files test/DIR/**/*SUFFIX that are not named, so that a new test is queued without editing the lists
rest() {
	local n
	for n in $(tests "$1" "$2"); do [[ " ${*:3} " == *" $n "* ]] || echo "$n"; done
}
# The scratch a job needs, in MB (scripts/ci/scratch.tsv, measured by the runs). A job that is not in it counts JOB_MB.
declare -A EST_MB=()
while IFS=$'\t' read -r job mb; do [[ $job == '#'* || -z $job ]] || EST_MB[$job]=$mb; done <"$REPO/scripts/ci/scratch.tsv"
JOB_MB=100

# build_checks: the two checks of the build tree. A shard that installs a staged root (SIFT_PREBUILT_ROOT, scripts/ci/build.sh) has no objects and no headers to run them on: the job
# reports what the build stage recorded for them
build_checks() {
	if [[ -n ${SIFT_PREBUILT_ROOT:-} ]]; then
		job isa-baseline isa-baseline 0 "$S/ci/build.sh" --check isa-baseline
		job tools-build tools-build 0 "$S/ci/build.sh" --check tools-build
	else
		job isa-baseline isa-baseline 0 "$S/build/isa.sh"
		job tools-build tools-build 0 "$S/check/tools-build.sh"
	fi
	format_checks
}
# The format compatibility tiers (the v5 formats stay readable and writable beside the default 2.0; the build refuses nothing of Format 1):
#   1. every regression test runs on the default format (2.0): installcheck-*;
#   2. compat_f1_* (test/sql) build Format 1 with SET sift.test_create_format1 = on, a setting of the testing flavour only: scripts/check/test-settings.sh keeps it out of the release
#      library and scripts/check/testing-regress.sh keeps the tests that set it in TESTING_REGRESS (scripts/build/testing-regress/core.mk: compat/f1/%), so release-library-regress never runs them;
#   3. tap-compat/v51_full and the tap-shell upgrade tests of the =compat group (scripts/ci/areas.tsv) upgrade a golden v5 cluster by binary swap, ALTER EXTENSION UPDATE and pg_upgrade;
#   4. format-isolation: no source of one format includes the other's (scripts/check/format-isolation.py, static, no build; queued once the script exists).
format_checks() { [[ ! -x $S/check/format-isolation.py ]] || job format-isolation format-isolation 0 "$S/check/format-isolation.py"; }
# lifecycle_job: PG18 testing Format 2 lifecycle invariant gate (scripts/run/lifecycle.sh).
# Keep independent from normal CI jobs and from fast-gate's DML/DDL lifecycle smoke unless
# every canonical ID from lifecycle.sh --list is queued with identical executed provenance.
lifecycle_job() {
	(( PG_MAJOR == 18 )) && [[ $FORMAT == 2 ]] || return 0
	job lifecycle lifecycle 1 "$S/run/lifecycle.sh"
}
# lifecycle_plan_reusable: succeeds only if the current CI plan queues every canonical ID from
# scripts/run/lifecycle.sh --list with identical PG18 testing F2 serialization, grouping, sanitizer
# and verbosity (normal CI batches SQL, slices isolation, omits PROVE_FLAGS=--verbose on TAP, and
# affected plans may omit jobs, so this returns 1 and retains independent execution).
lifecycle_plan_reusable() {
	(( PG_MAJOR == 18 )) && [[ $FORMAT == 2 && ${SIFT_TESTING-1} == 1 ]] || return 1
	local kind id inv sql_ids=() tap_ids=() iso_ids=() jid cmd
	while IFS=$'\t' read -r kind id inv; do
		case $kind in
			sql) sql_ids+=("$id") ;;
			isolation) iso_ids+=("$id") ;;
			tap) tap_ids+=("$id") ;;
		esac
	done < <("$S/run/lifecycle.sh" --list)
	(( ${#sql_ids[@]} == 4 && ${#iso_ids[@]} == 1 && ${#tap_ids[@]} == 6 )) || return 1
	# Require an exact serialized 4-SQL job (not a mixed installcheck-batch*), exact single-spec
	# isolation job (not --slice), exact verbose serialized 6-TAP job, and sanitizer-matched scaling.
	local sql_want="regress ${sql_ids[*]-}" iso_want="isolation.sh ${iso_ids[*]-}" tap_want="tap ${tap_ids[*]-}"
	local has_sql=0 has_iso=0 has_tap=0 has_scale=0
	for jid in ${J_ID[@]+"${J_ID[@]}"}; do
		[[ $jid != lifecycle ]] || continue
		cmd=${J_CMD[$jid]}
		if [[ $cmd == *"SIFT_REGRESS_JOBS=1"* && $cmd == *"$sql_want"* ]]; then has_sql=1; fi
		if [[ $cmd == *"$iso_want"* && $cmd != *"--slice"* ]]; then has_iso=1; fi
		if [[ $cmd == *"SIFT_TAP_JOBS=1"* && $cmd == *"PROVE_FLAGS=--verbose"* && $cmd == *"$tap_want"* ]]; then has_tap=1; fi
		if [[ $cmd == *"check_scaling_c"* && $cmd == *"cache_eviction"* && $cmd == *"--negative-test"* ]]; then has_scale=1; fi
	done
	(( has_sql && has_iso && has_tap && has_scale ))
}
tap_perl() { local f; for f in "$@"; do job "tap-$f" tap 0 "$S/run/tap.sh" "t/$f.pl"; done; }
ISOLATION_SLICES=4
isolation_slices() { local k; for (( k = 1; k <= ISOLATION_SLICES; k++ )); do job "isolation-$k" isolation 1 "$S/run/isolation.sh" --slice "$k/$ISOLATION_SLICES"; done; }
# A shell test that says `# tap: pooled` (test/t/lib/common.bash: SIFT_POOLED_CLUSTER) runs in a database of the lane's cluster, not in a server of its own
declare -A POOLED_TAP=()
while IFS= read -r f; do f=${f#"$REPO/test/t/"}; POOLED_TAP[${f%.sh}]=1; done < <(grep -rlx --include='*.sh' '# tap: pooled' "$REPO/test/t")
tap_shell() {
	local f mode
	for f in "$@"; do
		if [[ $f == col/merge/flat_memory ]]; then
			skipped "tap-shell-$f" && continue
			for mode in plain cut disjoint; do
				skipped "tap-shell-$f-$mode" && continue
				kept "tap-shell-$f" || kept "tap-shell-$f-$mode" || continue
				queue "tap-shell-$f-$mode" tap-shell 0 env "SIFT_MERGE_MODE=$mode" "$S/pgtest.sh" tap "$f"
			done
		elif [[ -v POOLED_TAP[$f] ]]; then job "tap-shell-$f" tap-shell 1 env SIFT_POOLED_CLUSTER=1 "$S/pgtest.sh" tap "$f"
		else job "tap-shell-$f" tap-shell 0 "$S/pgtest.sh" tap "$f"; fi
	done
}
installcheck() {
	local t
	for t in "$@"; do
		if regress_isolated "$t"; then job "installcheck-$t" installcheck 0 "$S/pgtest.sh" run "$t"
		else job "installcheck-$t" installcheck 1 "$S/pgtest.sh" regress "$t"; fi
	done
}
# The regression tests are cut in two buckets. Solo (regress_solo): a job of its own, a test that changes what the cluster holds beyond its database (the roles, the
# extension recreated under its own name) and the slow ones (SLOW_REGRESS, queued by the plan before the batches). Batched: everything else, in jobs of about
# REGRESS_BATCH_SECS of the measured seconds of their tests (scripts/ci/regress-times.tsv; REGRESS_TEST_SECS for a test it does not know), packed longest test first into the lightest
# batch, so no batch is a straggler of its alphabet. Each job is one pg_regress run in one database with the leak and leftover checks of the batch (scripts/pgtest.sh regress; a
# failure is cut in halves to name the test). A VACUUM, a sift_table or a sift_col index is no reason to run alone: the clusters have no autovacuum, a test ends its backends
# before the next one starts, and what a test leaves behind is a failure the run names. The tests do not run side by side in one pg_regress schedule: each creates the
# extension, which one database holds once, and they share the names of their tables; the lanes of the pool run the batches side by side, each in a database of its own.
# installcheck_batches TEST...: the solo tests as jobs, the others packed in batches (regress_pack); W_PLAN holds the lane seconds each batch is expected to take
installcheck_batches() {
	local i=0 t load names b sel=() batch_multiple=1
	for t in "$@"; do
		[[ installcheck-$t =~ ${SIFT_CI_AFFECTED:-.} ]] || continue
		! skipped "installcheck-$t" || continue
		[[ -z ${SIFT_CI_ASSERT:-} || ! installcheck-$t =~ $ASSERT_SKIP ]] || continue
		if regress_solo "$t"; then installcheck "$t"; else sel+=("$t"); fi
	done
	(( ${#sel[@]} )) || return 0
	if [[ $FORMAT == 1 && -n ${SIFT_CI_ASSERT:-} && ${SIFT_CI_SHARD:-} =~ /([1-9][0-9]*)$ ]]; then
		batch_multiple=${BASH_REMATCH[1]}
	fi
	while read -r load names; do
		read -ra b <<<"$names"
		job "installcheck-batch$((++i))" installcheck 1 "$S/pgtest.sh" regress ${b[@]+"${b[@]}"}
		batch_weight "$load"; W_PLAN[installcheck-batch$i]=$BATCH_W
		EST_MB[installcheck-batch$i]=${EST_MB[installcheck-batch$i]:-$BATCH_MB}
	done < <(REGRESS_BATCH_MULTIPLE=$batch_multiple regress_pack ${sel[@]+"${sel[@]}"})
}
