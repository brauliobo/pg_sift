#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Boundary & invariant CI gate for 2D/3D Morton clustering:
# - strict monotonic sort order with DESC NULLS FIRST & multi-granule tie runs
# - exact lineage invalidation on cross-granule permutation in hybrid compaction with granule-level derived sift_preagg
# - extreme int64/float8 values, NULLs, NaN/Inf, already-sorted data, dict-merged string + numeric columns, small buffers
plan 14

p=clb
node_init "$p" 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=64'"
node_start "$p" || bail "start failed"

sql "$p" 'CREATE EXTENSION pg_sift_test CASCADE' \
	'CREATE FUNCTION exact_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
	DECLARE diff_cnt bigint;
	BEGIN
		SET LOCAL enable_seqscan = off;
		SET LOCAL sift.enable_agg = on;
		SET LOCAL sift.agg_force = on;
		EXECUTE format('\''CREATE TEMP TABLE _sift_a ON COMMIT DROP AS %s'\'', q);
		RESET enable_seqscan;
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.agg_force = off;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		EXECUTE format('\''CREATE TEMP TABLE _sift_b ON COMMIT DROP AS %s'\'', q);
		RESET enable_indexscan;
		RESET enable_bitmapscan;
		RESET sift.enable_agg;
		RESET sift.agg_force;
		EXECUTE '\''SELECT count(*) FROM ((TABLE _sift_a EXCEPT ALL TABLE _sift_b) UNION ALL (TABLE _sift_b EXCEPT ALL TABLE _sift_a)) d'\'' INTO diff_cnt;
		DROP TABLE _sift_a, _sift_b;
		RETURN diff_cnt = 0;
	END $$' >/dev/null || bail "setup failed"

granules_scanned() {
	sql "$p" 'SET enable_seqscan = off' 'SET sift.enable_agg = on' 'SET sift.agg_force = on' \
		'SET max_parallel_workers_per_gather = 0' \
		"EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) $1" | python3 -I -c '
import json, sys
plan = json.load(sys.stdin)[0]["Plan"]
def walk(n):
    yield n
    for c in n.get("Plans", ()):
        yield from walk(c)
vals = [int(n["Sift"]["Granules"]["Scanned"]) for n in walk(plan)
        if "Sift" in n and "Granules" in n["Sift"] and "Scanned" in n["Sift"]["Granules"]]
print(max(vals) if vals else 999)
'
}

compact_all() {
	local idx=$1
	sql "$p" "SELECT sift._test_f2_slab_flush('$idx', 1, NULL)" >/dev/null || true
	sql "$p" "SELECT done FROM sift._test_f2_compact('$idx', 1, NULL,
		(SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM sift.parts('$idx') WHERE part_id = 1 AND part_gen > 0))" >/dev/null
}

# 1. Monotonic declared sort order: DESC NULLS FIRST with NULLs and multi-granule tie runs
sql "$p" 'CREATE TABLE ord_tbl (k int, x int NOT NULL, y int NOT NULL, z int NOT NULL, payload int NOT NULL)' \
	"CREATE INDEX ord_col ON ord_tbl USING sift_col (k, x, y, z, payload) WITH (key_order = 'k DESC NULLS FIRST', preagg = 'off')" \
	'INSERT INTO ord_tbl SELECT CASE WHEN i <= 256 THEN NULL WHEN i <= 1280 THEN 10 ELSE 5 END, abs(hashint4(i * 3 + 1)) % 10000, abs(hashint4(i * 3 + 2)) % 10000, abs(hashint4(i * 3 + 3)) % 10000, i % 53 FROM generate_series(1, 1536) i' \
	'INSERT INTO ord_tbl SELECT CASE WHEN i <= 256 THEN 10 ELSE 1 END, abs(hashint4(i * 3 + 7)) % 10000, abs(hashint4(i * 3 + 11)) % 10000, abs(hashint4(i * 3 + 13)) % 10000, i % 53 FROM generate_series(1, 512) i' \
	'ANALYZE ord_tbl' >/dev/null || bail "ord_tbl load failed"
compact_all ord_col || bail "ord_tbl compact failed"

chk_ord=$(sql "$p" "SELECT count(*) FROM sift.check('ord_col', true)")
check "ord_tbl: DESC NULLS FIRST sift.check = 0 (got $chk_ord)" test "$chk_ord" -eq 0

par_ord=$(sql "$p" "SELECT exact_parity('SELECT k, count(*), sum(payload) FROM ord_tbl GROUP BY k ORDER BY k NULLS FIRST') AND exact_parity('SELECT count(*), sum(payload) FROM ord_tbl WHERE k IS NULL') AND exact_parity('SELECT count(*), sum(payload) FROM ord_tbl WHERE k = 10')")
check "ord_tbl: DESC NULLS FIRST exact parity (full, NULL, range)" test "$par_ord" = t

# 2. Hybrid compaction cross-granule permutation lineage invalidation with granule-level derived sift_preagg
sql "$p" 'CREATE TABLE hyb_tbl (k int NOT NULL, x int NOT NULL, y int NOT NULL, z int NOT NULL, payload int NOT NULL)' \
	"CREATE INDEX hyb_col ON hyb_tbl USING sift_col (k, x, y, z, payload) WITH (key_order = 'k', preagg = 'off')" \
	'INSERT INTO hyb_tbl SELECT 1, abs(hashint4(i * 7 + 1)) % 10000, abs(hashint4(i * 7 + 2)) % 10000, abs(hashint4(i * 7 + 3)) % 10000, i % 41 FROM generate_series(1, 1024) i' \
	'INSERT INTO hyb_tbl SELECT 2, i, i * 2, i * 3, i % 29 FROM generate_series(1, 512) i' \
	'VACUUM (FREEZE, ANALYZE) hyb_tbl' >/dev/null || bail "hyb_tbl load failed"
# Promote to L2 (two compaction steps: L0 -> L1 -> L2)
compact_all hyb_col || bail "hyb_tbl L1 compact failed"
compact_all hyb_col || bail "hyb_tbl L2 compact failed"

sql "$p" "CREATE INDEX hyb_pa ON hyb_tbl USING sift_preagg (k) INCLUDE (payload) WITH (granularity = 'granule', refresh = 'manual')" \
	"SELECT sift.maintain('hyb_pa')" >/dev/null || bail "hyb_pa create failed"

# Insert overlapping k = 1 rows so hybrid compaction keeps k = 2 as pass-through and rewrites + clusters k = 1 across granules
sql "$p" 'INSERT INTO hyb_tbl SELECT 1, abs(hashint4(i * 11 + 1)) % 10000, abs(hashint4(i * 11 + 2)) % 10000, abs(hashint4(i * 11 + 3)) % 10000, i % 41 FROM generate_series(1025, 1536) i' \
	'VACUUM (FREEZE, ANALYZE) hyb_tbl' >/dev/null || bail "hyb_tbl delta load failed"
compact_all hyb_col || bail "hyb_tbl hybrid compact failed"
sql "$p" "SELECT sift.maintain('hyb_pa')" >/dev/null || bail "hyb_pa maintain failed"

chk_hyb_base=$(sql "$p" "SELECT count(*) FROM sift.check('hyb_col', true)")
check "hyb_tbl: base sift_col sift.check = 0 (got $chk_hyb_base)" test "$chk_hyb_base" -eq 0

chk_hyb_pa=$(sql "$p" "SELECT count(*) FROM sift.check('hyb_pa', true)")
check "hyb_tbl: derived granule sift_preagg sift.check = 0 (got $chk_hyb_pa)" test "$chk_hyb_pa" -eq 0

par_hyb=$(sql "$p" "SELECT exact_parity('SELECT k, count(*), sum(payload) FROM hyb_tbl GROUP BY k ORDER BY k')")
check "hyb_tbl: derived sift_preagg exact parity after hybrid cluster" test "$par_hyb" = t

# 3. Extreme int64/float8 values, NULLs, NaN, +/-Infinity
sql "$p" 'CREATE TABLE edge_tbl (a bigint, b float8, c bigint, payload int NOT NULL)' \
	"CREATE INDEX edge_col ON edge_tbl USING sift_col (a, b, c, payload) WITH (preagg = 'off')" \
	"INSERT INTO edge_tbl SELECT
		CASE WHEN i % 19 = 0 THEN NULL WHEN i % 19 = 1 THEN '-9223372036854775808'::bigint WHEN i % 19 = 2 THEN '9223372036854775807'::bigint ELSE (hashint4(i * 3 + 1))::bigint * 100000 END,
		CASE WHEN i % 23 = 0 THEN NULL WHEN i % 23 = 1 THEN 'NaN'::float8 WHEN i % 23 = 2 THEN 'Infinity'::float8 WHEN i % 23 = 3 THEN '-Infinity'::float8 WHEN i % 23 = 4 THEN -0.0::float8 ELSE (hashint4(i * 3 + 2))::float8 / 1000.0 END,
		CASE WHEN i % 17 = 0 THEN NULL ELSE (hashint4(i * 3 + 3))::bigint END,
		i % 31
	FROM generate_series(1, 512) i" \
	"INSERT INTO edge_tbl SELECT
		CASE WHEN i % 19 = 0 THEN NULL ELSE (hashint4(i * 3 + 1))::bigint * 100000 END,
		CASE WHEN i % 23 = 0 THEN NULL ELSE (hashint4(i * 3 + 2))::float8 / 1000.0 END,
		(hashint4(i * 3 + 3))::bigint,
		i % 31
	FROM generate_series(513, 1024) i" \
	'ANALYZE edge_tbl' >/dev/null || bail "edge_tbl load failed"
compact_all edge_col || bail "edge_tbl compact failed"

chk_edge=$(sql "$p" "SELECT count(*) FROM sift.check('edge_col', true)")
check "edge_tbl: extreme int64/float8/NULL/NaN/Inf sift.check = 0 (got $chk_edge)" test "$chk_edge" -eq 0

par_edge=$(sql "$p" "SELECT exact_parity('SELECT count(*), sum(payload) FROM edge_tbl WHERE a IS NULL') AND exact_parity('SELECT count(*), sum(payload) FROM edge_tbl WHERE b IS NOT NULL')")
check "edge_tbl: extreme values exact parity" test "$par_edge" = t

# 4. Already-sorted correlated data: compaction preserves tight pruning without regressing
sql "$p" 'CREATE TABLE sorted_tbl (x int NOT NULL, y int NOT NULL, z int NOT NULL, payload int NOT NULL)' \
	"CREATE INDEX sorted_col ON sorted_tbl USING sift_col (x, y, z, payload) WITH (preagg = 'off')" \
	'INSERT INTO sorted_tbl SELECT i, i * 2, i * 3, i % 19 FROM generate_series(1, 1024) i' \
	'INSERT INTO sorted_tbl SELECT i, i * 2, i * 3, i % 19 FROM generate_series(1025, 2048) i' \
	'ANALYZE sorted_tbl' >/dev/null || bail "sorted_tbl load failed"
compact_all sorted_col || bail "sorted_tbl compact failed"

s_sorted=$(granules_scanned 'SELECT count(*), sum(payload) FROM sorted_tbl WHERE x = 777')
check "sorted_tbl: already-sorted data keeps <= 2 granules scanned (got $s_sorted)" test "${s_sorted:-999}" -le 2

chk_sorted=$(sql "$p" "SELECT count(*) FROM sift.check('sorted_col', true)")
check "sorted_tbl: sift.check = 0 (got $chk_sorted)" test "$chk_sorted" -eq 0

# 5. Dict-merged string column alongside 2D numeric columns
sql "$p" 'CREATE TABLE dict_tbl (tag text NOT NULL, x int NOT NULL, y int NOT NULL, flag int NOT NULL)' \
	"CREATE INDEX dict_col ON dict_tbl USING sift_col (tag, x, y, flag) WITH (preagg = 'off')" \
	"INSERT INTO dict_tbl SELECT 'grp_' || (i % 12), abs(hashint4(i * 5 + 1)) % 10000, abs(hashint4(i * 5 + 2)) % 10000, i % 3 FROM generate_series(1, 2048) i" \
	"INSERT INTO dict_tbl SELECT 'grp_' || (i % 12), abs(hashint4(i * 5 + 1)) % 10000, abs(hashint4(i * 5 + 2)) % 10000, i % 3 FROM generate_series(2049, 4096) i" \
	'ANALYZE dict_tbl' >/dev/null || bail "dict_tbl load failed"
compact_all dict_col || bail "dict_tbl compact failed"

IFS='|' read -r dx dy <<<"$(sql "$p" 'SELECT x, y FROM dict_tbl ORDER BY abs(x - 4250) + abs(y - 7250) LIMIT 1')"
s_dict=$(granules_scanned "SELECT count(*), sum(flag) FROM dict_tbl WHERE x = $dx AND y = $dy")
check "dict_tbl: numeric 2D query scans <= 2/64 granules with dict string column (got $s_dict)" test "${s_dict:-999}" -le 2

chk_dict=$(sql "$p" "SELECT count(*) FROM sift.check('dict_col', true)")
check "dict_tbl: sift.check = 0 (got $chk_dict)" test "$chk_dict" -eq 0

par_dict=$(sql "$p" "SELECT exact_parity('SELECT tag, count(*), sum(flag) FROM dict_tbl GROUP BY tag ORDER BY tag')")
check "dict_tbl: exact parity" test "$par_dict" = t

# 6. Small single-granule buffer (< SIFT_CLUSTER_MIN_ROWS): graceful skip
sql "$p" 'CREATE TABLE small_tbl (x int NOT NULL, y int NOT NULL, z int NOT NULL, payload int NOT NULL)' \
	"CREATE INDEX small_col ON small_tbl USING sift_col (x, y, z, payload) WITH (preagg = 'off')" \
	'INSERT INTO small_tbl SELECT i % 10, (i * 3) % 10, (i * 7) % 10, i FROM generate_series(1, 32) i' \
	'INSERT INTO small_tbl SELECT i % 10, (i * 3) % 10, (i * 7) % 10, i FROM generate_series(33, 60) i' \
	'ANALYZE small_tbl' >/dev/null || bail "small_tbl load failed"
compact_all small_col || bail "small_tbl compact failed"

chk_small=$(sql "$p" "SELECT count(*) FROM sift.check('small_col', true)")
check "small_tbl: sift.check = 0 (got $chk_small)" test "$chk_small" -eq 0

par_small=$(sql "$p" "SELECT exact_parity('SELECT count(*), sum(payload) FROM small_tbl')")
check "small_tbl: exact parity" test "$par_small" = t

finish
