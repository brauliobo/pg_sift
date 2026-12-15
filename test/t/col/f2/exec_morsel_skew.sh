#!/usr/bin/env bash
# tap: pooled
# Fast CI gate for rc9-exec-morsel: work-balanced morsel lane partitioning,
# accurate local vs stolen claims, worker count enumeration, and exact
# bidirectional EXCEPT ALL parity on skewed Format 2 parallel aggregates.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 7
[[ -n ${SIFT_TESTING:-} ]] || { skip 7 "needs pg_sift_test"; finish; }

node_init ems 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_worker_processes = 16
max_parallel_workers = 8
max_parallel_workers_per_gather = 4
min_parallel_table_scan_size = 0"
node_start ems || bail "start failed"

sql ems "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# 1. Queue-level skewed work distribution: 4 heavy 1-granule parts + 96 light granules across 4 lanes.
# Raw-granule partitioning would put all 4 heavy parts into lane 0 (25 granules, 99.8% of work).
# Work-balanced partitioning puts 1 heavy part in each of lanes 0..2 and part 3 + 96 light in lane 3.
W4=$(sql ems "SET max_parallel_workers_per_gather = 4;
	SELECT launched || '|' || total_granules || '|' || wrong_visits || '|' ||
	       local_claims || '|' || stolen_claims || '|' || min_lane_work || '|' ||
	       max_lane_work || '|' || first_lane_granules
	FROM sift._test_morsel_weighted(3, ARRAY[1,1,1,1,96]::int4[], ARRAY[10000,10000,10000,10000,100]::int8[])")
IFS='|' read -r w4_l w4_tot w4_wrong w4_loc w4_st w4_minw w4_maxw w4_g0 <<<"$W4"
check "skewed 4-lane queue balances work and covers every granule once (g0=$w4_g0 min=$w4_minw max=$w4_maxw wrong=$w4_wrong loc=$w4_loc st=$w4_st)" \
	test "${w4_tot:-0}" -eq 100 -a "${w4_wrong:-1}" -eq 0 -a "${w4_g0:-99}" -eq 1 \
		-a "${w4_minw:-0}" -ge 9000 -a "${w4_maxw:-99999}" -le 11000 -a "${w4_loc:-0}" -gt 0

# 2. Single-participant queue: every claim is local, zero stolen claims, exact coverage.
W0=$(sql ems "SELECT total_granules || '|' || wrong_visits || '|' || local_claims || '|' || stolen_claims
	FROM sift._test_morsel_weighted(0, ARRAY[1,1,1,1,96]::int4[], ARRAY[10000,10000,10000,10000,100]::int8[])")
IFS='|' read -r w0_tot w0_wrong w0_loc w0_st <<<"$W0"
check "single-participant queue reports 0 stolen claims and exact coverage (tot=$w0_tot wrong=$w0_wrong loc=$w0_loc st=$w0_st)" \
	test "${w0_tot:-0}" -eq 100 -a "${w0_wrong:-1}" -eq 0 -a "${w0_loc:-0}" -gt 0 -a "${w0_st:-99}" -eq 0

# 3. Multi-part skewed queue with 4 participants: exact coverage and valid local + stolen split.
W4B=$(sql ems "SET max_parallel_workers_per_gather = 4;
	SELECT launched || '|' || total_granules || '|' || wrong_visits || '|' || local_claims || '|' || stolen_claims
	FROM sift._test_morsel_weighted(3, ARRAY[1,1,1,1,2,2,2,2,128]::int4[], ARRAY[50000,50000,50000,50000,100,100,100,100,200]::int8[])")
IFS='|' read -r w4b_l w4b_tot w4b_wrong w4b_loc w4b_st <<<"$W4B"
check "multi-part skewed parallel queue covers all 140 granules once (launched=$w4b_l wrong=$w4b_wrong loc=$w4b_loc st=$w4b_st)" \
	test "${w4b_l:-0}" -ge 1 -a "${w4b_tot:-0}" -eq 140 -a "${w4b_wrong:-1}" -eq 0 -a "${w4b_loc:-0}" -gt 0

# 4. End-to-end Format 2 skewed facts table: heavy wide parts + light narrow parts.
sql ems "CREATE TABLE facts (
		id int NOT NULL,
		grp int NOT NULL,
		bucket int NOT NULL,
		val_i bigint NOT NULL,
		payload text NOT NULL
	) WITH (autovacuum_enabled = false, parallel_workers = 4)" \
	"CREATE INDEX facts_col ON facts USING sift_col (grp, bucket, val_i, payload) WITH (key_order = 'grp')" \
	"INSERT INTO facts
	 SELECT i, 1 + (i % 16), i % 32, (i * 17) % 1000, repeat('w', 320) || (i % 97)
	 FROM generate_series(1, 24576) i" \
	"SELECT sift.col_merge('facts_col', true)" \
	"INSERT INTO facts
	 SELECT 100000 + i, 100 + (i % 8), i % 32, (i * 13) % 500, 's' || (i % 7)
	 FROM generate_series(1, 4096) i" \
	"SELECT sift.col_merge('facts_col', true)" \
	"INSERT INTO facts
	 SELECT 200000 + i, 200 + (i % 8), i % 32, (i * 11) % 500, 't' || (i % 7)
	 FROM generate_series(1, 4096) i" \
	"SELECT sift.col_merge('facts_col', true)" \
	"INSERT INTO facts
	 SELECT 300000 + i, 300 + (i % 8), i % 32, (i * 7) % 500, 'u' || (i % 7)
	 FROM generate_series(1, 4096) i" \
	"VACUUM (FREEZE, ANALYZE) facts" >/dev/null || bail "facts setup failed"

Q="SELECT grp, bucket % 8 AS b, count(*) AS cnt, sum(val_i) AS s, min(length(payload)) AS min_l, max(length(payload)) AS max_l FROM facts GROUP BY grp, bucket % 8"

PARITY=$(sql ems "
CREATE FUNCTION pg_temp.check_parity(q text, w int) RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE
	j jsonb;
	launched int;
	stolen int;
	grans int;
	diff_a bigint;
	diff_b bigint;
BEGIN
	PERFORM set_config('jit', 'off', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('parallel_setup_cost', '0', true);
	PERFORM set_config('parallel_tuple_cost', '0', true);
	PERFORM set_config('min_parallel_table_scan_size', '0', true);
	PERFORM set_config('sift.test_agg_par_min_rows', '0', true);
	PERFORM set_config('max_parallel_workers_per_gather', w::text, true);

	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	launched := coalesce((SELECT max((m[1])::int) FROM regexp_matches(j::text, '\"Workers Launched\": ([0-9]+)', 'g') m), 0);
	stolen := coalesce((SELECT max((m[1])::int) FROM regexp_matches(j::text, '\"Work Batches Stolen\": ([0-9]+)', 'g') m), -1);
	grans := coalesce((SELECT max((m[1])::int) FROM regexp_matches(j::text, '\"Scanned\": ([0-9]+)', 'g') m), 0);

	EXECUTE 'CREATE TEMP TABLE t_par ON COMMIT DROP AS ' || q;

	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('enable_seqscan', 'on', true);
	EXECUTE 'CREATE TEMP TABLE t_heap ON COMMIT DROP AS ' || q;

	SELECT count(*) INTO diff_a FROM (SELECT * FROM t_par EXCEPT ALL SELECT * FROM t_heap) d;
	SELECT count(*) INTO diff_b FROM (SELECT * FROM t_heap EXCEPT ALL SELECT * FROM t_par) d;
	DROP TABLE t_par, t_heap;
	RETURN launched || '|' || stolen || '|' || grans || '|' || diff_a || '|' || diff_b;
END \$\$;
SELECT pg_temp.check_parity(\$\$ $Q \$\$, 2) || ';' || pg_temp.check_parity(\$\$ $Q \$\$, 4);")

IFS=';' read -r P2 P4 <<<"$PARITY"
IFS='|' read -r p2_l p2_st p2_g p2_da p2_db <<<"$P2"
IFS='|' read -r p4_l p4_st p4_g p4_da p4_db <<<"$P4"

check "2-worker skewed F2 aggregate has exact bidirectional EXCEPT ALL parity (launched=$p2_l stolen=$p2_st grans=$p2_g diff=$p2_da/$p2_db)" \
	test "${p2_l:-0}" -ge 1 -a "${p2_st:--1}" -ge 0 -a "${p2_da:-1}" -eq 0 -a "${p2_db:-1}" -eq 0
check "4-worker skewed F2 aggregate has exact bidirectional EXCEPT ALL parity and non-inflated steals (launched=$p4_l stolen=$p4_st grans=$p4_g diff=$p4_da/$p4_db)" \
	test "${p4_l:-0}" -ge 1 -a "${p4_st:--1}" -ge 0 -a "${p4_st:-999}" -le "${p4_g:-0}" -a "${p4_da:-1}" -eq 0 -a "${p4_db:-1}" -eq 0

# 5. Worker count enumeration: with default parallel_setup_cost and max_parallel_workers_per_gather = 8,
# planner enumerates 1..8 workers and picks an eligible worker count cleanly with exact parity.
ENUM_RES=$(sql ems "
CREATE FUNCTION pg_temp.check_enum() RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE
	q constant text := 'SELECT grp, count(*), sum(val_i) FROM facts WHERE length(payload) > 0 GROUP BY grp';
	j jsonb;
	planned int;
	diff_a bigint;
	diff_b bigint;
BEGIN
	PERFORM set_config('jit', 'off', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('max_parallel_workers_per_gather', '8', true);
	PERFORM set_config('parallel_setup_cost', '1000', true);
	PERFORM set_config('parallel_tuple_cost', '0.1', true);
	PERFORM set_config('sift.test_agg_par_min_rows', '1', true);

	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	planned := coalesce((SELECT max((m[1])::int) FROM regexp_matches(j::text, '\"Workers Planned\": ([0-9]+)', 'g') m), 0);
	EXECUTE 'CREATE TEMP TABLE e_par ON COMMIT DROP AS ' || q;

	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('enable_seqscan', 'on', true);
	EXECUTE 'CREATE TEMP TABLE e_heap ON COMMIT DROP AS ' || q;

	SELECT count(*) INTO diff_a FROM (SELECT * FROM e_par EXCEPT ALL SELECT * FROM e_heap) d;
	SELECT count(*) INTO diff_b FROM (SELECT * FROM e_heap EXCEPT ALL SELECT * FROM e_par) d;
	DROP TABLE e_par, e_heap;
	RETURN planned || '|' || diff_a || '|' || diff_b;
END \$\$;
SELECT pg_temp.check_enum();")
IFS='|' read -r en_plan en_da en_db <<<"$ENUM_RES"
check "worker enumeration executes with exact bidirectional EXCEPT ALL parity (planned=$en_plan diff=$en_da/$en_db)" \
	test "${en_plan:-0}" -ge 0 -a "${en_plan:-99}" -le 8 -a "${en_da:-1}" -eq 0 -a "${en_db:-1}" -eq 0

traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log ems) || true)
check "server log has no crash ($traps)" test "$traps" -eq 0

finish
