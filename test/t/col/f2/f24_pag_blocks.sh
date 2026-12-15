#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP requires Format 2 testing'; exit 0; fi

plan 22
node_init f24p 0 "autovacuum = off
max_parallel_workers = 0"
node_start f24p || bail "start failed"

sql f24p <<'SQL' || bail "fixture failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;

CREATE FUNCTION f24_except_cnt(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	diff_ab bigint;
	diff_ba bigint;
BEGIN
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE format('CREATE TEMP TABLE _f24_idx ON COMMIT DROP AS %s', q);

	PERFORM set_config('enable_seqscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('CREATE TEMP TABLE _f24_heap ON COMMIT DROP AS %s', q);

	SELECT count(*) INTO diff_ab FROM (SELECT * FROM _f24_idx EXCEPT ALL SELECT * FROM _f24_heap) x;
	SELECT count(*) INTO diff_ba FROM (SELECT * FROM _f24_heap EXCEPT ALL SELECT * FROM _f24_idx) x;
	DROP TABLE _f24_idx, _f24_heap;
	RETURN diff_ab + diff_ba;
END $$;

-- 1. 3D scalar workload (24,000 rows, ~4,800 cells)
CREATE TABLE facts_3d (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	cat int NOT NULL,
	grp int NOT NULL,
	region text NOT NULL,
	val int NOT NULL,
	amt int NOT NULL
);

INSERT INTO facts_3d
SELECT
	i,
	(i % 40) + 1,
	(i / 40) % 12,
	(i / 480) % 10,
	'reg_' || ((i % 16) + 1),
	((i * 13) % 200) - 50,
	((i * 7) % 100) + 10
FROM generate_series(1, 24000) i;

CREATE INDEX facts_3d_col ON facts_3d USING sift_col (id, entity_id, cat, grp, region, val, amt)
	WITH (compression = 'zstd', preagg = 'cube(entity_id, cat, grp: val, amt)');

-- 2. Daily/monthly map + buckets workload
CREATE TABLE facts_map (
	id int PRIMARY KEY,
	ts date NOT NULL,
	entity_id int NOT NULL,
	metrics jsonb NOT NULL
);

INSERT INTO facts_map
SELECT
	i,
	DATE '2025-01-01' + ((i / 60) % 120),
	(i % 20) + 1,
	jsonb_build_object('k' || (i % 100), (i % 10) + 1)
FROM generate_series(1, 24000) i;

CREATE INDEX facts_map_col ON facts_map USING sift_col (id, ts, entity_id, metrics)
	WITH (compression = 'zstd', buckets = 'metrics.*: [3, 7]');

-- 3. Calendar + dict32 workload
CREATE TABLE facts_cal (
	id int PRIMARY KEY,
	ts date NOT NULL,
	region text COLLATE "C" NOT NULL,
	val int NOT NULL,
	amt int NOT NULL,
	user_id int NOT NULL
);

INSERT INTO facts_cal
SELECT
	i,
	DATE '2024-01-01' + ((i / 20) % 60),
	'reg_' || lpad(((i % 40) + 1)::text, 12, 'x'),
	((i * 11) % 300) - 20,
	((i * 5) % 120) + 1,
	(i % 50) + 1000
FROM generate_series(1, 20000) i;

CREATE INDEX facts_cal_col ON facts_cal USING sift_col (id, ts, region, val, amt, user_id)
	WITH (compression = 'zstd', preagg = 'cube(ts, region: val, amt)');

-- 4. Tiny cube workload (10 cells -> stays compact row v5..v7)
CREATE TABLE facts_tiny (
	id int PRIMARY KEY,
	cat int NOT NULL,
	val int NOT NULL
);

INSERT INTO facts_tiny
SELECT i, i % 5, i * 3 FROM generate_series(1, 10) i;

CREATE INDEX facts_tiny_col ON facts_tiny USING sift_col (id, cat, val)
	WITH (compression = 'zstd', preagg = 'cube(cat: val)');

VACUUM (FREEZE, ANALYZE) facts_3d, facts_map, facts_cal, facts_tiny;
SQL

# Check sift.check = 0 on all indexes
check "facts_3d_col sift.check = 0" test "$(sql f24p "SELECT count(*) FROM sift.check('facts_3d_col')")" = 0
check "facts_map_col sift.check = 0" test "$(sql f24p "SELECT count(*) FROM sift.check('facts_map_col')")" = 0
check "facts_cal_col sift.check = 0" test "$(sql f24p "SELECT count(*) FROM sift.check('facts_cal_col')")" = 0
check "facts_tiny_col sift.check = 0" test "$(sql f24p "SELECT count(*) FROM sift.check('facts_tiny_col')")" = 0

# Check PAG2 v8 emitted for non-tiny cubes and BPR ceilings
info_3d=$(sql f24p "SELECT version, total_cells, soa_bytes, round(soa_bytes::numeric / GREATEST(total_cells, 1), 3) <= 6.000 FROM sift._test_f2_preagg_soa_info('facts_3d_col') WHERE sec_tag = 'SEC_PREAGG'")
diag "3D scalar SoA info: $info_3d"
IFS='|' read -r ver3d cells3d bytes3d ok3d <<<"$info_3d"
check "3D scalar uses PAG2 v8" test "$ver3d" = 8
check "3D scalar has SoA bytes" test "$bytes3d" -gt 0
check "3D scalar SoA payload <= 6 B/cell" test "$ok3d" = t

info_map=$(sql f24p "SELECT version, total_cells, soa_bytes, round(soa_bytes::numeric / GREATEST(total_cells, 1), 3) <= 9.000 FROM sift._test_f2_preagg_soa_info('facts_map_col') WHERE sec_tag = 'SEC_PREAGG'")
diag "Map+buckets SoA info: $info_map"
IFS='|' read -r vermap cellsmap bytesmap okmap <<<"$info_map"
check "Map+buckets uses PAG2 v8" test "$vermap" = 8
check "Map+buckets SoA payload <= 9 B/cell" test "$okmap" = t

info_cal=$(sql f24p "SELECT version, total_cells, soa_bytes, round(soa_bytes::numeric / GREATEST(total_cells, 1), 3) <= 8.000 FROM sift._test_f2_preagg_soa_info('facts_cal_col') WHERE sec_tag = 'SEC_PREAGG'")
diag "Calendar SoA info: $info_cal"
IFS='|' read -r vercal cellscal bytescal okcal <<<"$info_cal"
check "Calendar uses PAG2 v8" test "$vercal" = 8
check "Calendar SoA payload <= 8 B/cell" test "$okcal" = t

# Tiny cube keeps compact row v5..v7
ver_tiny=$(sql f24p "SELECT version FROM sift._test_f2_preagg_soa_info('facts_tiny_col') WHERE sec_tag = 'SEC_PREAGG'")
diag "Tiny cube version: $ver_tiny"
check "Tiny cube stays compact row v5..v7" test "$ver_tiny" -ge 5 -a "$ver_tiny" -le 7

# Bidirectional EXCEPT ALL parity
check "3D scalar parity" test "$(sql f24p "SELECT f24_except_cnt('SELECT entity_id, cat, grp, count(*) AS c, sum(val) AS sv, sum(amt) AS sa FROM facts_3d GROUP BY entity_id, cat, grp')")" = 0
check "3D scalar filtered parity" test "$(sql f24p "SELECT f24_except_cnt('SELECT cat, count(*) AS c, sum(val) AS sv FROM facts_3d WHERE entity_id = 7 GROUP BY cat')")" = 0
check "Map+buckets parity" test "$(sql f24p "SELECT f24_except_cnt('SELECT k, count(*) AS c, sum(v::int) AS sv FROM facts_map, jsonb_each_text(metrics) AS e(k, v) GROUP BY k')")" = 0
check "Calendar + dict32 parity" test "$(sql f24p "SELECT f24_except_cnt('SELECT region, count(*) AS c, sum(val) AS sv, min(val) AS mnv, max(val) AS mxv FROM facts_cal GROUP BY region')")" = 0
check "Calendar distinct parity" test "$(sql f24p "SELECT f24_except_cnt('SELECT region, count(DISTINCT user_id) AS du FROM facts_cal GROUP BY region')")" = 0
check "Tiny cube parity" test "$(sql f24p "SELECT f24_except_cnt('SELECT cat, count(*) AS c, sum(val) AS sv FROM facts_tiny GROUP BY cat')")" = 0

# Column projection & SVEC_DICT32 vectorized execution verification
proj_stats=$(sql f24p <<'SQL'
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = on;
SET sift.enable_agg = on;
SELECT sift._test_f2_preagg_soa_stats(true);
SELECT region, sum(val) FROM facts_cal GROUP BY region ORDER BY region LIMIT 1;
SELECT stream_bytes_decoded, svec_dict32_batches FROM sift._test_f2_preagg_soa_stats(true);
SELECT ts, region, sum(val), sum(amt) FROM facts_cal GROUP BY ts, region ORDER BY ts, region LIMIT 1;
SELECT stream_bytes_decoded, svec_dict32_batches FROM sift._test_f2_preagg_soa_stats(true);
SQL
)
diag "Projected vs full stats: $proj_stats"
line1=$(awk 'NR == 3' <<<"$proj_stats")
line2=$(awk 'NR == 5' <<<"$proj_stats")
IFS='|' read -r b1 d1 <<<"$line1"
IFS='|' read -r b2 d2 <<<"$line2"
check "Projected 1-measure query decoded bytes > 0" test "$b1" -gt 0
check "Projected 1-measure query decoded fewer bytes than full query" test "$b1" -lt "$b2"
check "SVEC_DICT32 vectorized batches used on projected query" test "$d1" -gt 0
check "SVEC_DICT32 vectorized batches used on full query" test "$d2" -gt 0

node_stop f24p
