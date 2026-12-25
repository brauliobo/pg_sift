#!/usr/bin/env bash
# tap: pooled
# Release gate & skewed multi-core benchmark for Format 2.0 parallel scope builds:
#   - Realistic heavily skewed OLAP dataset (128 scope keys, mega-key group_id = 1
#     owning 25% of entities and ~30% of rows), DUAL_EXCL (excl_col), multi-ring
#     Top-K (rings >= 2), auto dims/rollups, JSONB maps, and ENTITY_MONTH (UTC).
#   - Compares serial (max_parallel_maintenance_workers = 0) vs parallel (workers = 4)
#     across BOTH Fused CREATE INDEX and Standalone CREATE INDEX CONCURRENTLY:
#       * 0-row EXCEPT ALL parity on sift._test_f2_scope_keys() (all 128 keys),
#         sift._test_f2_scope_latest() Top-K rings, and Sift Scope Summary SQL queries
#         (with & without excl_col filter, monthly/dim/rollup) vs PG SeqScan
#       * sift.check(idx, true) = 0, sift.col_scope_verify(idx, 12) = 0, pg_ls_tmpdir() = 0
#       * bounded merge_peak_bytes, compact Layer B / Layer A ratio, tight L1 coalescing
#   - Mid-build parallel CREATE INDEX cancellation cleanup (0 leftover pgsql_tmp /
#     SharedFileSet files, 0 hung workers/crashes, clean subsequent parallel build).
#   - Set SCALE_BENCH=1 for larger multi-core speedup measurements without slowing CI.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

SCALE_BENCH=${SCALE_BENCH:-0}
if (( SCALE_BENCH )); then
	NROWS=${NROWS:-524288}
	MWM=${MWM:-24MB}
	MWM_BYTES=$((24 * 1024 * 1024))
	BUDGET_SECS=${BUDGET_SECS:-180}
else
	NROWS=${NROWS:-131072}
	MWM=${MWM:-12MB}
	MWM_BYTES=$((12 * 1024 * 1024))
	BUDGET_SECS=${BUDGET_SECS:-60}
fi

plan 25
node_init pms 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
min_parallel_table_scan_size = 0
max_worker_processes = 16
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
max_parallel_workers_per_gather = 0"
node_start pms || bail "start failed"
D=$(dir pms)

sql pms "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

t0=$SECONDS

# Fixture: NROWS facts across 36 months (UTC), 400 entities, 128 scope keys:
#   - group_id = 1:        mega-key owning 100 entities (25% > 20% skew) & ~30% of rows
#   - group_id = 2..17:    16 medium keys (12 entities each -> entities 101..292)
#   - group_id = 18..128:  111 small keys (2-4 overlapping entities across 1..400)
# key_order = 'id' spreads all 128 keys and 36 months across every 8192-row granule
# and makes id monotonically rising alongside event_date (rings >= 2).
node_psql pms <<-SQL >/dev/null || bail "fixture setup failed"
	SET TimeZone = 'UTC';
	SET jit = off;

	CREATE TABLE entities (
		entity_id int PRIMARY KEY
	) WITH (autovacuum_enabled = false);
	INSERT INTO entities SELECT g FROM generate_series(1, 400) g;

	CREATE TABLE entity_groups (
		entity_id int NOT NULL,
		group_id int NOT NULL,
		PRIMARY KEY (entity_id, group_id)
	) WITH (autovacuum_enabled = false);

	INSERT INTO entity_groups
	SELECT e, 1 FROM generate_series(1, 100) e
	UNION
	SELECT 101 + (g - 2) * 12 + k, g
	FROM generate_series(2, 17) g, generate_series(0, 11) k
	UNION
	SELECT 1 + ((g * 11 + k * 17) % 400), g
	FROM generate_series(18, 128) g, generate_series(0, 2) k
	UNION
	SELECT 293 + ((e - 293) % 108), 18 + ((e - 293) % 111)
	FROM generate_series(293, 400) e;

	CREATE TABLE facts (
		id int PRIMARY KEY,
		entity_id int NOT NULL,
		event_date timestamptz NOT NULL,
		excl_col timestamptz,
		dim_a int2 NOT NULL,
		dim_b text NOT NULL,
		metric_1 float8 NOT NULL,
		metric_2 int NOT NULL,
		dims jsonb NOT NULL,
		metrics jsonb NOT NULL,
		ref_code text NOT NULL
	) WITH (autovacuum_enabled = false, parallel_workers = 4);

	INSERT INTO facts
	SELECT
		1 + ((((i - 1)::bigint * 7919) % ${NROWS})::int),
		ent,
		timestamptz '2023-01-01 00:00:00+00'
			+ ((((ent % 18) * 60) + ((i * 19) % 120)) * interval '1 day')
			+ ((i % 86400) * interval '1 second'),
		CASE WHEN i % 29 = 0 THEN timestamptz '2025-12-31 00:00:00+00' ELSE NULL END,
		(i % 4)::int2,
		CASE i % 3 WHEN 0 THEN 'north' WHEN 1 THEN 'south' ELSE 'west' END,
		((i % 20) + 1) * 0.5,
		(i % 100) + 1,
		CASE i % 3
			WHEN 0 THEN '[{"tag":"alpha"}]'::jsonb
			WHEN 1 THEN '[{"tag":"beta"}]'::jsonb
			ELSE '[]'::jsonb
		END,
		jsonb_build_object(
			'm00', ((i % 16) + 1) * 0.5,
			'm01', ((i % 16) + 2) * 0.5,
			'm02', ((i % 12) + 1) * 0.25,
			'm03', ((i % 8) + 1) * 0.5,
			'm04', ((i % 10) + 1) * 0.5,
			'm05', ((i % 14) + 1) * 0.25
		),
		to_hex((i::bigint * 2654435761) & x'ffffffff'::bigint) || '-' ||
		to_hex(((i + 7)::bigint * 1597334677) & x'ffffffff'::bigint) || '-' ||
		to_hex(((i + 19)::bigint * 2246822519) & x'ffffffff'::bigint)
	FROM (
		SELECT
			i,
			CASE
				WHEN i % 10 < 3 THEN 1 + ((i * 17) % 100)
				WHEN i % 10 < 6 THEN 101 + ((i * 23) % 192)
				ELSE 293 + ((i * 31) % 108)
			END AS ent
		FROM generate_series(1, ${NROWS}) i
	) s;

	VACUUM (FREEZE, ANALYZE) entities, entity_groups, facts;

	-- Materialize PG SeqScan ground truth once (facts and entity_groups are immutable).
	SET sift.enable_agg = off;
	SET sift.enable_col_scan = off;
	SET enable_indexscan = off;
	SET enable_bitmapscan = off;
	SET enable_indexonlyscan = off;

	CREATE TABLE _gt_keys_live AS
	SELECT g.group_id::int8 AS scope_key, count(*)::int8 AS rows
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE f.excl_col IS NULL
	GROUP BY 1;

	CREATE TABLE _gt_q1 AS
	SELECT f.dim_a, count(*) AS c, sum(f.metric_1) AS s1, sum(f.metric_2) AS s2, sum((f.metrics->>'m00')::float8) AS sm0
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1;

	CREATE TABLE _gt_q2 AS
	SELECT date_trunc('month', f.event_date) AS m, count(*) AS c, sum((f.metrics->>'m01')::float8) AS sm1
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1;

	CREATE TABLE _gt_q3 AS
	SELECT f.dim_b, count(*) AS c, sum(f.metric_1) AS s1, sum(f.metric_2) AS s2
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 1 GROUP BY 1 ORDER BY 1;

	CREATE TABLE _gt_q4 AS
	SELECT f.dim_a, count(*) AS c, sum((f.metrics->>'m02')::float8) AS sm2
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 5 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1;

	CREATE TABLE _gt_q5 AS
	SELECT date_trunc('month', f.event_date) AS m, count(*) AS c, sum(f.metric_1) AS s1
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 88 GROUP BY 1 ORDER BY 1;

	CREATE TABLE _gt_q6 AS
	SELECT g.group_id, count(*) AS c, sum(f.metric_1) AS s1, sum(f.metric_2) AS s2
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE f.excl_col IS NULL GROUP BY 1 ORDER BY 1;

	CREATE TABLE _gt_q7 AS
	SELECT g.group_id, count(*) AS c, sum(f.metric_1) AS s1, sum(f.metric_2) AS s2
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	GROUP BY 1 ORDER BY 1;
SQL

parse_field() { sed -n "s/.* $1=\([0-9a-zA-Z_/-]*\).*/\1/p" <<<" $2"; }

INDEX_SPEC="USING sift_col (
	metric_2, id, entity_id, event_date, excl_col, dim_a, dim_b, metric_1, dims, metrics, ref_code
) WITH (
	key_order = 'id',
	paths = 'dims[]{tag text}, metrics.* float8',
	buckets = 'metrics.*: [3.0, 6.0]',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
)"

run_build() {
	local idx=$1
	local mode=$2      # regular | concurrent
	local workers=$3
	local create_stmt
	if [[ $mode == concurrent ]]; then
		create_stmt="CREATE INDEX CONCURRENTLY ${idx} ON facts ${INDEX_SPEC};
		SELECT sift._test_f2_track_seal_step('${idx}', true, NULL) \\g /dev/null"
	else
		create_stmt="CREATE INDEX ${idx} ON facts ${INDEX_SPEC};"
	fi
	node_psql pms <<-SQL
		SET TimeZone = 'UTC';
		SET jit = off;
		SET sift.test_create_format1 = off;
		SET sift.async_maintenance = off;
		SET min_parallel_table_scan_size = 0;
		SET max_parallel_maintenance_workers = ${workers};
		SET max_parallel_workers_per_gather = 0;
		SET maintenance_work_mem = '${MWM}';
		SET sift.test_limits = 'scope_build_mem_min=524288';
		SELECT sift._test_thp_disable();
		SELECT (sift._test_f2_scope_build_stats(true)).full >= 0;
		SELECT 'RSS_BASE|' || sift._test_rss_peak_start();
		SELECT extract(epoch FROM clock_timestamp()) AS t_start \\gset
		${create_stmt}
		SELECT 'WALL_MS|' || round((extract(epoch FROM clock_timestamp()) - :t_start) * 1000)::bigint;
		SELECT 'RSS_PEAK|' || sift._test_rss_peak_stop();
		SELECT 'BSTATS|' || workers_launched || '|' || parts_written || '|' || ambuild_temp_bytes || '|' || ambuild_temp_files
		FROM sift._test_build_stats();
		SELECT 'RUNS|' || runs FROM sift._test_f2_scope_build_stats(false);
		SELECT 'STATS|' || nkeys || '|' || l0_slices || '|' || l1_nodes || '|' || bytes
		FROM sift.scope_stats('${idx}') WHERE scope_ord = 0;
		SELECT 'RELSIZE|' || pg_relation_size('${idx}');
		SELECT 'INFO|' || sift._test_f2_scope_info('${idx}', 0);
		SELECT 'TMPDIR|' || (SELECT count(*) FROM pg_ls_tmpdir()) || '|' || (SELECT count(*) FROM pg_ls_dir('base/pgsql_tmp', true, false) f WHERE NOT starts_with(f, 'pgsql_tmp_sift_tier.'));
		SELECT 'CHECK|' || count(*) FROM sift.check('${idx}', true);
		SELECT 'VERIFY|' || count(*) FROM sift.col_scope_verify('${idx}', 12);
	SQL
}

# Verify Sift Scope Summary queries (Stored summary, 0 fallback, 0 EXCEPT ALL diffs vs SeqScan)
# on the sole active sift_col index, covering mega-key 1, medium key 5, small key 88,
# with and without excl_col filter, monthly grouping, dim_a/dim_b, and JSONB map rollups.
verify_index_queries() {
	local idx=$1
	node_psql pms <<-SQL | sed -n 's/^QCHK://p' | tail -n 1
		SET TimeZone = 'UTC';
		SET jit = off;
		SET max_parallel_workers_per_gather = 0;
		SET sift.enable_agg = on;
		CREATE TEMP TABLE _qres (val text);
		DO \$\$
		DECLARE
			qs text[] := ARRAY[
				-- 1. Mega-key 1 grouped by dim_a + excl_col IS NULL
				'SELECT f.dim_a, count(*) AS c, sum(f.metric_1) AS s1, sum(f.metric_2) AS s2, sum((f.metrics->>''m00'')::float8) AS sm0 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1',
				-- 2. Mega-key 1 monthly rollup + excl_col IS NULL
				'SELECT date_trunc(''month'', f.event_date) AS m, count(*) AS c, sum((f.metrics->>''m01'')::float8) AS sm1 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1',
				-- 3. Mega-key 1 unfiltered (Live + Excluded via DUAL_EXCL) grouped by dim_b
				'SELECT f.dim_b, count(*) AS c, sum(f.metric_1) AS s1, sum(f.metric_2) AS s2 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1 ORDER BY 1',
				-- 4. Medium key 5 grouped by dim_a + excl_col IS NULL
				'SELECT f.dim_a, count(*) AS c, sum((f.metrics->>''m02'')::float8) AS sm2 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1',
				-- 5. Small key 88 monthly + unfiltered
				'SELECT date_trunc(''month'', f.event_date) AS m, count(*) AS c, sum(f.metric_1) AS s1 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 88 GROUP BY 1 ORDER BY 1',
				-- 6. All 128 keys with excl_col IS NULL
				'SELECT g.group_id, count(*) AS c, sum(f.metric_1) AS s1, sum(f.metric_2) AS s2 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE f.excl_col IS NULL GROUP BY 1 ORDER BY 1',
				-- 7. All 128 keys unfiltered (DUAL_EXCL combined)
				'SELECT g.group_id, count(*) AS c, sum(f.metric_1) AS s1, sum(f.metric_2) AS s2 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id GROUP BY 1 ORDER BY 1'
			];
			i int;
			pl jsonb;
			plan_ok bool := true;
			bad_qs text := '';
			tot_diff bigint := 0;
			d bigint;
		BEGIN
			FOR i IN 1..array_length(qs, 1) LOOP
				IF i <= 5 THEN
					EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || qs[i] INTO pl;
					IF NOT (jsonb_path_exists(pl, '\$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
						AND jsonb_path_exists(pl, '\$.**."Scope Source" ? (@ == "Stored summary" || @ like_regex "^Stored summary")')
						AND NOT jsonb_path_exists(pl, '\$.**."Scope Fallback"')) THEN
						plan_ok := false;
						bad_qs := bad_qs || 'q' || i || '(' || coalesce(pl->0->'Plan'->>'Custom Plan Provider', pl->0->'Plan'->>'Node Type', '?') || '/' || coalesce(pl->0->'Plan'->>'Scope Source', '?') || ');';
					END IF;
				END IF;
				EXECUTE 'CREATE TEMP TABLE _qa ON COMMIT DROP AS ' || qs[i];
				EXECUTE format(
					'SELECT (SELECT count(*) FROM (SELECT * FROM _qa EXCEPT ALL SELECT * FROM _gt_q%s) x)' ||
					'     + (SELECT count(*) FROM (SELECT * FROM _gt_q%s EXCEPT ALL SELECT * FROM _qa) y)',
					i, i) INTO d;
				tot_diff := tot_diff + d;
				DROP TABLE _qa;
			END LOOP;
			INSERT INTO _qres VALUES (plan_ok || '|' || tot_diff || '|' || bad_qs);
		END \$\$;
		SELECT 'QCHK:' || val FROM _qres;
	SQL
}

# Compare sift._test_f2_scope_keys() and sift._test_f2_scope_latest() of an index
# against the serial baseline tables AND against PG SeqScan ground truth (_gt_keys_live).
compare_scope_objects() {
	local idx=$1
	node_psql pms <<-SQL | sed -n 's/^SCOMP://p' | tail -n 1
		SET TimeZone = 'UTC';
		CREATE TEMP TABLE _cur_keys AS
		SELECT scope_key, rows, time_min, time_max, sums
		FROM sift._test_f2_scope_keys('${idx}', 0);

		CREATE TEMP TABLE _cur_latest AS
		SELECT k AS scope_key, sift._test_f2_scope_latest('${idx}', 0, k, 32) AS latest
		FROM unnest(ARRAY[1, 2, 5, 17, 42, 88, 128]) k;

		SELECT 'SCOMP:' ||
			(SELECT count(*) FROM _cur_keys) || '|' ||
			((SELECT count(*) FROM (SELECT scope_key, rows FROM _cur_keys EXCEPT ALL SELECT scope_key, rows FROM _gt_keys_live) a)
			 + (SELECT count(*) FROM (SELECT scope_key, rows FROM _gt_keys_live EXCEPT ALL SELECT scope_key, rows FROM _cur_keys) b)) || '|' ||
			((SELECT count(*) FROM (SELECT * FROM _cur_keys EXCEPT ALL SELECT * FROM _ref_keys_s) c)
			 + (SELECT count(*) FROM (SELECT * FROM _ref_keys_s EXCEPT ALL SELECT * FROM _cur_keys) d)) || '|' ||
			((SELECT count(*) FROM (SELECT * FROM _cur_latest EXCEPT ALL SELECT * FROM _ref_latest_s) e)
			 + (SELECT count(*) FROM (SELECT * FROM _ref_latest_s EXCEPT ALL SELECT * FROM _cur_latest) f));
	SQL
}

# ============================================================================
# Path 1a: Serial Fused CREATE INDEX (max_parallel_maintenance_workers = 0)
# ============================================================================
out_s=$(run_build facts_idx_s regular 0) || bail "serial CREATE INDEX failed"
s_runs=$(parse_val RUNS "$out_s")
q_s=$(verify_index_queries facts_idx_s) || bail "serial query verify failed"

# Snapshot serial reference scope_keys (all 128 keys) + scope_latest Top-K rings,
# verify serial scope_keys vs PG SeqScan ground truth, then drop facts_idx_s.
s_gt_diff=$(node_psql pms <<-SQL | sed -n 's/^SGT://p' | tail -n 1
	SET TimeZone = 'UTC';
	CREATE TABLE _ref_keys_s AS
	SELECT scope_key, rows, time_min, time_max, sums
	FROM sift._test_f2_scope_keys('facts_idx_s', 0);

	CREATE TABLE _ref_latest_s AS
	SELECT k AS scope_key, sift._test_f2_scope_latest('facts_idx_s', 0, k, 32) AS latest
	FROM unnest(ARRAY[1, 2, 5, 17, 42, 88, 128]) k;

	SELECT 'SGT:' ||
		(SELECT count(*) FROM _ref_keys_s) || '|' ||
		((SELECT count(*) FROM (SELECT scope_key, rows FROM _ref_keys_s EXCEPT ALL SELECT scope_key, rows FROM _gt_keys_live) a)
		 + (SELECT count(*) FROM (SELECT scope_key, rows FROM _gt_keys_live EXCEPT ALL SELECT scope_key, rows FROM _ref_keys_s) b)) || '|' ||
		(SELECT coalesce(min(array_length(latest, 1)), 0) FROM _ref_latest_s);
SQL
) || bail "serial reference snapshot failed"
sql pms "DROP INDEX facts_idx_s" >/dev/null || bail "drop facts_idx_s failed"

# ============================================================================
# Path 1b: Parallel Fused CREATE INDEX (max_parallel_maintenance_workers = 4)
# ============================================================================
out_p=$(run_build facts_idx_p regular 4) || bail "parallel CREATE INDEX failed"
q_p=$(verify_index_queries facts_idx_p) || bail "parallel query verify failed"
comp_p=$(compare_scope_objects facts_idx_p) || bail "parallel scope compare failed"
sql pms "DROP INDEX facts_idx_p" >/dev/null || bail "drop facts_idx_p failed"

# ============================================================================
# Path 2: Parallel Standalone CREATE INDEX CONCURRENTLY (workers = 4)
#         + Standalone Parallel Scope Rebuild (build_par.c, workers = 4)
# ============================================================================
out_c=$(run_build facts_cic_p concurrent 4) || bail "parallel CIC failed"
q_c=$(verify_index_queries facts_cic_p) || bail "CIC query verify failed"
comp_c=$(compare_scope_objects facts_cic_p) || bail "CIC scope compare failed"
cic_valid=$(sql pms "SELECT indisvalid AND indisready FROM pg_index WHERE indexrelid = 'facts_cic_p'::regclass")

out_rb=$(node_psql pms <<-SQL
	SET TimeZone = 'UTC';
	SET jit = off;
	SET sift.test_create_format1 = off;
	SET sift.async_maintenance = off;
	SET max_parallel_maintenance_workers = 4;
	SET max_parallel_workers_per_gather = 0;
	SET maintenance_work_mem = '80MB';
	SELECT extract(epoch FROM clock_timestamp()) AS t_start \\gset
	SELECT 'RB_WORKERS|' || sift._test_f2_scope_rebuild('facts_cic_p');
	SELECT 'RB_MS|' || round((extract(epoch FROM clock_timestamp()) - :t_start) * 1000)::bigint;
	SELECT 'RB_INFO|' || sift._test_f2_scope_info('facts_cic_p', 0);
	SELECT 'RB_TMP|' || count(*) FROM pg_ls_tmpdir();
	SELECT 'RB_CHK|' || count(*) FROM sift.check('facts_cic_p', true);
SQL
) || bail "standalone parallel scope rebuild failed"
comp_rb=$(compare_scope_objects facts_cic_p) || bail "rebuild scope compare failed"
sql pms "DROP INDEX facts_cic_p" >/dev/null || bail "drop facts_cic_p failed"

# ============================================================================
# Path 3: Mid-build Parallel CREATE INDEX Cancel & Error Cleanup + Recovery
# ============================================================================
G=5900
sess_open pms gate
sess_say gate "SELECT pg_advisory_lock($((G + $(phase SIFT_TEST_PHASE_COL_BUILD_SCAN)))); \\echo @@held"
wait_for "grep -q '@@held' '$D/gate.out'" 30 || bail "cancel gate lock failed"

(node_psql pms <<-SQL >"$D/cancel.out" 2>&1
	SET application_name = 'pms_cancel';
	SET TimeZone = 'UTC';
	SET jit = off;
	SET sift.test_create_format1 = off;
	SET sift.async_maintenance = off;
	SET min_parallel_table_scan_size = 0;
	SET max_parallel_maintenance_workers = 4;
	SET max_parallel_workers_per_gather = 0;
	SET maintenance_work_mem = '${MWM}';
	SET sift.test_phase_gate = ${G};
	CREATE INDEX facts_cancel_idx ON facts ${INDEX_SPEC};
SQL
) &
cancel_bg=$!

wait_for "[[ \$(sql pms \"SELECT count(*) FROM pg_stat_activity WHERE application_name = 'pms_cancel' AND wait_event_type = 'Lock' AND wait_event = 'advisory'\") -ge 1 ]]" 30 || {
	sess_say gate "SELECT pg_advisory_unlock($((G + $(phase SIFT_TEST_PHASE_COL_BUILD_SCAN))));"
	sess_close gate
	bail "parallel cancel build did not reach SIFT_F2_GATE_BUILD_SCAN"
}

cancel_sent=$(sql pms "SELECT count(*) FILTER (WHERE pg_cancel_backend(pid)) FROM pg_stat_activity WHERE application_name = 'pms_cancel' AND backend_type = 'client backend'")
sess_say gate "SELECT pg_advisory_unlock($((G + $(phase SIFT_TEST_PHASE_COL_BUILD_SCAN))));"
sess_close gate

cancel_rc=0
wait "$cancel_bg" || cancel_rc=$?
cancel_msg=$(cat "$D/cancel.out")

wait_for "[[ \$(sql pms \"SELECT count(*) FROM pg_stat_activity WHERE application_name = 'pms_cancel'\") == 0 ]]" 20 || bail "cancelled parallel workers lingered"
sql pms "DROP INDEX IF EXISTS facts_cancel_idx" >/dev/null || bail "drop facts_cancel_idx failed"
tmpdir_cancel=$(sql pms "SELECT (SELECT count(*) FROM pg_ls_tmpdir()) || '|' || (SELECT count(*) FROM pg_ls_dir('base/pgsql_tmp', true, false) f WHERE NOT starts_with(f, 'pgsql_tmp_sift_tier.'))")

# Verify subsequent parallel CREATE INDEX succeeds cleanly after cancellation.
out_rec=$(run_build facts_recover_idx regular 4) || bail "recovery parallel CREATE INDEX failed"
comp_rec=$(compare_scope_objects facts_recover_idx) || bail "recovery scope compare failed"
sql pms "DROP INDEX facts_recover_idx" >/dev/null || bail "drop facts_recover_idx failed"

# ============================================================================
# Parse telemetry & print single-line workers=0 vs workers=4 diagnostics
# ============================================================================
unpack_build() {
	local prefix=$1 raw=$2
	local wall rss_peak bstats stats relsize info tmp chk ver
	wall=$(parse_val WALL_MS "$raw")
	rss_peak=$(parse_val RSS_PEAK "$raw")
	bstats=$(parse_val BSTATS "$raw")
	stats=$(parse_val STATS "$raw")
	relsize=$(parse_val RELSIZE "$raw")
	info=$(parse_val INFO "$raw")
	tmp=$(parse_val TMPDIR "$raw")
	chk=$(parse_val CHECK "$raw")
	ver=$(parse_val VERIFY "$raw")

	local b_workers b_parts temp_bytes temp_files nkeys l0_slices l1_nodes packed_b
	IFS='|' read -r b_workers b_parts temp_bytes temp_files <<<"$bstats"
	IFS='|' read -r nkeys l0_slices l1_nodes packed_b <<<"$stats"
	local tmp_ls tmp_dir
	IFS='|' read -r tmp_ls tmp_dir <<<"$tmp"

	local raw_b granules flags_hex rings fused fused_src par_workers mpeak
	raw_b=$(parse_field bytes "$info")
	granules=$(parse_field granules "$info")
	flags_hex=$(parse_field flags "$info")
	rings=$(parse_field rings "$info")
	fused=$(parse_field fused "$info")
	fused_src=$(parse_field fused_sources "$info")
	par_workers=$(parse_field workers "$info")
	mpeak=$(parse_field merge_peak_bytes "$info")

	local layer_a=$((relsize - packed_b))
	(( layer_a < 1 )) && layer_a=1
	local ratio_pct=$((packed_b * 100 / layer_a))
	local eff_workers=$((b_workers > par_workers ? b_workers : par_workers))

	eval "${prefix}_wall=${wall:-0}"
	eval "${prefix}_rss=${rss_peak:-0}"
	eval "${prefix}_bworkers=${b_workers:-0}"
	eval "${prefix}_eworkers=${eff_workers:-0}"
	eval "${prefix}_parts=${b_parts:-0}"
	eval "${prefix}_tempb=${temp_bytes:-0}"
	eval "${prefix}_nkeys=${nkeys:-0}"
	eval "${prefix}_l0=${l0_slices:-0}"
	eval "${prefix}_l1=${l1_nodes:-0}"
	eval "${prefix}_packed=${packed_b:-0}"
	eval "${prefix}_raw=${raw_b:-0}"
	eval "${prefix}_layer_a=${layer_a}"
	eval "${prefix}_ratio=${ratio_pct}"
	eval "${prefix}_granules=${granules:-0}"
	eval "${prefix}_flags=${flags_hex:-0}"
	eval "${prefix}_rings=${rings:-0}"
	eval "${prefix}_fused=${fused:-0}"
	eval "${prefix}_fsrc=${fused_src:-0}"
	eval "${prefix}_mpeak=${mpeak:-0}"
	eval "${prefix}_tmp_ls=${tmp_ls:-9}"
	eval "${prefix}_tmp_dir=${tmp_dir:-9}"
	eval "${prefix}_chk=${chk:-9}"
	eval "${prefix}_ver=${ver:-9}"
	eval "${prefix}_info=\"\$info\""
}

unpack_build s "$out_s"
unpack_build p "$out_p"
unpack_build c "$out_c"
unpack_build r "$out_rec"

rb_workers=$(parse_val RB_WORKERS "$out_rb")
rb_ms=$(parse_val RB_MS "$out_rb")
rb_info=$(parse_val RB_INFO "$out_rb")
rb_tmp=$(parse_val RB_TMP "$out_rb")
rb_chk=$(parse_val RB_CHK "$out_rb")
rb_mpeak=$(parse_field merge_peak_bytes "$rb_info")
IFS='|' read -r rb_kcnt rb_gt_d rb_s_d rb_l_d <<<"$comp_rb"

speedup_x100=$(( p_wall > 0 ? s_wall * 100 / p_wall : 0 ))
diag "BENCH(nrows=$NROWS mwm=$MWM): serial(w=0) wall_ms=$s_wall merge_peak_bytes=$s_mpeak rss_peak_kb=$s_rss raw_B=$s_raw packed_B=$s_packed layer_A=$s_layer_a l1_nodes=$s_l1 fused=$s_fused workers=$s_eworkers temp_bytes=$s_tempb | par(w=4) wall_ms=$p_wall merge_peak_bytes=$p_mpeak rss_peak_kb=$p_rss raw_B=$p_raw packed_B=$p_packed layer_A=$p_layer_a l1_nodes=$p_l1 fused=$p_fused workers=$p_eworkers temp_bytes=$p_tempb | cic(w=4) wall_ms=$c_wall merge_peak_bytes=$c_mpeak rss_peak_kb=$c_rss raw_B=$c_raw packed_B=$c_packed layer_A=$c_layer_a l1_nodes=$c_l1 fused=$c_fused workers=$c_eworkers temp_bytes=$c_tempb | par_rebuild(w=$rb_workers) wall_ms=$rb_ms merge_peak_bytes=$rb_mpeak | speedup=$((speedup_x100 / 100)).$(printf '%02d' $((speedup_x100 % 100)))x"
diag "INFO_S: $s_info"
diag "INFO_P: $p_info"
diag "INFO_C: $c_info"
diag "INFO_RB: $rb_info"

IFS='|' read -r s_qok s_qdiff s_qbad <<<"$q_s"
IFS='|' read -r p_qok p_qdiff p_qbad <<<"$q_p"
IFS='|' read -r c_qok c_qdiff c_qbad <<<"$q_c"
IFS='|' read -r s_kcnt s_gt_d s_lmin <<<"$s_gt_diff"
IFS='|' read -r p_kcnt p_gt_d p_s_d p_l_d <<<"$comp_p"
IFS='|' read -r c_kcnt c_gt_d c_s_d c_l_d <<<"$comp_c"
IFS='|' read -r r_kcnt r_gt_d r_s_d r_l_d <<<"$comp_rec"
IFS='|' read -r can_ls can_dir <<<"$tmpdir_cancel"

flags_ok=$(node_psql pms -c "SELECT ((('x' || lpad('$p_flags', 8, '0'))::bit(32)::int & (16384 | 32768)) = (16384 | 32768))")

# ============================================================================
# Assertions (22 total)
# ============================================================================
check "DUAL_EXCL + ENTITY_MONTH active on skewed dataset (flags=$p_flags)" \
	test "$flags_ok" = "t"
check "multi-ring Top-K active (rings >= 2: s=$s_rings p=$p_rings c=$c_rings)" \
	test "$s_rings" -ge 2 -a "$p_rings" -ge 2 -a "$c_rings" -ge 2
check "parallel builds used workers (par=$p_eworkers cic=$c_eworkers; serial=$s_eworkers)" \
	test "$s_eworkers" -eq 0 -a "$p_eworkers" -ge 2 -a "$c_eworkers" -ge 2
check "all 128 scope keys present across serial ($s_kcnt), parallel ($p_kcnt), CIC ($c_kcnt)" \
	test "$s_kcnt" -eq 128 -a "$p_kcnt" -eq 128 -a "$c_kcnt" -eq 128
check "serial scope_keys match PG SeqScan ground truth (0 EXCEPT ALL diffs: $s_gt_d)" \
	test "${s_gt_d:-9}" -eq 0
check "serial build writes at most one run ($s_runs)" test "${s_runs:-2}" -le 1
check "parallel fused scope_keys match serial and PG SeqScan (0 EXCEPT ALL diffs: vs_gt=$p_gt_d vs_serial=$p_s_d)" \
	test "${p_gt_d:-9}" -eq 0 -a "${p_s_d:-9}" -eq 0
check "parallel CIC scope_keys match serial and PG SeqScan (0 EXCEPT ALL diffs: vs_gt=$c_gt_d vs_serial=$c_s_d, valid=$cic_valid)" \
	test "${c_gt_d:-9}" -eq 0 -a "${c_s_d:-9}" -eq 0 -a "$cic_valid" = "t"
check "Top-K rings sift._test_f2_scope_latest() identical across serial, parallel, CIC (min_len=$s_lmin par_diff=$p_l_d cic_diff=$c_l_d)" \
	test "${s_lmin:-0}" -ge 10 -a "${p_l_d:-9}" -eq 0 -a "${c_l_d:-9}" -eq 0
check "serial Sift Scope Summary queries (Stored summary, 0 fallback, 0 EXCEPT ALL diffs: $q_s)" \
	test "$s_qok" = "true" -a "${s_qdiff:-9}" -eq 0
check "parallel fused Sift Scope Summary queries (Stored summary, 0 fallback, 0 EXCEPT ALL diffs: $q_p)" \
	test "$p_qok" = "true" -a "${p_qdiff:-9}" -eq 0
check "parallel CIC Sift Scope Summary queries (Stored summary, 0 fallback, 0 EXCEPT ALL diffs: $q_c)" \
	test "$c_qok" = "true" -a "${c_qdiff:-9}" -eq 0
check "sift.check(idx, true) = 0 on serial ($s_chk), parallel ($p_chk), CIC ($c_chk)" \
	test "$s_chk" -eq 0 -a "$p_chk" -eq 0 -a "$c_chk" -eq 0
check "sift.col_scope_verify(idx, 12) = 0 on serial ($s_ver), parallel ($p_ver), CIC ($c_ver)" \
	test "$s_ver" -eq 0 -a "$p_ver" -eq 0 -a "$c_ver" -eq 0
check "pg_ls_tmpdir() and pgsql_tmp = 0 after every build (s=$s_tmp_ls/$s_tmp_dir p=$p_tmp_ls/$p_tmp_dir c=$c_tmp_ls/$c_tmp_dir)" \
	test "$s_tmp_ls" -eq 0 -a "$s_tmp_dir" -eq 0 -a "$p_tmp_ls" -eq 0 -a "$p_tmp_dir" -eq 0 -a "$c_tmp_ls" -eq 0 -a "$c_tmp_dir" -eq 0
check "merge_peak_bytes bounded well below maintenance_work_mem (mwm=${MWM_BYTES}B: s=${s_mpeak}B p=${p_mpeak}B c=${c_mpeak}B)" \
	test "$s_mpeak" -lt "$MWM_BYTES" -a "$p_mpeak" -lt "$MWM_BYTES" -a "$c_mpeak" -lt "$MWM_BYTES"
check "packed Layer B / Layer A ratio compact <= 85% (s=${s_ratio}% p=${p_ratio}% c=${c_ratio}%)" \
	test "$s_packed" -gt 0 -a "$p_packed" -gt 0 -a "$c_packed" -gt 0 -a "$s_ratio" -le 85 -a "$p_ratio" -le 85 -a "$c_ratio" -le 85
# Each participant produces at most ~ceil(granules/48) + 3 coalesced L1 nodes per key (never 1 node per granule).
s_grans=$(parse_field granules "$s_info")
p_grans=$(parse_field granules "$p_info")
c_grans=$(parse_field granules "$c_info")
s_l1_cap=$(( s_nkeys * ((s_grans + 47) / 48 + (s_fsrc > 0 ? s_fsrc + 2 : 3)) ))
p_l1_cap=$(( p_nkeys * ((p_grans + 47) / 48 + (p_fsrc > 0 ? p_fsrc + 2 : 4)) ))
c_l1_cap=$(( c_nkeys * ((c_grans + 47) / 48 + (c_fsrc > 0 ? c_fsrc + 2 : 4)) ))
check "no L1 fragmentation explosion (s=$s_l1<=$s_l1_cap p=$p_l1<=$p_l1_cap c=$c_l1<=$c_l1_cap)" \
	test "$s_l1" -le "$s_l1_cap" -a "$p_l1" -le "$p_l1_cap" -a "$c_l1" -le "$c_l1_cap"
check "standalone parallel scope rebuild (build_par.c) matched serial & SeqScan (workers=$rb_workers diffs=$rb_gt_d/$rb_s_d/$rb_l_d chk=$rb_chk tmp=$rb_tmp)" \
	test "${rb_workers:-0}" -ge 2 -a "${rb_gt_d:-9}" -eq 0 -a "${rb_s_d:-9}" -eq 0 -a "${rb_l_d:-9}" -eq 0 -a "${rb_chk:-9}" -eq 0 -a "${rb_tmp:-9}" -eq 0
check "mid-build parallel CREATE INDEX cancelled cleanly (sent=$cancel_sent rc=$cancel_rc)" \
	test "${cancel_sent:-0}" -ge 1 -a "$cancel_rc" -ne 0 -a "${cancel_msg#*canceling statement due to user request}" != "$cancel_msg"
check "0 leftover pgsql_tmp / SharedFileSet files after cancel (tmpdir=$can_ls dir=$can_dir)" \
	test "${can_ls:-9}" -eq 0 -a "${can_dir:-9}" -eq 0
check "subsequent parallel CREATE INDEX after cancel succeeded with 0 diffs (chk=$r_chk ver=$r_ver tmp=$r_tmp_ls/$r_tmp_dir diffs=$r_gt_d/$r_s_d/$r_l_d)" \
	test "$r_chk" -eq 0 -a "$r_ver" -eq 0 -a "$r_tmp_ls" -eq 0 -a "$r_tmp_dir" -eq 0 -a "${r_gt_d:-9}" -eq 0 -a "${r_s_d:-9}" -eq 0 -a "${r_l_d:-9}" -eq 0

sql pms "DROP TABLE facts, entity_groups, entities, _gt_keys_live, _gt_q1, _gt_q2, _gt_q3, _gt_q4, _gt_q5, _gt_q6, _gt_q7, _ref_keys_s, _ref_latest_s" >/dev/null || bail "cleanup failed"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log pms) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0
elapsed=$((SECONDS - t0))
check "total runtime under ${BUDGET_SECS}s budget (elapsed=${elapsed}s)" test "$elapsed" -lt "$BUDGET_SECS"

check "every scope summary builder (serial, leader, worker) held at most its budget plus SCOPE_BUILD_SLACK (MB peak/budget: $(mem_mb pms scope_build))" \
	test -n "$(mem_marks pms scope_build)" -a "$(mem_over pms scope_build "$SCOPE_BUILD_SLACK")" -eq 0

finish
