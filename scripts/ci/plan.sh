# shellcheck shell=bash
# The plan of the quick tier: which jobs are queued, in the order of the pool, and which run after it.
# Edit here to add a job; --plan prints it and the selftest checks it. Sourced by scripts/ci.sh; not a script of its own.
# sessions of a differential test: its parallel stages start 3 workers each and a cluster allows 8, the mutants run on the reference only
DIFF_JOBS=$(( LANES > 1 ? 2 : 1 )) MUTANT_JOBS=$(( LANES > 1 ? 4 : 1 ))
# by measured time, the long jobs of each kind first (SLOW_REGRESS: scripts/ci/weights.sh)
SLOW_PERL="bm25/crash bm25/wal_consistency"
SLOW_SHELL="agg/viability_gate core/leakcheck_gate bm25/store/crash core/replication bm25/store/replica bm25/index/build_crash bm25/store/concurrency col/wbuf/crash"
# the memory slope gate of the quick tier in SLOPE_SHARDS jobs, each the cases whose crc32 of the name falls in its shard (the slope of a case does not depend on the others)
SLOPE_SHARDS=4
# the fault matrix of the quick tier is a smoke: the quick rows of the operations that publish the most (FAULT_SMOKE, a regex of the rows of test/t/fault/matrix.tsv) and the standby
# matrix of four of them (two of Format 2). The whole matrix, on every operation and with a standby on every family, runs on demand: a dispatch with only='^tap-shell-fault/matrix$' (SIFT_CI_JOBS names it below)
FAULT_SMOKE='^(col_build|col_promote|vacuum|tbl_seal)\.|^(bm25_promote|scope_promote|col_cic|col_merge|reindex_col_c|tbl_copy)\.(b1\.terminate|ak\.immediate)$|^f2_[a-z_]+\.gate-f2[a-z]+\.terminate$' FAULT_SMOKE_STANDBY='^(col_promote|vacuum|f2_compact|f2_col_delta)$'
# a Format 1.0 run has no row of the Format 2.0 fault matrix (the rows f2_*)
[[ $FORMAT == 2 ]] || { FAULT_SMOKE=${FAULT_SMOKE%|^f2_*}; FAULT_SMOKE_STANDBY='^(col_promote|vacuum)$'; }
fault_smoke() {
	local k
	for k in 1 2; do
		job "tap-shell-fault/matrix-smoke-$k" tap-shell 0 env "SIFT_FAULT_ONLY=$FAULT_SMOKE" "SIFT_FAULT_SLICE=$k/2" "$S/pgtest.sh" tap fault/matrix
	done
	job tap-shell-fault/matrix_standby-smoke tap-shell 0 env "SIFT_FAULT_ONLY=$FAULT_SMOKE_STANDBY" "$S/pgtest.sh" tap fault/matrix_standby
}
slope_shards() { local k; for (( k = 1; k <= SLOPE_SHARDS; k++ )); do job "tap-shell-mem/slope-$k" tap-shell 0 env "MEM_SLOPE_SHARD=$k/$SLOPE_SHARDS" "$S/pgtest.sh" tap mem/slope; done; }
# the released libraries of old_lib_refusal in OLD_LIB_SLICES jobs, each the checks of its share of them: a cold cache builds a share in the budget of one job, not all of them
OLD_LIB_SLICES=4
old_lib_slices() {
	local k
	for (( k = 1; k <= OLD_LIB_SLICES; k++ )); do
		job "tap-shell-compat/old_lib_refusal-$k" tap-shell 0 env "SIFT_OLD_LIB_SLICE=$k/$OLD_LIB_SLICES" "$S/pgtest.sh" tap compat/old_lib_refusal
	done
}
# scripts/fast-gate.sh on each library: the release library the user installs (the staged one, PostgreSQL 18), Format 1 beside the default 2.0 (the compat-f1 lane: SIFT_CI_JOBS=$COMPAT_F1_JOBS
# also runs the upgrade tests of the v5 formats), and Format 2.0 on a PostgreSQL with assertions (the cassert shards and SIFT_CI_JOBS=assert)
fast_gate_jobs() {
	(( PG_MAJOR >= 18 )) || return 0
	[[ -z ${SIFT_PREBUILT_RELEASE:-} ]] || job fast-gate-release fast-gate 0 "$S/fast-gate.sh" --format release --root "$SIFT_PREBUILT_RELEASE"
	job compat-f1-fast-gate fast-gate 0 "$S/fast-gate.sh" --format f1 --skip-shapes
	if [[ -n ${SIFT_CI_ASSERT:-} || ${SIFT_CI_JOBS:-} == *assert* ]] && ! skipped fast-gate-assert; then
		local id lanes
		for id in fast-gate-assert-a fast-gate-assert-b fast-gate-assert-c; do
			if ! kept "$id"; then kept fast-gate-assert && ! skipped "$id" || continue; fi
			case $id in
				*-a) lanes=1,6,8; W_PLAN[$id]=180; J_AFTER[$id]='1/3 1/2' ;;
				*-b) lanes=2,3,9; W_PLAN[$id]=195; J_AFTER[$id]='2/3 last' ;;
				*-c) lanes=4,7,10; W_PLAN[$id]=190; J_AFTER[$id]='3/3 1/2' ;;
			esac
			queue "$id" fast-gate 0 "$S/fast-gate.sh" --format f2 --assert --lanes "$lanes"
			EST_MB[$id]=800
		done
	fi
	EST_MB[fast-gate-release]=1000
}
# the black-box canaries of scripts/perf/gate.py on the staged release library, a job for each area of scripts/ci/areas.tsv (a change runs the jobs of the areas it is mapped to, the
# core and the build run the smoke set). They need PostgreSQL 18 (extension_control_path) and the staged release library: a local run has none and queues none, `scripts/perf/selector.py --run gate` runs them there
perf_gate_jobs() {
	local area
	(( PG_MAJOR >= 18 )) && [[ -n ${SIFT_PREBUILT_RELEASE:-} ]] || return 0
	for area in star clickbench coexist jsonb table bm25 gpu; do job perf-gate-$area perf-gate 0 python3 -I "$S/perf/gate.py" --area $area --root "$SIFT_PREBUILT_RELEASE"; done
	job perf-gate-smoke perf-gate 0 python3 -I "$S/perf/gate.py" --smoke --root "$SIFT_PREBUILT_RELEASE"
}
# shellcheck disable=SC2046,SC2086  # the names are words
# A job that exercises no code of its own major (the engine of the corpus, the fuzz harnesses, the hardened build of the decoders) runs on PostgreSQL 18 only; the
# builds for arm64 and for an older or newer major run the regression, TAP and pushdown differential tests
once_on_18() { (( PG_MAJOR == 18 )); }
if once_on_18 && [[ $FORMAT == 2 ]]; then job lifecycle lifecycle 1 "$S/run/lifecycle.sh"; fi
# 2500 documents: past 2200 the corpus crosses a superblock boundary (the drop_sb_boundary mutant survives below it); 12 queries and 2 rounds still
# visit every stage, the write buffers, the promotion and the merge
once_on_18 && job difftest difftest 1 "$S/run/difftest.sh" --jobs "$DIFF_JOBS" --docs 2500 --queries 12 --rounds 2 --minimize 1 --min-trials 10
# the regression tests that need no test-only function, against the release library (SIFT_TESTING off). The quick tests only: the slow ones and the ones that need
# the test-only build (TESTING_REGRESS of scripts/build/testing-regress/*.mk; scripts/check/testing-regress.sh keeps a test that calls a sift._test_ function in it) are not run.
# A test gives the same answers on both builds unless it refers to a test-only name (a sift.test_ setting, a sift._test_ function, pg_sift_test) behind a guard, or forces a
# parallel build (max_parallel_maintenance_workers above 0): the release library builds some indexes in one process where the test library keeps the participants
# (build_pays in src/col/f1/build_par.c), so a test that counts the segments of that build says so only on the release library. Those run, with a smoke of STOCK_SMOKE, one test
# or more of each area, which loads and uses the library users get. The deep tier on 18 runs all of them (about 350 tests,
# 760 to 1170 s on one lane in run 40193282663, against about 25 tests); on 17 the smoke is enough
release_library_tests() {
	local t p f pats globs=()
	local -A guarded=() named=()   # guarded: the tests that name a test-only object or force a parallel build, found in one grep; named: the names of the Makefile that are no pattern
	read -ra pats < <(sed -En 's/^TESTING_REGRESS \+?= //p' "$REPO"/scripts/build/testing-regress{.mk,/*.mk} | paste -sd' ' -)
	for p in ${pats[@]+"${pats[@]}"}; do if [[ $p == *%* ]]; then globs+=("${p//%/*}"); else named[$p]=1; fi; done   # one regular expression for all of them is slower to match (4 s of CPU for the plan instead of 0.7)
	while IFS= read -r f; do f=${f#"$REPO/test/sql/"}; guarded[${f%.sql}]=1; done < <(
		grep -rHE --include='*.sql' 'sift\.test_|sift\._test_|pg_sift_test|max_parallel_maintenance_workers (=|TO) [1-9]' "$REPO/test/sql" |
			awk -F: '{ f = $1; $1 = ""; gsub(/sift\.test_create_format1([^a-z0-9_]|$)/, ""); if ($0 ~ /sift\.test_|sift\._test_|pg_sift_test|max_parallel_maintenance_workers (=|TO) [1-9]/) seen[f] = 1 } END { for (f in seen) print f }'
	)
	for t in $(rest sql .sql $SLOW_REGRESS); do
		[[ ! -v named[$t] ]] || continue
		for p in ${globs[@]+"${globs[@]}"}; do [[ $t == $p ]] && continue 2; done
		[[ " $STOCK_SMOKE " == *" $t "* || -v guarded[$t] ]] || continue
		echo "$t"
	done
}
# release_library_jobs: on the staged release root (scripts/ci/build.sh, PostgreSQL 18 and later) the tests are installed, not built, so they are cut like the regression batches into
# RELEASE_BATCHES jobs (release-library-regress-1...) of the same measured seconds, which the lanes run side by side, each on a cluster of its own (one job was 270 to 390 lane seconds
# of a hosted run, the straggler of its shard). Else one job: each batch would copy and build the tree
RELEASE_BATCHES=2 RELEASE_BATCH_OVERHEAD=6   # the overhead: the install of the staged root, the start and stop of the cluster of the batch
release_library_jobs() {
	local i=0 load names tests
	kept release-library-regress || return 0
	if (( PG_MAJOR < 18 )) || [[ -z ${SIFT_PREBUILT_RELEASE:-} ]]; then flavor_job release-library-regress release-library-regress "$S/release/library.sh" $(release_library_tests); return; fi
	tests=$(release_library_tests)
	while read -r load names; do
		queue "release-library-regress-$((++i))" release-library-regress 0 "$S/release/library.sh" $names
		batch_weight "$load"; W_PLAN["release-library-regress-$i"]=$(( BATCH_W + RELEASE_BATCH_OVERHEAD ))
	done < <(REGRESS_BATCH_SECS=$(regress_part_secs $RELEASE_BATCHES $tests) regress_pack $tests)
}
release_library_jobs
tap_perl bm25/wal_consistency   # the biggest in scratch: it starts while the budget is free
installcheck bm25/facets bm25/index/build_postings
# SIFT_QUICK=1 (config.sh) runs a single pass of every fuzzer.
once_on_18 && job scaling-c scaling-c 1 "$S/check/scaling-ops.sh" --quick
once_on_18 && job fuzz fuzz 1 "$S/run/fuzz.sh" ${SIFT_FUZZ_TARGETS:-}
once_on_18 && flavor_job hardened hardened "$S/run/hardened.sh" --quick
once_on_18 && job difftest-nopos difftest-nopos 1 env "INDEX_OPTS=WITH (positions = off)" "$S/run/difftest.sh" --jobs "$DIFF_JOBS" \
	--docs 1000 --queries 12 --rounds 2 --minimize 1 --min-trials 10
# the mutants are checked on the built corpus (round 0): all 8 die there, and the rounds with DML, promotion, merge and REINDEX without a bug are the job difftest
once_on_18 && job difftest-mutants difftest-mutants 1 "$S/run/difftest.sh" --jobs "$MUTANT_JOBS" --engine mutants --docs 3000 --queries 10 --rounds 0 --minimize 0 \
	--mutants "float8_score idf_df_plus1 count_plus drop_high_offset drop_sb_boundary tie_ctid_desc nofold_query topk_short"
job difftest-col difftest-col 1 "$S/run/coldiff.sh" --fixture-rows 1500 --rows 3000 --variants on,on-par --scenarios dml,abort,vacuum,held-lite --scenario-slices 3
job difftest-col-tbl difftest-col-tbl 1 "$S/run/coldiff.sh" --table --suite fixtures --fixture-rows 1500 --variants on,on-par --scenarios dml,abort,vacuum --scenario-slices 3
job difftest-col-selftest difftest-col-selftest 1 "$S/run/coldiff.sh" --selftest --fixture-rows 1200
# each lane at 30000 rows, the size whose bands the plan and the ratios are recorded at. The second pass at 250000 rows (the bands of the ratio that falls with the rows) and the ranking at 250,000 rows
# (6 minutes a lane, and a skip without perf) are not run in CI: scripts/run/plangate.sh --rows 250000 runs them by hand
job coverage coverage 1 "$S/run/coverage.sh" --check --format "$FORMAT_NAME"
job plan-gate plan-gate 1 "$S/run/plangate.sh" --format "$FORMAT_NAME" --lane stock,stock-4t,tuned --runs 0
job plan-gate-table plan-gate-table 1 "$S/run/plangate.sh" --format f2 --table --lane stock,tuned --runs 0
job f2-perf-gate f2-perf-gate 1 env SIFT_POOLED_CLUSTER=1 "$S/run/f2-perf-gate.sh"
perf_gate_jobs
fast_gate_jobs
# two seeds of each fuzzer (and the seeds of its fixed findings: 18 of txn_fuzz, 9, 10 and 34 of its shapes); the ASan run (SANITIZE=1, asan-ubsan of ci-san.yml) runs one seed of each.
# The sift_col seeds run leaderless (parallel_leader_participation = off in the parallel variants: the workers alone read the parts), the table and HAVING seeds with the leader in
fz_seeds=1-2 fz_queries=100 txn_seeds=1-2,18
[[ -z ${SANITIZE:-} ]] || fz_seeds=1 fz_queries=40 txn_seeds=1
once_on_18 && job difftest-fuzz difftest-fuzz 1 python3 "$REPO/test/fuzz/diff/cli.py" --check-variants --seeds $fz_seeds --queries $fz_queries --rows 3000
once_on_18 && job difftest-fuzz-tbl difftest-fuzz 1 python3 "$REPO/test/fuzz/diff/cli.py" --table --check-variants --seeds $fz_seeds --queries $fz_queries --rows 3000 --leader-on
once_on_18 && job difftest-fuzz-having difftest-fuzz 1 python3 "$REPO/test/fuzz/diff/cli.py" --families having --seeds 1-2 --queries 40 --rows 3000 --leader-on
job difftest-txn difftest-txn 1 python3 "$REPO/test/fuzz/txn/cli.py" --seeds $txn_seeds --stop-after 2
job difftest-txn-shapes difftest-txn 1 python3 "$REPO/test/fuzz/txn/cli.py" --shapes --seeds 1-2,9,10,34 --stop-after 2
job difftest-bm25 difftest-bm25 1 python3 "$REPO/test/fuzz/bm25.py" --seeds 1-2 --queries 30 --stop-after 2
job shapes-matrix shapes-matrix 1 python3 "$REPO/test/fuzz/shapes_matrix.py" --tier quick
job shapes-surface shapes-surface 1 python3 "$REPO/test/fuzz/surface_sweep.py" --tier quick
tap_shell core/leakcheck_gate
tap_perl bm25/crash
installcheck bm25/filter/pushdown
job soak soak 1 "$S/run/soak.sh" --duration 15 --rows 20000 --rate 400 --clients 2 --check-every 5
job soak-col soak-col 1 "$S/run/colsoak.sh" --duration 18 --clients 6
tap_perl $(named $SLOW_PERL)
tap_shell $(named $SLOW_SHELL)
# The viability gate measures wall-clock scaling with two database lanes of its own.
[[ ! -v 'J_SUITE[tap-shell-agg/viability_gate]' ]] || J_AFTER['tap-shell-agg/viability_gate']='3/8 3/7 3/6 3/5 3/4 1/3'
installcheck $(named $SLOW_REGRESS)
tap_perl $(rest t .pl $SLOW_PERL)
# The OLTP latency comparison needs the runner to itself while pgbench samples the tails.
tap_shell col/auto_merge/oltp_isolation
[[ ! -v 'J_SUITE[tap-shell-col/auto_merge/oltp_isolation]' ]] || J_AFTER['tap-shell-col/auto_merge/oltp_isolation']='5/8 5/7 5/6 4/5 1/4'
# the scaling gate (a build of the 8-page flavour of the library and 50 s of timings) is a job of the quick tier only when the run was asked for it by the diff: scripts/ci/areas.tsv names its files
if [[ -n ${SIFT_CI_AFFECTED:-} && tap-shell-core/scaling_slope =~ $SIFT_CI_AFFECTED ]]; then tap_shell $(rest t .sh $SLOW_SHELL mem/slope mem/slope_legacy fault/matrix fault/matrix_standby compat/old_lib_refusal); else tap_shell $(rest t .sh $SLOW_SHELL mem/slope mem/slope_legacy fault/matrix fault/matrix_standby compat/old_lib_refusal core/scaling_slope); fi
# The scaling gate checks wall-clock slopes across table sizes and needs the runner to itself.
[[ ! -v 'J_SUITE[tap-shell-core/scaling_slope]' ]] || J_AFTER['tap-shell-core/scaling_slope']='2/8 2/7 2/6 2/5 2/4 2/3'
[[ ! -v 'J_SUITE[tap-shell-core/load_gate]' ]] || J_AFTER['tap-shell-core/load_gate']=last
slope_shards
old_lib_slices
fault_smoke
installcheck_batches $(rest sql .sql $SLOW_REGRESS)
isolation_slices
job isolation-emulated isolation-emulated 1 "$S/run/isolation.sh" --emulate bm25/cic_insert
build_checks
job regress-batch regress-batch 0 "$S/test/regress-batch.sh"
# opt-in lanes on a PostgreSQL built from source (scripts/build/pg-assert.sh, cached outside the repo; docs/SAFETY.md): queued only when
# SIFT_CI_JOBS names them, e.g. `SIFT_CI_JOBS=assert scripts/ci.sh quick`
[[ ${SIFT_CI_JOBS:-} != *assert* ]] || job assert assert 0 "$S/run/assert.sh"
[[ ${SIFT_CI_JOBS:-} != *valgrind* ]] || job valgrind valgrind 0 "$S/mem/valgrind/run.sh"
[[ ${SIFT_CI_JOBS:-} != *massif* ]] || job massif massif 0 "$S/mem/valgrind/run.sh" --massif
# the leak gate: the curated tests under memcheck with leak checking and the reviewed allow-list, then the same tests on the ASan and UBSan build; SIFT_CI_LEAKS=1 adds it to quick
[[ ${SIFT_CI_LEAKS:-} != 1 && ${SIFT_CI_JOBS:-} != *valgrind-leaks* ]] || job valgrind-leaks valgrind 0 "$S/mem/valgrind/run.sh" --leaks
if [[ ${SIFT_CI_LEAKS:-} == 1 || ${SIFT_CI_JOBS:-} == *asan-leaks* ]]; then
	for k in 1 2 3 4; do
		W_PLAN["asan-leaks-$k"]=300
		flavor_job "asan-leaks-$k" asan env "SIFT_LEAKS_SLICE=$k/4" "$S/mem/leaks-asan.sh"
	done
fi
# the whole fault matrix, the operations and the standby of every family (hundreds of cases): queued only when SIFT_CI_JOBS names it
[[ ${SIFT_CI_JOBS:-} != *fault/matrix* ]] || tap_shell fault/matrix fault/matrix_standby
