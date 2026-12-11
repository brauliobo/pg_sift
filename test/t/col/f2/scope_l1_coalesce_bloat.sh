#!/usr/bin/env bash
# tap: pooled
# Production-readiness TAP regression test (v6.0rc10 Workstream C, Format 2.0):
# Multi-worker parallel build (max_parallel_maintenance_workers = 2) under a tight
# build memory budget forcing heavy open_small eviction pressure across skewed +
# medium + small keys spanning 48 months with DUAL_EXCL (excl_col), dims/rollups,
# JSONB map measures, and ENTITY_MONTH on full 8192-row granules.
# Verifies:
#   - L1 node coalescing packs nodes tightly (no 1-3 granule node explosion)
#   - L0 slice count stays tight on 8192-row granules (min slice = nrows / 4)
#   - Packed Layer B scope summary stays a small fraction of Layer A index size
#   - Aggregate queries (grouped, monthly, excl_col filtered, skewed top + small keys),
#     live INSERT/UPDATE/DELETE overlay, and incremental sift._test_f2_scope_refresh()
#     match exact PG SeqScan ground truth (0 EXCEPT ALL diffs)
#   - sift.check(idx, true) = 0, sift.col_scope_verify(idx, 12) = 0, pg_ls_tmpdir() = 0.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 15
node_init slb 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
min_parallel_table_scan_size = 0
max_parallel_workers = 4
max_parallel_maintenance_workers = 2
max_parallel_workers_per_gather = 0"
node_start slb || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock slb)" -p "$(port slb)" -U postgres -d "$(node_db slb)" "$@"
}

sql slb "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

t0=$SECONDS

# Fixture: 163,840 rows (20 full 8192-row granules) across 48 months (UTC), 320 entities,
# 96 entity_groups with heavy skew:
#   - group_id = 1:    top skewed key (64 entities -> ~30% of rows, ~2450 rows/granule)
#   - group_id = 2..9: 8 medium keys (12 entities each -> ~600-800 rows/granule,
#                      between old 512 and new 2048 L0 slice thresholds)
#   - group_id = 10..96: 87 small keys (2-4 overlapping entities each)
# Rows are ordered by id so every 8192-row granule spans all 48 months and all 96 keys,
# maximizing open_small L1 eviction pressure under a tight build budget.
psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;

CREATE TABLE entities (
	entity_id int PRIMARY KEY
) WITH (autovacuum_enabled = false);
INSERT INTO entities SELECT g FROM generate_series(1, 320) g;

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

INSERT INTO entity_groups
SELECT e, 1 FROM generate_series(1, 64) e
UNION
SELECT 65 + (g - 2) * 12 + k, g
FROM generate_series(2, 9) g, generate_series(0, 11) k
UNION
SELECT 1 + ((g * 7 + k * 13) % 320), g
FROM generate_series(10, 96) g, generate_series(0, 2) k
UNION
SELECT 161 + ((e - 161) % 160), 10 + ((e - 161) % 87)
FROM generate_series(161, 320) e;

CREATE TABLE facts (
	id int PRIMARY KEY,
	val_int int NOT NULL,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	excl_col timestamptz,
	dim_code int2 NOT NULL,
	val1 float8 NOT NULL,
	dims jsonb NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

INSERT INTO facts
SELECT
	i,
	(i % 100) + 1,
	ent,
	timestamptz '2022-01-01 00:00:00+00' + ((((ent % 16) * 90) + ((i * 19) % 180)) * interval '1 day') + ((i % 86400) * interval '1 second'),
	CASE WHEN i % 37 = 0 THEN timestamptz '2025-12-31 00:00:00+00' ELSE NULL END,
	(i % 4)::int2,
	((i % 20) + 1) * 0.5,
	CASE i % 3
		WHEN 0 THEN '[{"tag":"alpha"}]'::jsonb
		WHEN 1 THEN '[{"tag":"beta"}]'::jsonb
		ELSE '[]'::jsonb
	END,
	jsonb_build_object(
		'm00', ((i % 16) + 1) * 0.5,
		'm01', ((i % 16) + 2) * 0.5,
		'm02', ((i % 12) + 1) * 0.25,
		'm03', ((i % 12) + 1) * 0.25,
		'm04', ((i % 8) + 1) * 0.5,
		'm05', ((i % 8) + 1) * 0.25
	)
FROM (
	SELECT
		i,
		CASE
			WHEN i % 10 < 3 THEN 1 + ((i * 17) % 64)
			WHEN i % 10 < 6 THEN 65 + ((i * 23) % 96)
			ELSE 161 + ((i * 31) % 160)
		END AS ent
	FROM generate_series(1, 163840) i
) s;

VACUUM (FREEZE, ANALYZE) entities, entity_groups, facts;
SQL

b0=$SECONDS
build_out=$(psql_fresh <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET min_parallel_table_scan_size = 0;
SET max_parallel_maintenance_workers = 2;
SET max_parallel_workers_per_gather = 0;
SET maintenance_work_mem = '4MB';
SET sift.test_limits = 'scope_build_mem_min=524288';
SELECT (sift._test_f2_scope_build_stats(true)).full >= 0;
CREATE INDEX facts_idx ON facts USING sift_col (
	val_int, id, entity_id, event_date, excl_col, dim_code, val1, dims, metrics
) WITH (
	key_order = 'id',
	paths = 'dims[]{tag text}, metrics.* float8',
	buckets = 'metrics.*: [3.0, 6.0]',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
SELECT 'BSTATS|' || workers_launched || '|' || parts_written FROM sift._test_build_stats();
SELECT 'STATS|' || nkeys || '|' || l0_slices || '|' || l1_nodes || '|' || bytes
FROM sift.scope_stats('facts_idx') WHERE scope_ord = 0;
SELECT 'RELSIZE|' || pg_relation_size('facts_idx');
SELECT 'INFO|' || sift._test_f2_scope_info('facts_idx', 0);
SELECT 'TMPDIR|' || count(*) FROM pg_ls_tmpdir();
SELECT 'CHECK|' || count(*) FROM sift.check('facts_idx', true);
SELECT 'VERIFY|' || count(*) FROM sift.col_scope_verify('facts_idx', 12);
SQL
) || bail "CREATE INDEX failed"
build_secs=$((SECONDS - b0))

parse_val() { sed -n "s/^$1|//p" <<<"$2" | tail -n 1; }
parse_field() { sed -n "s/.* $1=\([0-9a-zA-Z_/]*\).*/\1/p" <<<" $2"; }

bstats_line=$(parse_val BSTATS "$build_out")
IFS='|' read -r b_workers b_parts <<<"$bstats_line"
stats_line=$(parse_val STATS "$build_out")
IFS='|' read -r nkeys l0_slices l1_nodes packed_b <<<"$stats_line"
relsize=$(parse_val RELSIZE "$build_out")
info_line=$(parse_val INFO "$build_out")
tmpdir_build=$(parse_val TMPDIR "$build_out")
chk_build=$(parse_val CHECK "$build_out")
ver_build=$(parse_val VERIFY "$build_out")

raw_b=$(parse_field bytes "$info_line")
granules=$(parse_field granules "$info_line")
flags_hex=$(parse_field flags "$info_line")
par_workers=$(parse_field workers "$info_line")
fused_sources=$(parse_field fused_sources "$info_line")
eff_workers=$((b_workers > par_workers ? b_workers : par_workers))
layer_a=$((relsize - packed_b))
(( layer_a < 1 )) && layer_a=1
ratio_pct=$((packed_b * 100 / layer_a))
# Total key-granule references across all keys is at most nkeys * granules; here every key
# appears in every granule so avg_grans_per_l1 = (nkeys * granules) / l1_nodes.
avg_grans_x10=$((nkeys * granules * 10 / (l1_nodes > 0 ? l1_nodes : 1)))

diag "BUILD (${build_secs}s): nkeys=$nkeys granules=$granules b_workers=$b_workers par_workers=$par_workers fused_sources=$fused_sources l0_slices=$l0_slices l1_nodes=$l1_nodes avg_grans_per_l1=$((avg_grans_x10 / 10)).$((avg_grans_x10 % 10)) raw_B=${raw_b}B packed_B=${packed_b}B layer_A=${layer_a}B B/A=${ratio_pct}% flags=$flags_hex"
diag "INFO: $info_line"

verify_queries() {
	local stage=$1
	psql_fresh <<'SQL' | sed -n 's/^QCHK://p' | tail -n 1
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET sift.enable_agg = on;
CREATE TEMP TABLE _qres (val text);
DO $$
DECLARE
	qs text[] := ARRAY[
		-- 1. Skewed top key grouped by dim_code with excl_col IS NULL
		'SELECT f.dim_code, count(*) AS c, sum(f.val1) AS s1, sum((f.metrics->>''m00'')::float8) AS sm0 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1',
		-- 2. Skewed top key monthly grouped with excl_col IS NULL
		'SELECT date_trunc(''month'', f.event_date) AS m, count(*) AS c, sum((f.metrics->>''m01'')::float8) AS sm1 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1',
		-- 3. Skewed top key unfiltered (Live + Excluded via DUAL_EXCL)
		'SELECT f.dim_code, count(*) AS c, sum(f.val1) AS s1 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1 ORDER BY 1',
		-- 4. Medium key (group_id = 3) grouped + excl_col IS NULL
		'SELECT f.dim_code, count(*) AS c, sum((f.metrics->>''m02'')::float8) AS sm2 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1',
		-- 5. Small key (group_id = 42) monthly + excl_col IS NULL
		'SELECT date_trunc(''month'', f.event_date) AS m, count(*) AS c, sum(f.val1) AS s1 FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 42 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1'
	];
	i int;
	pl jsonb;
	all_ok bool := true;
	tot_diff bigint := 0;
	d bigint;
BEGIN
	FOR i IN 1..array_length(qs, 1) LOOP
		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || qs[i] INTO pl;
		IF NOT (jsonb_path_exists(pl, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
			AND jsonb_path_exists(pl, '$.**."Scope Source" ? (@ == "Stored summary" || @ like_regex "^Stored summary")')
			AND NOT jsonb_path_exists(pl, '$.**."Scope Fallback"')) THEN
			all_ok := false;
		END IF;
		EXECUTE 'CREATE TEMP TABLE _qa ON COMMIT DROP AS ' || qs[i];
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;
		EXECUTE 'CREATE TEMP TABLE _qb ON COMMIT DROP AS ' || qs[i];
		RESET sift.enable_agg;
		RESET sift.enable_col_scan;
		RESET enable_indexscan;
		RESET enable_bitmapscan;
		RESET enable_indexonlyscan;
		SELECT (SELECT count(*) FROM (SELECT * FROM _qa EXCEPT ALL SELECT * FROM _qb) x)
		     + (SELECT count(*) FROM (SELECT * FROM _qb EXCEPT ALL SELECT * FROM _qa) y) INTO d;
		tot_diff := tot_diff + d;
		DROP TABLE _qa;
		DROP TABLE _qb;
	END LOOP;
	INSERT INTO _qres VALUES (all_ok || '|' || tot_diff);
END $$;
SELECT 'QCHK:' || val FROM _qres;
SQL
}

q_init=$(verify_queries initial) || bail "initial queries failed"
IFS='|' read -r init_ok init_diff <<<"$q_init"
diag "INITIAL QUERIES: $q_init"

# Live DML: INSERT + UPDATE + DELETE across top, medium, and small keys + pair edit
psql_fresh <<'SQL' >/dev/null || bail "live DML failed"
SET TimeZone = 'UTC';
INSERT INTO facts VALUES
	(200001, 50, 1,   timestamptz '2024-06-15 12:00:00+00', NULL, 1, 9.5, '[{"tag":"alpha"}]'::jsonb,
	 '{"m00":5.5,"m01":4.5,"m02":2.25,"m03":1.25,"m04":3.5,"m05":1.5}'::jsonb),
	(200002, 60, 70,  timestamptz '2024-07-15 12:00:00+00', timestamptz '2025-12-31 00:00:00+00', 2, 7.5, '[{"tag":"beta"}]'::jsonb,
	 '{"m00":2.5,"m01":3.5,"m02":1.25,"m03":2.25,"m04":1.5,"m05":2.5}'::jsonb),
	(200003, 70, 193, timestamptz '2025-02-10 08:00:00+00', NULL, 0, 6.0, '[]'::jsonb,
	 '{"m00":4.0,"m01":2.0,"m02":1.0,"m03":1.0,"m04":2.0,"m05":1.0}'::jsonb);
UPDATE facts SET val1 = val1 + 1.0, excl_col = NULL WHERE id IN (10, 37, 74, 111);
DELETE FROM facts WHERE id IN (1, 2, 3, 40, 500, 1000);
INSERT INTO entity_groups VALUES (200, 1) ON CONFLICT DO NOTHING;
SQL

q_ov=$(verify_queries overlay) || bail "overlay queries failed"
IFS='|' read -r ov_ok ov_diff <<<"$q_ov"
diag "OVERLAY QUERIES: $q_ov"

ref_out=$(psql_fresh <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET maintenance_work_mem = '4MB';
SET sift.test_limits = 'scope_build_mem_min=524288';
SELECT (sift._test_f2_scope_build_stats(true)).full >= 0;
SELECT 'REFRESHED|' || sift._test_f2_scope_refresh('facts_idx', true);
SELECT 'BSTATS|' || dirty || '|' || "full" || '|' || combined || '|' || last_mode
FROM sift._test_f2_scope_build_stats(false);
SELECT 'STATS|' || nkeys || '|' || l0_slices || '|' || l1_nodes || '|' || bytes
FROM sift.scope_stats('facts_idx') WHERE scope_ord = 0;
SELECT 'TMPDIR|' || count(*) FROM pg_ls_tmpdir();
SELECT 'CHECK|' || count(*) FROM sift.check('facts_idx', true);
SELECT 'VERIFY|' || count(*) FROM sift.col_scope_verify('facts_idx', 12);
SQL
) || bail "refresh failed"

ref_n=$(parse_val REFRESHED "$ref_out")
ref_bstats=$(parse_val BSTATS "$ref_out")
ref_stats=$(parse_val STATS "$ref_out")
tmpdir_ref=$(parse_val TMPDIR "$ref_out")
chk_ref=$(parse_val CHECK "$ref_out")
ver_ref=$(parse_val VERIFY "$ref_out")
IFS='|' read -r ref_dirty ref_full ref_comb ref_mode <<<"$ref_bstats"
diag "REFRESH: ref=$ref_n bstats=($ref_bstats) stats=($ref_stats) tmp=$tmpdir_ref chk=$chk_ref ver=$ver_ref"

q_post=$(verify_queries post_refresh) || bail "post-refresh queries failed"
IFS='|' read -r post_ok post_diff <<<"$q_post"
diag "POST-REFRESH QUERIES: $q_post elapsed=$((SECONDS - t0))s"

# Check DUAL_EXCL (0x4000) + ENTITY_MONTH (0x8000) active
flags_ok=$(psql_fresh -c "SELECT ((('x' || lpad('$flags_hex', 8, '0'))::bit(32)::int & (16384 | 32768)) = (16384 | 32768))")

# Assertions (14 total)
check "DUAL_EXCL + ENTITY_MONTH active (flags=$flags_hex)" test "$flags_ok" = "t"
check "parallel build used workers (b_workers=$b_workers par_workers=$par_workers fused_sources=$fused_sources)" test "${eff_workers:-0}" -ge 1
check "L1 nodes tightly coalesced: l1_nodes=$l1_nodes <= $((nkeys * 4)) (avg $((avg_grans_x10 / 10)).$((avg_grans_x10 % 10)) grans/node >= 30.0)" \
	test "${l1_nodes:-999999}" -le $((nkeys * 4)) -a "$avg_grans_x10" -ge 300
check "L0 slices tightened on 8192-row granules: l0_slices=$l0_slices <= $((granules * 2))" \
	test "${l0_slices:-999999}" -le $((granules * 2))
check "packed Layer B compact vs Layer A: ${packed_b}B / ${layer_a}B = ${ratio_pct}% <= 75%" \
	test "${packed_b:-0}" -gt 0 -a "$ratio_pct" -le 75
check "initial queries hit Sift Scope Summary with 0 EXCEPT ALL diffs ($q_init)" \
	test "$init_ok" = "true" -a "${init_diff:-9}" -eq 0
check "live DML overlay queries hit Sift Scope Summary with 0 EXCEPT ALL diffs ($q_ov)" \
	test "$ov_ok" = "true" -a "${ov_diff:-9}" -eq 0
check "incremental refresh ran (ref=$ref_n mode=$ref_mode full=$ref_full)" \
	test "${ref_n:-0}" -eq 1 -a "${ref_full:-1}" -eq 0
check "post-refresh queries hit Sift Scope Summary with 0 EXCEPT ALL diffs ($q_post)" \
	test "$post_ok" = "true" -a "${post_diff:-9}" -eq 0
check "sift.check(idx, true) = 0 after build ($chk_build) and refresh ($chk_ref)" \
	test "${chk_build:-9}" -eq 0 -a "${chk_ref:-9}" -eq 0
check "sift.col_scope_verify(idx, 12) = 0 after build ($ver_build) and refresh ($ver_ref)" \
	test "${ver_build:-9}" -eq 0 -a "${ver_ref:-9}" -eq 0
check "pg_ls_tmpdir() = 0 after build ($tmpdir_build) and refresh ($tmpdir_ref)" \
	test "${tmpdir_build:-9}" -eq 0 -a "${tmpdir_ref:-9}" -eq 0

sql slb "DROP TABLE facts, entity_groups, entities" >/dev/null || bail "cleanup failed"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log slb) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0
check "total runtime under 45s budget (elapsed=$((SECONDS - t0))s)" test $((SECONDS - t0)) -lt 45

check "every scope summary builder (serial, leader, worker) held at most its budget plus SCOPE_BUILD_SLACK (MB peak/budget: $(mem_mb slb scope_build))" \
	test -n "$(mem_marks slb scope_build)" -a "$(mem_over slb scope_build "$SCOPE_BUILD_SLACK")" -eq 0

finish
