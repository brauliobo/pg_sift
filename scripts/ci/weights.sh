# shellcheck shell=bash
# The constants of the plan that other parts read: the release-library smoke list and the job weights that cut the shards.
# weight_of sets WEIGHT from scripts/ci/weights-*.tsv. Sourced by scripts/ci.sh; not a script of its own.
STOCK_SMOKE="agg/plan/lateral_parallel agg/connect_dim_cache bm25/sift_basic bm25/count_scan bm25/filter/pushdown_gate bm25/rank/score_shapes col/delta_scoped table/basic bm25/edge_ddl bm25/ops_info"   # see release_library_tests
# SLOW_REGRESS: regression tests that run in jobs of their own. scripts/check/test-budget.sh keeps the list from growing.
SLOW_REGRESS="agg/parent_child agg/parallel_2stage_robust table/f2/col_delta
	col/preagg/elem table/writepath col/array/elems table/preagg/calendar agg/group/stream bm25/facets bm25/filter/pushdown bm25/index/build_postings"
JOB_WEIGHT_DEFAULT=10
REGRESS_BATCH_SECS=50 REGRESS_TEST_SECS=1
# a regression batch (about 32 tests in one database) peaks at 650 MB (the median of the 34 batches the quick shards of ci/6.0-rc3 measured), 6.5 times JOB_MB of scripts/ci/jobs.sh: the
# batches are cut anew by every plan, so the row of a batch that no run has measured is this, not JOB_MB; scripts/pgtest.sh regress runs as many batches at once as free memory holds of it
BATCH_MB=650
declare -A REGRESS_SECS=()
while IFS=$'\t' read -r t s; do [[ $t == '#'* || -z $t ]] || REGRESS_SECS[$t]=$s; done <"$REPO/scripts/ci/regress-times.tsv"
if [[ -n ${SIFT_CI_ASSERT:-} ]]; then
	while IFS=$'\t' read -r t s; do [[ $t == '#'* || -z $t ]] || REGRESS_SECS[$t]=$s; done <"$REPO/scripts/ci/regress-times-cassert.tsv"
fi
# Fresh cluster: exact reservations/refusal counts, or unpinned cluster-wide xid horizon for quarantine maturity / compaction promotion layout.
regress_isolated() { [[ $1 == @(col/f2/derived_scale_bounds|col/f2/maint_noop_clean_buffers|col/f2/update_fanout) ]]; }
regress_solo() { [[ $1 == @(core/roles/*|core/ext_recreate) ]] || regress_isolated "$1"; }
# Tests that assert non-preloaded server state (no pg_sift in shared_preload_libraries: VM off, no custom RMGR, preload hints/health).
# Packed into installcheck-batch-nopreload* and pinned to odd (non-preloaded) shards in scripts/ci/shards.sh.
regress_no_preload() {
	[[ $1 == @(col/f2/diag_inspect_maint_health|col/f2/meta_marks_suite|compat/upgrade/path|core/f2/manifest_error_unwind|core/install_preload_hint|table/f2/delta_maintenance|table/f2/lock_escalation|table/f2/parity|table/f2/vm_orphan_no_preload|table/limits) ]]
}
# regress_pack TEST...: one line "SECONDS TEST..." for each batch, the heaviest first: the tests by measured seconds, longest first, each into the lightest of the batches that
# the total seconds need (the longest-processing-time rule), the names of a batch in alphabetical order
regress_pack() {
	local t
	for t in "$@"; do printf '%s\t%s\n' "${REGRESS_SECS[$t]:-$REGRESS_TEST_SECS}" "$t"; done | sort -t$'\t' -k1,1nr -k2,2 |
		awk -F'\t' -v cap="$REGRESS_BATCH_SECS" -v multiple="${REGRESS_BATCH_MULTIPLE:-1}" '
			{ sec[NR] = $1; name[NR] = $2; total += $1 }
			END {
				bins = int(total / cap); if (bins * cap < total) bins++; if (bins < 1) bins = 1
				bins = int((bins + multiple - 1) / multiple) * multiple
				for (i = 1; i <= NR; i++) {
					b = 1; for (j = 2; j <= bins; j++) if (load[j] < load[b]) b = j
					load[b] += sec[i]; of[i] = b
				}
				for (i = 1; i <= NR; i++) printf "%d\t%.1f\t%s\n", of[i], load[of[i]], name[i]
			}' | sort -t$'\t' -k1,1n -k3,3 |
		awk -F'\t' '$1 != b { if (NR > 1) print line; b = $1; line = $2 " " } { line = line $3 " " } END { if (NR) print line }' | sort -t' ' -k1,1nr
}
# regress_part_secs PARTS TEST...: the batch size that cuts the measured seconds of the tests in PARTS batches
regress_part_secs() {
	local t n=$1
	for t in "${@:2}"; do echo "${REGRESS_SECS[$t]:-$REGRESS_TEST_SECS}"; done | awk -v n="$n" '{ total += $1 } END { printf "%d", total / n + 1 }'
}
REGRESS_SETUP_SECS=0.1    # the seconds the runner spends around each test: its database, the start of pg_regress, the check for leftovers
REGRESS_BATCH_OVERHEAD=2   # the seconds a batch spends outside its tests: the database, the leak and leftover checks (scripts/pgtest.sh regress)
declare -A W_PLAN=()   # weights set by the plan, including regression batches packed from measured test times
# the lanes of the fast gate with assertions, each a job of the pool with a server of its own, and their measured seconds (lane 5 runs regression tests, which are the batches of these shards)
ASSERT_GATE_LANES=([1]=73 [2]=66 [3]=116 [4]=112 [6]=76 [7]=91 [8]=87 [9]=76 [10]=72)
for lane in "${!ASSERT_GATE_LANES[@]}"; do W_PLAN[fast-gate-assert-$lane]=${ASSERT_GATE_LANES[lane]}; done
# Locally (no staged prebuilt root), tools-build and isa-baseline compile/scan instead of checking a prebuilt stamp: schedule them early so they do not form a single-lane tail.
if [[ -z ${SIFT_PREBUILT_ROOT:-} ]]; then W_PLAN[tools-build]=35 W_PLAN[isa-baseline]=8; fi
# batch_weight LOAD: sets BATCH_W to LOAD (one decimal, regress_pack) plus the overhead, rounded half up; no fork for each of the 50 batches of a plan
batch_weight() { BATCH_W=$(( ${1%.*} + REGRESS_BATCH_OVERHEAD + (${1#*.} >= 5) )); }
# batch_weights: W_PLAN of the batches of the plan with no filter (the regression tests that are no job of their own), for the checks that weigh a plan they did not make
batch_weights() {
	local i=0 t load slow sel=() nopre=()
	slow=($SLOW_REGRESS)
	for t in $(tests sql .sql); do
		if [[ " ${slow[*]-} " == *" $t "* ]] || regress_solo "$t"; then continue; fi
		if regress_no_preload "$t"; then nopre+=("$t"); else sel+=("$t"); fi
	done
	while read -r load _; do batch_weight "$load"; W_PLAN[installcheck-batch$((++i))]=$BATCH_W; done < <(regress_pack ${sel[@]+"${sel[@]}"})
	if (( ${#nopre[@]} )); then
		i=0
		while read -r load _; do batch_weight "$load"; W_PLAN[installcheck-batch-nopreload$((++i))]=$BATCH_W; done < <(regress_pack ${nopre[@]+"${nopre[@]}"})
	fi
}
AFTER_LANES=4   # the lanes of a hosted runner: a job that runs after the pool runs alone, so each second of it costs this many lane seconds of the shard
# the shards are cut by the lane seconds each job took on its PostgreSQL major in a hosted run (scripts/ci/times.py --weights, the run is named in the header of the file; the other jobs
# weigh JOB_WEIGHT_DEFAULT): scripts/ci/weights-quick.tsv. Each line is: job, seconds on 17, on 18, on 19 and on arm64.
source "$REPO/scripts/lib/fragments.sh"
declare -A W_17 W_18 W_19 W_ARM
while IFS=$'\t' read -r job a17 a18 a19 aarm; do
	[[ $job == '#'* ]] || { W_17[$job]=$a17; W_18[$job]=$a18; W_19[$job]=${a19:-$a18}; W_ARM[$job]=${aarm:-$a18}; }
done < <(frag_cat "$REPO/scripts/ci/weights-quick.tsv")
# weight_of JOB [FLAVOUR]: sets WEIGHT to the weight in seconds of a lane (no subshell: the shard checks ask for it a million times); FLAVOUR (17, 18, 19, arm; else the one of this runner,
# FLAVOUR of config.sh) picks the column
weight_of() {
	local fl=${2:-${FLAVOUR:-${PG_MAJOR:-18}}}
	[[ $fl == @(17|19|arm) ]] || fl=18
	local -n tier_w=W_${fl^^}
	[[ ! -v W_PLAN[$1] ]] || { WEIGHT=${W_PLAN[$1]}; return; }
	[[ $1 != installcheck-batch* ]] || { [[ -v W_PLAN[installcheck-batch1] ]] || batch_weights; WEIGHT=${W_PLAN[$1]:-$JOB_WEIGHT_DEFAULT}; return; }
	[[ $1 != installcheck-* || ! -v REGRESS_SECS[${1#installcheck-}] ||
		( -v tier_w[$1] && -z ${SIFT_CI_ASSERT:-} ) ]] || { batch_weight "${REGRESS_SECS[${1#installcheck-}]}"; WEIGHT=$BATCH_W; return; }   # a solo test no hosted run weighed
	WEIGHT=${tier_w[$1]:-$JOB_WEIGHT_DEFAULT}
}
