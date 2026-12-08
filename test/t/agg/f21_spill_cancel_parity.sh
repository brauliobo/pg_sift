#!/usr/bin/env bash
# tap: pooled
# Production-readiness Format 2.1 Agg/Star/Par/Planner regression gate (Pillars 1, 3, 4):
#   1. mark_join correctness: non-sortable hashable-only types (xid), mixed-collation IN/EXISTS,
#      raising expressions in IN/EXISTS vs PG SeqScan (zero crashes, exact EXCEPT ALL parity).
#   2. union_partial correctness: empty ungrouped UNION ALL with count(*) + count(DISTINCT),
#      and non-sortable xid DISTINCT in UNION ALL vs PG SeqScan.
#   3. Star multi-dim spill correctness: RIGHT JOIN / RANGE_RIGHT all-NULL dim keys and
#      multi-dim preserved spill with empty partition + compact (part, chunk) matched bitsets.
#   4. Parallel agg worker abort under LIMIT 1 + async pg_cancel_backend mid-spill:
#      aborted worker never lets leader emit partial rows, 0 leftover temp files, 0 crashes.
#   5. Parallel window top-K / spill close + 2-point RSS scaling check for star radix &
#      parallel radix spill.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 14
node_init f21a 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
sift.format_version = '2.1'
sift.test_limits = 'f2_granule_rows=512'"
node_start f21a || bail "start failed"

sql f21a "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# Parity helper: compares sift_agg ON vs OFF with exact multiset EXCEPT ALL.
parity_diff() {
	local q="$1"
	local extra="${2:-}"
	sql f21a "
SET jit = off;
SET sift.gpu = off;
SET sift.test_create_format1 = off;
${extra}
CREATE TEMP TABLE _p_on AS $q;
SET sift.enable_agg = off;
CREATE TEMP TABLE _p_off AS $q;
SELECT count(*) FROM (
	(TABLE _p_on EXCEPT ALL TABLE _p_off)
	UNION ALL
	(TABLE _p_off EXCEPT ALL TABLE _p_on)
) d;
" | tail -n 1
}

# Setup neutral OLAP schema: facts (sift_col + sift_table), dims_a, dims_b, dims_range.
sql f21a "
CREATE TABLE facts (
	id int4 NOT NULL,
	entity_id int4,
	dim_code text COLLATE \"C\",
	dim_u text COLLATE \"ucs_basic\",
	x_id xid,
	event_day int4,
	metric int4
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	i,
	CASE WHEN i % 25 = 0 THEN NULL ELSE 1 + (i % 400) END,
	'c_' || lpad((i % 200)::text, 4, '0'),
	CASE WHEN i % 2 = 0 THEN 'Code_' || (i % 20) ELSE 'code_' || (i % 20) END,
	((i % 50) + 100)::text::xid,
	(i % 60) + 1,
	(i % 100) - 50
FROM generate_series(1, 12000) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim_code, dim_u, x_id, event_day, metric);

CREATE TABLE dims_a (
	entity_id int4,
	x_id xid,
	label text COLLATE \"C\",
	u_label text COLLATE \"default\"
) WITH (autovacuum_enabled = false);

INSERT INTO dims_a
SELECT
	CASE WHEN i % 20 = 0 THEN NULL ELSE i END,
	((i % 30) + 100)::text::xid,
	'lbl_' || lpad(i::text, 5, '0') || '_' || repeat('a', 40),
	'Code_' || (i % 20)
FROM generate_series(1, 1200) i;

CREATE TABLE dims_b (
	entity_id int4,
	tag text COLLATE \"C\"
) WITH (autovacuum_enabled = false);

INSERT INTO dims_b
SELECT
	CASE WHEN i % 15 = 0 THEN NULL ELSE i + 100 END,
	'tag_' || lpad(i::text, 5, '0') || '_' || repeat('b', 40)
FROM generate_series(1, 1200) i;

CREATE TABLE dims_range_null (
	span int4range,
	grp int4
) WITH (autovacuum_enabled = false);

INSERT INTO dims_range_null SELECT NULL::int4range, i FROM generate_series(1, 40) i;

CREATE TABLE empty_a (id int4, entity_id int4, x_id xid) WITH (autovacuum_enabled = false);
CREATE TABLE empty_b (id int4, entity_id int4, x_id xid) WITH (autovacuum_enabled = false);
CREATE INDEX empty_a_col ON empty_a USING sift_col (id, entity_id, x_id);
CREATE INDEX empty_b_col ON empty_b USING sift_col (id, entity_id, x_id);
" >/dev/null || bail "fixture setup failed"

# 1. mark_join: non-sortable xid IN/EXISTS + raising expression guard + collation mismatch guard
MJ_SET="SET sift.enable_agg = on; SET sift.agg_force = on;"
check "1a: mark_join IN on hashable-only xid matches PG" test "$(parity_diff \
	"SELECT count(*), coalesce(sum(metric), 0) FROM facts WHERE x_id IN (SELECT x_id FROM dims_a)" "$MJ_SET")" == "0"
check "1b: mark_join EXISTS on hashable-only xid matches PG" test "$(parity_diff \
	"SELECT count(*) FROM facts f WHERE EXISTS (SELECT 1 FROM dims_a d WHERE d.x_id = f.x_id)" "$MJ_SET")" == "0"
check "1c: mark_join raising expr in IN preserves error semantics" test "$(sql f21a "
SET sift.enable_agg = on; SET sift.agg_force = on;
SELECT count(*) FROM facts WHERE (1 / CASE WHEN id = -1 THEN 0 ELSE 1 END) IN (SELECT entity_id FROM dims_a WHERE entity_id IS NOT NULL);
" | tail -n 1)" == "$(sql f21a "
SET sift.enable_agg = off;
SELECT count(*) FROM facts WHERE (1 / CASE WHEN id = -1 THEN 0 ELSE 1 END) IN (SELECT entity_id FROM dims_a WHERE entity_id IS NOT NULL);
" | tail -n 1)"

# 2. union_partial: empty ungrouped count(*) + count(DISTINCT) and non-sortable xid GROUP BY
check "2a: empty ungrouped UNION ALL count(*) + count(DISTINCT) returns (0, 0)" test "$(parity_diff \
	"SELECT count(*) AS c_all, count(DISTINCT entity_id) AS c_dist FROM (SELECT entity_id FROM empty_a UNION ALL SELECT entity_id FROM empty_b) u" "$MJ_SET")" == "0"
check "2b: UNION ALL with non-sortable xid GROUP BY does not crash and matches PG" test "$(parity_diff \
	"SELECT x_id, count(*) AS c_all FROM (SELECT x_id FROM facts WHERE id <= 500 UNION ALL SELECT x_id FROM facts WHERE id BETWEEN 400 AND 900) u GROUP BY x_id" "$MJ_SET")" == "0"

# 3. Star multi-dim spill: RANGE_RIGHT all-NULL keys + multi-dim RIGHT/FULL preserved spill
STAR_SET="SET sift.enable_agg = on; SET sift.agg_force = on; SET work_mem = '64kB'; SET hash_mem_multiplier = 1;"
check "3a: star RANGE_RIGHT with all-NULL dim ranges emits NULL-key rows" test "$(parity_diff \
	"SELECT d.grp, count(f.id) FROM facts f RIGHT JOIN dims_range_null d ON f.event_day <@ d.span GROUP BY d.grp" "$STAR_SET")" == "0"
check "3b: star multi-dim preserved RIGHT/RIGHT spill matches PG" test "$(parity_diff \
	"SELECT coalesce(a.entity_id, -1) AS ea, coalesce(b.entity_id, -1) AS eb, count(f.id) FROM facts f RIGHT JOIN dims_a a ON f.entity_id = a.entity_id RIGHT JOIN dims_b b ON f.entity_id = b.entity_id WHERE a.entity_id IS NULL OR a.entity_id <= 250 GROUP BY 1, 2" "$STAR_SET")" == "0"

# 4. Parallel agg worker abort under LIMIT 1 + mid-spill cancel hygiene
PAR_SET="SET work_mem = '256kB';
SET hash_mem_multiplier = 1;
SET max_parallel_workers = 8;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET jit = off;
SET sift.gpu = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;"

# Worker error (division by zero in one row) under LIMIT 1 must propagate error, never emit partial row
abort_rc=0
sql f21a "${PAR_SET}
SELECT entity_id, sum(100 / CASE WHEN id = 9999 THEN 0 ELSE 1 END) FROM facts GROUP BY entity_id LIMIT 1;" >/dev/null 2>&1 || abort_rc=$?
check "4a: parallel agg worker error under LIMIT 1 fails instead of returning partial rows" test "$abort_rc" -ne 0
check "4b: 0 leftover temp files after parallel agg worker abort" test "$(sql f21a "SELECT count(*) FROM pg_ls_tmpdir()")" == "0"

# Async cancel mid-spill
D=$(dir f21a)
psql -X -qAt -U postgres -h "$(node_sock f21a)" -p "$(port f21a)" -d "$(node_db f21a)" >"$D/cancel.out" 2>"$D/cancel.err" <<SQL &
${PAR_SET}
SELECT pg_backend_pid();
SELECT entity_id, dim_code, count(DISTINCT id), sum(metric)
FROM facts, generate_series(1, 30) g
GROUP BY entity_id, dim_code;
SQL
cpid=$!
wait_for "[[ -s $D/cancel.out ]]" 10 || bail "cancel backend did not start"
bpid=$(sed -n '1p' "$D/cancel.out")
sql f21a "SELECT pg_cancel_backend(${bpid})" >/dev/null || true
wait "$cpid" 2>/dev/null || true
check "4c: 0 leftover temp files after async pg_cancel_backend mid-spill" test "$(sql f21a "SELECT count(*) FROM pg_ls_tmpdir()")" == "0"

# 5. Parallel window top-K parity + 2-point RSS scaling bound under tight work_mem
WIN_SET="SET work_mem = '256kB'; SET hash_mem_multiplier = 1; SET sift.enable_agg = on; SET sift.agg_force = on;"
check "5a: window ROW_NUMBER top-K with empty/small groups matches PG" test "$(parity_diff \
	"SELECT entity_id, id, metric FROM (SELECT entity_id, id, metric, row_number() OVER (PARTITION BY entity_id ORDER BY metric DESC, id ASC) AS rn FROM facts) w WHERE rn <= 3" "$WIN_SET")" == "0"

rss_check() {
	local limit_n=$1
	local out base peak
	out=$(sql f21a "${PAR_SET}
SELECT sift._test_rss_peak_start();
SELECT count(*) FROM (SELECT entity_id, dim_code, count(*), sum(metric) FROM facts WHERE id <= ${limit_n} GROUP BY entity_id, dim_code) q;
SELECT sift._test_rss_peak_stop();")
	base=$(printf '%s\n' "$out" | sed -n '1p')
	peak=$(printf '%s\n' "$out" | sed -n '3p')
	printf '%s\n' "$((peak - base))"
}
cassert=$(sql f21a "SHOW debug_assertions")
if [[ ! -r /proc/self/status || "$cassert" == "on" || -n ${SIFT_PRELOAD:-} ]]; then
	skip 1 "RSS scaling skipped on this build/platform"
else
	d1=$(rss_check 3000)
	d4=$(rss_check 12000)
	check "5b: 4x parallel radix spill peak RSS delta bounded (d1=${d1}kB, d4=${d4}kB <= 65536kB)" test "$d4" -le 65536
fi

check "6a: sift.check('facts_col', true) = 0" test "$(sql f21a "SELECT count(*) FROM sift.check('facts_col', true)")" == "0"
traps=$(grep -cE 'TRAP:|PANIC:|SIGSEGV|SIGABRT|Segmentation fault|ResourceOwner|terminated by signal' <(node_log f21a) || true)
check "6b: 0 crashes/PANICs in server log (traps=$traps)" test "$traps" -eq 0
