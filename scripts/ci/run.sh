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
step build build env ${PREBUILT:+SIFT_PREBUILT_ROOT="$PREBUILT"} "$S/pgtest.sh" install || { cat "$LOG/build.log"; failed=1; exit 1; }
if [[ " ${J_ID[*]-} " =~ " "(installcheck-|regress-batch|release-library-regress) ]]; then
	step smoke smoke env SIFT_FORMAT=2 "$S/pgtest.sh" smoke || { cat "$LOG/smoke.log"; failed=1; exit 1; }
fi
step simd-level simd-level "$S/build/simd-level.sh" || cat "$LOG/simd-level.log"
# the 8-page flavour (scripts/run/scaling-gate.sh) is a second full build of the library, 1.1 trillion instructions: built once here, beside the lanes (the build stage of the workflow stages it,
# SIFT_SB_DIR), not inside the first test that asks for it; a test that starts before it is done waits for it on the lock of scaling-gate.sh
if (( PG_MAJOR >= 18 )); then
	for f in $(grep -rl --include='*.sh' 'scaling-gate\.sh' "$REPO/test/t"); do
		f=${f#"$REPO/test/t/"}
		[[ " ${J_ID[*]-} " == *" tap-shell-${f%.sh} "* ]] || continue
		step sb-flavour sb-flavour "$S/run/scaling-gate.sh" build &
		sbflavour=$!
		break
	done
fi

pool_lanes
pids=()
for (( n = 1; n <= LANES; n++ )); do
	( lane "$n" ) &
	pids+=($!)
done
wait ${pids[@]+"${pids[@]}"} ${lint:-} ${spantest:-}
[[ -z ${sbflavour:-} ]] || wait "$sbflavour" || { cat "$LOG/sb-flavour.log"; failed=1; }
# exclusive jobs run after the lane clusters have stopped
for id in ${J_ID[@]+"${J_ID[@]}"}; do [[ -v J_AFTER[$id] ]] || continue; if run_job "$id"; then tidy "$id"; else shed "$id"; fi; done
step leakcheck leakcheck "$S/mem/leakcheck.sh" scan "$BASE"
# reports and uploads, never fails the run: the memory slope tests are the gates
[[ -z ${SIFT_MEMCENSUS:-} ]] || step mem-report mem-report bash -c 'python3 -I "$0/mem/report.py" report "$1" ${SIFT_MEMREPORT_BASELINE:+--baseline "$SIFT_MEMREPORT_BASELINE"} --out "$1/report.md" --json "$1/report.json" || true' "$S" "$SIFT_MEMCENSUS_DIR"
