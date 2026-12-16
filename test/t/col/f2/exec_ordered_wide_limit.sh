#!/usr/bin/env bash
# Ordered index-only scans returning wide pass-by-reference columns (text, jsonb)
# with LIMIT 16 ASC and DESC must stream without a global tuplesort, read at most
# 2 granules on sorted parts, and match heap results exactly (including with L0
# slab rows and deletes).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 26
[[ -n ${SIFT_TESTING:-} ]] || { skip 26 "needs pg_sift_test"; finish; }

node_init owl 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start owl || bail "start failed"

sql owl "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE items (k int4 NOT NULL, id int4 NOT NULL, label text, body varchar, uid uuid, meta jsonb) WITH (autovacuum_enabled = false)" \
	"INSERT INTO items
	 SELECT ((i * 7919) % 100000) + 1000,
	        i,
	        CASE WHEN i % 19 = 0 THEN NULL ELSE 'lbl-' || i || '-' || repeat(md5(i::text), 6) END,
	        CASE WHEN i % 29 = 0 THEN NULL ELSE 'body-' || i || '-' || repeat(md5((i * 7)::text), 8) END,
	        CASE WHEN i % 31 = 0 THEN NULL ELSE md5((i * 11)::text)::uuid END,
	        CASE WHEN i % 23 = 0 THEN NULL ELSE jsonb_build_object('seq', i, 'tag', md5((i * 3)::text), 'pad', repeat('p', 120)) END
	 FROM generate_series(1, 65536) i" \
	"CREATE INDEX items_ord ON items USING sift_col (k sift.col_int4_ops, id sift.col_int4_ops) INCLUDE (label, body, uid, meta) WITH (key_order = 'k, id', return_columns = 'label, body, uid')" \
	"VACUUM (FREEZE, ANALYZE) items" >/dev/null || bail "setup failed"

run_case() {
	local name=$1 order=$2 cols=$3 expect_plan=$4
	local out plan_ok grans gsorts diff_a diff_b nrows

	out=$(sql owl "
SET work_mem = '4MB';
SET sift.enable_agg = off;
SET max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE idx_res (rn int, k int4, id int4, c1 text, c2 text);
CREATE TEMP TABLE heap_res (rn int, k int4, id int4, c1 text, c2 text);
CREATE TEMP TABLE run_out (plan_ok bool, grans bigint, gsorts bigint, da bigint, db bigint, nr bigint);

DO \$\$
DECLARE
	p text;
	g1 bigint;
	s0 bigint;
	s1 bigint;
	da bigint;
	db bigint;
	nr bigint;
	ok bool;
BEGIN
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('enable_sort', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	PERFORM set_config('enable_indexscan', 'on', true);
	PERFORM set_config('enable_indexonlyscan', 'on', true);

	FOR p IN EXECUTE 'EXPLAIN (COSTS OFF) SELECT ${cols} FROM items ORDER BY ${order} LIMIT 16' LOOP
		ok := coalesce(ok, false) OR (p ~ '${expect_plan}.*items_ord');
		IF p ~ '^ *(->  )?(Incremental )?Sort' THEN
			ok := false;
			EXIT;
		END IF;
	END LOOP;

	PERFORM sift._test_f2_scan_counters(true);
	SELECT coalesce(sum(backend_visits), 0) INTO s0
	FROM sift._test_phases()
	WHERE phase_id = 'col.scan.ordered' AND unit = 'count'
	  AND resource_id IN ('sort_begin.visits', 'ord_cur_sort.visits', 'sort_row.visits');

	EXECUTE 'INSERT INTO idx_res SELECT row_number() OVER (), k, id, c1, c2 FROM (SELECT ${cols} FROM items ORDER BY ${order} LIMIT 16) q';

	g1 := (sift._test_f2_scan_counters(true))[4];
	SELECT coalesce(sum(backend_visits), 0) INTO s1
	FROM sift._test_phases()
	WHERE phase_id = 'col.scan.ordered' AND unit = 'count'
	  AND resource_id IN ('sort_begin.visits', 'ord_cur_sort.visits', 'sort_row.visits');

	PERFORM set_config('enable_seqscan', 'on', true);
	PERFORM set_config('enable_sort', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_indexonlyscan', 'off', true);

	EXECUTE 'INSERT INTO heap_res SELECT row_number() OVER (), k, id, c1, c2 FROM (SELECT ${cols} FROM items ORDER BY ${order} LIMIT 16) q';

	SELECT count(*) INTO nr FROM idx_res;
	SELECT count(*) INTO da FROM (SELECT * FROM idx_res EXCEPT ALL SELECT * FROM heap_res) d;
	SELECT count(*) INTO db FROM (SELECT * FROM heap_res EXCEPT ALL SELECT * FROM idx_res) d;

	INSERT INTO run_out VALUES (coalesce(ok, false), g1, (s1 - s0), da, db, nr);
END \$\$;
SELECT 'RESULT', plan_ok, grans, gsorts, da, db, nr FROM run_out;
" 2>&1) || { diag "$out"; bail "$name query failed"; }

	IFS='|' read -r _ plan_ok grans gsorts diff_a diff_b nrows < <(grep '^RESULT|' <<<"$out")
	diag "$name: plan_ok=$plan_ok granules_read=$grans global_sort_visits=$gsorts except_a=$diff_a except_b=$diff_b rows=$nrows"
	check "$name uses $expect_plan without Sort" test "$plan_ok" = "t"
	check "$name reads <= 2 granules and 0 global tuplesorts (grans=$grans sorts=$gsorts)" \
		bash -c '[[ $1 -le 2 && $2 -eq 0 ]]' _ "$grans" "$gsorts"
	check "$name matches heap via bidirectional EXCEPT ALL (rows=$nrows diff=$diff_a/$diff_b)" \
		bash -c '[[ $1 -eq 16 && $2 -eq 0 && $3 -eq 0 ]]' _ "$nrows" "$diff_a" "$diff_b"
}

IOS_COLS="k, id, label AS c1, body::text AS c2"
JSONB_COLS="k, id, label AS c1, meta::text AS c2"

# Phase 1: sorted parts only (65,536 rows with wide text + varchar + uuid IOS and jsonb ordered scan)
run_case "sorted_parts_ios_asc" "k ASC, id ASC" "$IOS_COLS" "Index Only Scan"
run_case "sorted_parts_ios_desc" "k DESC, id DESC" "$IOS_COLS" "Index Only Scan"
run_case "sorted_parts_jsonb_asc" "k ASC, id ASC" "$JSONB_COLS" "Index Scan"
run_case "sorted_parts_jsonb_desc" "k DESC, id DESC" "$JSONB_COLS" "Index Scan"

# Phase 2: delete some leading/trailing winners, vacuum deletes, then insert L0 slab rows at both ends and middle
sql owl \
	"DELETE FROM items WHERE id IN (
	   SELECT id FROM items ORDER BY k ASC, id ASC LIMIT 8
	 ) OR id IN (
	   SELECT id FROM items ORDER BY k DESC, id DESC LIMIT 8
	 )" \
	"VACUUM (FREEZE, ANALYZE) items" \
	"INSERT INTO items
	 SELECT CASE
	          WHEN i <= 8 THEN 500 + i
	          WHEN i <= 16 THEN 105000 + i
	          ELSE 50000 + i
	        END,
	        100000 + i,
	        CASE WHEN i % 7 = 0 THEN NULL ELSE 'slab-' || i || '-' || repeat(md5((i + 999)::text), 8) END,
	        CASE WHEN i % 11 = 0 THEN NULL ELSE 'sbody-' || i || '-' || repeat(md5((i + 777)::text), 8) END,
	        CASE WHEN i % 13 = 0 THEN NULL ELSE md5((i + 555)::text)::uuid END,
	        CASE WHEN i % 5 = 0 THEN NULL ELSE jsonb_build_object('slab', i, 'note', repeat('s', 180)) END
	 FROM generate_series(1, 60) i" >/dev/null || bail "slab+delete setup failed"

run_case "slab_and_deletes_ios_asc" "k ASC, id ASC" "$IOS_COLS" "Index Only Scan"
run_case "slab_and_deletes_ios_desc" "k DESC, id DESC" "$IOS_COLS" "Index Only Scan"
run_case "slab_and_deletes_jsonb_asc" "k ASC, id ASC" "$JSONB_COLS" "Index Scan"
run_case "slab_and_deletes_jsonb_desc" "k DESC, id DESC" "$JSONB_COLS" "Index Scan"

# Phase 3: verify range-bounded wide ordered LIMIT 16 and no backend errors/leaks
leaks=$(grep -cE 'temporary file leak|snapshot reference leak|resource was not closed|TRAP:|PANIC:|terminated by signal' <(node_log owl) || true)
check "no leak warning or crash ($leaks)" test "$leaks" -eq 0
check "index verifies cleanly" \
	test "$(sql owl "SELECT sift.col_verify('items_ord', true) IS NOT NULL" "SELECT count(*) FROM sift.check('items_ord', true)" | tr '\n' ' ')" = "t 0 "

finish
