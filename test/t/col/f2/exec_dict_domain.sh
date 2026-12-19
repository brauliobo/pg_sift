#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP requires Format 2 testing'; exit 0; fi

plan 44
node_init ed 0 "autovacuum = off
session_preload_libraries = 'pg_sift'
min_parallel_table_scan_size = 0
max_parallel_workers = 4
max_parallel_workers_per_gather = 2
max_parallel_maintenance_workers = 0"
node_start ed || bail "start failed"

# Shared 65,536-row deterministic fixture:
# 8 full granules (8,000 rows each) + 1 partial tail (1,536 rows) = 65,536 rows
# across two sealed part generations (mixed gens), with dict cardinalities 7, 257, 4097.
sql ed <<'SQL' || bail "fixture failed"
CREATE EXTENSION pg_sift_test CASCADE;

CREATE FUNCTION ed_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt bigint;
	old_agg text := current_setting('sift.enable_agg');
BEGIN
	EXECUTE 'CREATE TEMP TABLE _ed_on AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _ed_off AS ' || q;
	PERFORM set_config('sift.enable_agg', old_agg, true);
	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM _ed_on EXCEPT ALL SELECT * FROM _ed_off)
		UNION ALL
		(SELECT * FROM _ed_off EXCEPT ALL SELECT * FROM _ed_on)
	) d;
	DROP TABLE _ed_on, _ed_off;
	RETURN diff_cnt = 0;
END $$;

CREATE FUNCTION ed_uses_sift(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO j;
	RETURN j::text ~ 'Sift Aggregate';
END $$;

CREATE TABLE facts (
	id    int,
	grp   int,
	d_lo  text,
	d_mid text,
	d_hi  text,
	val   int,
	fl    int
) WITH (autovacuum_enabled = false);

-- Part gen 1: 41,536 rows (5 full granules of 8,000 + 1,536 partial tail)
INSERT INTO facts
SELECT
	i,
	i % 32,
	CASE WHEN i % 53 = 0 THEN NULL ELSE 'lo_val_' || lpad((i % 7)::text, 2, '0') || '_aaaaaaaaaaaa' END,
	CASE WHEN i % 67 = 0 THEN NULL ELSE 'mid_val_' || lpad(((i * 13) % 257)::text, 4, '0') || '_bbbbbbbbbbbb' END,
	CASE WHEN i % 89 = 0 THEN NULL ELSE 'hi_val_' || lpad(((i * 37) % 4097)::text, 5, '0') || '_cccccccccccccccc' END,
	(i * 17) % 1000 - 500,
	i % 100
FROM generate_series(1, 41536) i;

SET sift.test_limits = 'f2_granule_rows=8000';
CREATE INDEX facts_col ON facts USING sift_col (id, grp, d_lo, d_mid, d_hi, val, fl) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) facts;

-- Part gen 2: 24,000 rows (3 full granules of 8,000 -> total 65,536 rows, mixed part gens)
INSERT INTO facts
SELECT
	i,
	i % 32,
	CASE WHEN i % 53 = 0 THEN NULL ELSE 'lo_val_' || lpad((i % 7)::text, 2, '0') || '_aaaaaaaaaaaa' END,
	CASE WHEN i % 67 = 0 THEN NULL ELSE 'mid_val_' || lpad(((i * 13) % 257)::text, 4, '0') || '_bbbbbbbbbbbb' END,
	CASE WHEN i % 89 = 0 THEN NULL ELSE 'hi_val_' || lpad(((i * 37) % 4097)::text, 5, '0') || '_cccccccccccccccc' END,
	(i * 17) % 1000 - 500,
	i % 100
FROM generate_series(41537, 65536) i;

SELECT sift.maintain('facts_col');
VACUUM (FREEZE, ANALYZE) facts;
SQL

row_cnt=$(sql ed "SELECT count(*) FROM facts")
check "fixture has 65536 rows" test "$row_cnt" = "65536"

run_case() {
	local mode=$1 workers=$2 label=$3 need_grp=$4 need_dist=$5 need_share=$6 q=$7
	local set_par="SET max_parallel_workers_per_gather = $workers; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0;"
	local uses stats u32 i64 sv gb db sb parity

	uses=$(sql ed "$set_par" "SELECT ed_uses_sift(\$q\$${q}\$q\$)")
	check "$mode/$label uses Sift Aggregate" test "$uses" = "t"

	stats=$(sql ed "$set_par" \
		"SELECT * FROM sift._test_exec_dict_stats(true)" \
		"CREATE TEMP TABLE _ed_run AS $q" \
		"DROP TABLE _ed_run" \
		"SELECT code_u32_decodes || '|' || code_i64_temps || '|' || str_view_allocs || '|' || group_batches || '|' || dist_batches || '|' || shared_batches FROM sift._test_exec_dict_stats(false)" \
		| tail -n 1)
	IFS='|' read -r u32 i64 sv gb db sb <<<"$stats"
	diag "$mode/$label stats: u32=$u32 i64=$i64 sv=$sv grp=$gb dist=$db share=$sb"

	check "$mode/$label direct u32 decode with 0 i64 temps and 0 str_view allocs" \
		test "$u32" -gt 0 -a "$i64" -eq 0 -a "$sv" -eq 0 \
			-a \( "$need_grp" -eq 0 -o "$gb" -gt 0 \) \
			-a \( "$need_dist" -eq 0 -o "$db" -gt 0 \) \
			-a \( "$need_share" -eq 0 -o "$sb" -gt 0 \)

	parity=$(sql ed "$set_par" "SELECT ed_parity(\$q\$${q}\$q\$)")
	check "$mode/$label exact EXCEPT ALL parity" test "$parity" = "t"
}

Q_CARD7="SELECT d_lo, count(*) AS c, sum(val) AS s FROM facts GROUP BY d_lo"
Q_CARD257="SELECT d_mid, count(*) AS c, sum(val) AS s FROM facts GROUP BY d_mid"
Q_CARD4097="SELECT d_hi, count(*) AS c, sum(val) AS s FROM facts GROUP BY d_hi"
Q_GRP_FILT="SELECT d_lo, count(*) AS c, count(*) FILTER (WHERE d_lo IN ('lo_val_00_aaaaaaaaaaaa','lo_val_02_aaaaaaaaaaaa','lo_val_04_aaaaaaaaaaaa')) AS cf, sum(val) FILTER (WHERE d_mid >= 'mid_val_0100_bbbbbbbbbbbb' AND d_mid < 'mid_val_0200_bbbbbbbbbbbb') AS sf FROM facts GROUP BY d_lo"
Q_GRP_DIST_FILT="SELECT d_lo, count(DISTINCT d_mid) AS dm, count(DISTINCT d_hi) FILTER (WHERE fl < 40) AS dh, count(DISTINCT d_lo) AS dl FROM facts WHERE d_lo <> 'lo_val_06_aaaaaaaaaaaa' AND d_mid >= 'mid_val_0010_bbbbbbbbbbbb' GROUP BY d_lo"
Q_UNGRP_DIST_SHARED="SELECT count(DISTINCT d_hi) AS dh, count(DISTINCT d_hi) FILTER (WHERE d_hi >= 'hi_val_01000_cccccccccccccccc') AS dhf, count(DISTINCT d_mid) FILTER (WHERE d_lo = 'lo_val_01_aaaaaaaaaaaa') AS dm FROM facts WHERE d_mid <> 'mid_val_0000_bbbbbbbbbbbb'"
Q_COMP="SELECT d_lo, grp, count(*) AS c, count(DISTINCT d_hi) AS dh, sum(val) FILTER (WHERE d_mid < 'mid_val_0050_bbbbbbbbbbbb') AS sf FROM facts GROUP BY d_lo, grp"

for spec in "serial:0" "parallel:2"; do
	mode=${spec%%:*}
	workers=${spec##*:}
	run_case "$mode" "$workers" "card7_group"       1 0 0 "$Q_CARD7"
	run_case "$mode" "$workers" "card257_group"     1 0 0 "$Q_CARD257"
	run_case "$mode" "$workers" "card4097_group"    1 0 0 "$Q_CARD4097"
	run_case "$mode" "$workers" "group_and_filter"  1 0 1 "$Q_GRP_FILT"
	run_case "$mode" "$workers" "group_dist_filter" 1 1 1 "$Q_GRP_DIST_FILT"
	run_case "$mode" "$workers" "ungrp_dist_shared" 0 1 1 "$Q_UNGRP_DIST_SHARED"
	run_case "$mode" "$workers" "comp_group_dist"   1 1 0 "$Q_COMP"
done

# Confirm parallel mode actually launches parallel Sift Aggregate
par_plan=$(sql ed "SET max_parallel_workers_per_gather = 2; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0;" "EXPLAIN (COSTS OFF) $Q_GRP_DIST_FILT")
check "parallel mode uses Gather + Sift Aggregate" grep -q "Gather" <<<"$par_plan"

node_stop ed
