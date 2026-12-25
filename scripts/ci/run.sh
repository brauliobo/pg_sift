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
"$S/pgtest.sh" initdb-template "$SIFT_INITDB_TEMPLATE" & init_shell=$!
env -u LANGUAGE -u LC_ALL LC_MESSAGES=C initdb --no-sync -D "$INITDB_TEMPLATE" -A trust >/dev/null & init_perl=$!
build_step() {
	local name=$1
	shift
	step "$name" "$name" "$@" || { cat "$LOG/$name.log"; failed=1; exit 1; }
}
build_step build env ${PREBUILT:+SIFT_PREBUILT_ROOT="$PREBUILT"} "$S/pgtest.sh" install
wait "$init_shell" && wait "$init_perl" || { failed=1; exit 1; }
# Run smoke, simd-level, and any flavor/upgrade pre-builds in parallel before the pool starts so TAP wall budgets cover only the tests.
prep_pids=() prep_names=()
need_upgrade_build=0 need_release_build=0
prep_bg() {
	local name=$1
	shift
	step "$name" "$name" "$@" &
	prep_pids+=($!)
	prep_names+=("$name")
}
if (( SHARD == 1 )) && [[ -z ${PREBUILT:-} || ($FORMAT == 2 && -z ${SIFT_CI_ASSERT:-}) ]] && [[ " ${J_ID[*]-} " =~ " "(installcheck-|regress-batch|release-library-regress) ]]; then
	prep_bg smoke env SIFT_FORMAT=2 "$S/pgtest.sh" smoke
fi
{ step simd-level simd-level "$S/build/simd-level.sh" || cat "$LOG/simd-level.log"; } & simd_pid=$!
if (( PG_MAJOR >= 18 )); then
	declare -A uses_sb=()
	while IFS= read -r f; do uses_sb[$f]=1; done < <(code_files 'scaling-gate\.sh')
	for id in ${J_ID[@]+"${J_ID[@]}"}; do
		[[ $id == tap-shell-* ]] && tap_uses "$id" uses_sb || continue
		mkdir -p "$BASE/sb-flavour"
		prep_bg sb-flavour env SIFT_TMP="$BASE/sb-flavour" "$S/run/scaling-gate.sh" build
		break
	done
	if [[ " ${J_ID[*]-} " == *" tap-shell-col/f2/pg_upgrade "* && -z ${SIFT_PREBUILT_OLD_ROOT:-} ]]; then
		need_upgrade_build=1
		mkdir -p "$BASE/upgrade-build"
		prep_bg upgrade-build env SIFT_REPO="$REPO" SIFT_TMP="$BASE/upgrade-build" "$REPO/test/t/col/f2/pg_upgrade.sh" --build-old "$BASE/oldroot"
	fi
	if [[ " ${J_ID[*]-} " == *" release-library-regress "* && -z ${SIFT_PREBUILT_RELEASE:-} ]]; then
		need_release_build=1
		prep_bg release-build env -u SIFT_BUILD_DIR SIFT_TMP="$BASE/release" SIFT_STAGE=1 "$S/release/library.sh" --build
	fi
fi
prep_bad=0
for i in "${!prep_pids[@]}"; do
	if ! wait "${prep_pids[i]}"; then
		cat "$LOG/${prep_names[i]}.log"
		prep_bad=1
	fi
done
wait "$simd_pid" || true
rm -rf "$BASE/sb-flavour" "$BASE/upgrade-build"
(( prep_bad == 0 )) || { failed=1; exit 1; }
if (( need_upgrade_build )); then export SIFT_PREBUILT_OLD_ROOT=$BASE/oldroot; fi
if (( need_release_build )); then
	export SIFT_PREBUILT_RELEASE=$BASE/release/run/root
	rm -rf "$BASE/release/src" "$BASE/release/run/build"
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
