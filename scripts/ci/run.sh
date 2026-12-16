# shellcheck shell=bash
# The run itself: the build, the harness checks of shard 1, the lanes of the pool, the jobs after it, and the leak gate.
# Sourced by scripts/ci.sh; not a script of its own.
# ---------- build, the pool, the leak gate ----------
# SIFT_MEMCENSUS (src/core/memcensus.c): the servers of every lane and TAP node write SIFTMEM lines, leakcheck.sh harvests them into SIFT_MEMCENSUS_DIR and the last step ranks them
[[ -z ${SIFT_MEMCENSUS:-} ]] || export SIFT_MEMCENSUS_DIR=${SIFT_MEMCENSUS_DIR:-$BASE/memcensus} SIFT_MEMCENSUS_LABEL=${SIFT_MEMCENSUS_LABEL:-ci}
LANE=main
export SIFT_TMP=$BASE/main SIFT_PORT=$BASE_PORT
mkdir -p "$SIFT_TMP"
mapfile -t HARNESS < <(harness_checks)
[[ " ${HARNESS[*]-} " != *" lint "* ]] || { step lint lint "$S/lint.sh" & lint=$!; }
[[ " ${HARNESS[*]-} " != *" span-test "* ]] ||
	{ step span-test span-test bash -c 'make -s -C "$0/sqlite" B="$SIFT_TMP/span" span-test span-test-asan' "$REPO" & spantest=$!; }
# the second is the node PostgreSQL::Test::Cluster makes, with the environment its test utilities set (untranslated messages)
"$S/pgtest.sh" initdb-template "$SIFT_INITDB_TEMPLATE" || { failed=1; exit 1; }
env -u LANGUAGE -u LC_ALL LC_MESSAGES=C initdb --no-sync -D "$INITDB_TEMPLATE" -A trust >/dev/null || { failed=1; exit 1; }
build_step() {
	local name=$1
	shift
	step "$name" "$name" "$@" || { cat "$LOG/$name.log"; failed=1; exit 1; }
}
build_step build env ${PREBUILT:+SIFT_PREBUILT_ROOT="$PREBUILT"} "$S/pgtest.sh" install
if (( SHARD == 1 )) && [[ -z ${PREBUILT:-} || ($FORMAT == 2 && -z ${SIFT_CI_ASSERT:-}) ]] && [[ " ${J_ID[*]-} " =~ " "(installcheck-|regress-batch|release-library-regress) ]]; then
	build_step smoke env SIFT_FORMAT=2 "$S/pgtest.sh" smoke
fi
step simd-level simd-level "$S/build/simd-level.sh" || cat "$LOG/simd-level.log"
# Build dependencies before the pool so TAP wall budgets cover only the tests.
if (( PG_MAJOR >= 18 )); then
	declare -A uses_sb=()
	while IFS= read -r f; do uses_sb[$f]=1; done < <(code_files 'scaling-gate\.sh')
	for id in ${J_ID[@]+"${J_ID[@]}"}; do
		[[ $id == tap-shell-* ]] && tap_uses "$id" uses_sb || continue
		build_step sb-flavour "$S/run/scaling-gate.sh" build
		break
	done
	if [[ " ${J_ID[*]-} " == *" tap-shell-col/f2/pg_upgrade "* && -z ${SIFT_PREBUILT_OLD_ROOT:-} ]]; then
		build_step upgrade-build env SIFT_REPO="$REPO" "$REPO/test/t/col/f2/pg_upgrade.sh" --build-old "$BASE/oldroot"
		export SIFT_PREBUILT_OLD_ROOT=$BASE/oldroot
	fi
	if [[ " ${J_ID[*]-} " == *" release-library-regress "* && -z ${SIFT_PREBUILT_RELEASE:-} ]]; then
		build_step release-build env -u SIFT_BUILD_DIR SIFT_TMP="$BASE/release" SIFT_STAGE=1 "$S/release/library.sh" --build
		export SIFT_PREBUILT_RELEASE=$BASE/release/run/root
		rm -rf "$BASE/release/src" "$BASE/release/run/build"
	fi
fi

pool_lanes
pids=()
for (( n = 1; n <= LANES; n++ )); do
	( lane "$n" ) &
	pids+=($!)
done
wait ${pids[@]+"${pids[@]}"} ${lint:-} ${spantest:-}
# exclusive jobs run after the lane clusters have stopped
for id in ${J_ID[@]+"${J_ID[@]}"}; do [[ -v J_AFTER[$id] ]] || continue; if run_job "$id"; then tidy "$id"; else shed "$id"; fi; done
step leakcheck leakcheck "$S/mem/leakcheck.sh" scan "$BASE"
# reports and uploads, never fails the run: the memory slope tests are the gates
[[ -z ${SIFT_MEMCENSUS:-} ]] || step mem-report mem-report bash -c 'python3 -I "$0/mem/report.py" report "$1" ${SIFT_MEMREPORT_BASELINE:+--baseline "$SIFT_MEMREPORT_BASELINE"} --out "$1/report.md" --json "$1/report.json" || true' "$S" "$SIFT_MEMCENSUS_DIR"
